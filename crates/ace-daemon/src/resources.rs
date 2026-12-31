//! Host counters are read only on demand, independently of the telemetry heartbeat.
use crate::state::AppState;
use axum::{Json, extract::State, http::StatusCode, response::IntoResponse};
use serde::Serialize;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
struct Capacity {
    total: u64,
    available: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Cpu {
    busy: u64,
    idle: u64,
}

impl Cpu {
    fn percent_since(self, previous: Self) -> Option<f64> {
        let busy = self.busy.checked_sub(previous.busy)?;
        let idle = self.idle.checked_sub(previous.idle)?;
        let total = busy.checked_add(idle)?;
        (total > 0).then(|| 100.0 * busy as f64 / total as f64)
    }
}

#[derive(Clone, Copy, Default, Serialize)]
struct Sample {
    #[serde(skip)]
    ticks: Option<Cpu>,
    cpu_percent: Option<f64>,
    cpu_pending: bool,
    ram: Option<Capacity>,
    swap: Option<Capacity>,
    disk: Option<Capacity>,
}

impl Sample {
    fn read(path: &Path) -> Self {
        let mut sample = Self::default();
        #[cfg(target_os = "linux")]
        linux::read(&mut sample);
        #[cfg(target_os = "macos")]
        macos::read(&mut sample);
        #[cfg(unix)]
        if let Ok(fs) = rustix::fs::statvfs(path)
            && fs.f_blocks > 0
            && fs.f_frsize > 0
        {
            // Use the space available to this user on ACE's data volume.
            sample.disk = Some(Capacity {
                total: fs.f_blocks.saturating_mul(fs.f_frsize),
                available: fs.f_bavail.min(fs.f_blocks).saturating_mul(fs.f_frsize),
            });
        }
        sample
    }
}

pub(crate) struct Monitor {
    data_path: PathBuf,
    last: Mutex<Option<(Instant, Sample)>>,
}

impl Monitor {
    pub(crate) fn new(data_path: &Path) -> Self {
        Self {
            data_path: data_path.into(),
            last: Mutex::new(None),
        }
    }

    async fn sample(&self) -> Result<Sample, StatusCode> {
        // Concurrent viewers share a single read. Only this endpoint takes the lock.
        let mut last = self.last.lock().await;
        if let Some((at, sample)) = *last
            && at.elapsed() < Duration::from_secs(1)
        {
            return Ok(sample);
        }
        let path = self.data_path.clone();
        let mut sample = tokio::task::spawn_blocking(move || Sample::read(&path))
            .await
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        // Don't average over the time the monitor was closed. The next request
        // supplies the second counter reading, without a timer on the host.
        if let Some(now) = sample.ticks {
            if let Some((at, prior)) = *last
                && at.elapsed() <= Duration::from_secs(15)
                && let Some(before) = prior.ticks
            {
                sample.cpu_percent = now.percent_since(before);
            } else {
                sample.cpu_pending = true;
            }
        }
        *last = Some((Instant::now(), sample));
        Ok(sample)
    }
}

pub(crate) async fn get(
    State(state): State<Arc<AppState>>,
) -> Result<impl IntoResponse, StatusCode> {
    Ok((
        [("cache-control", "no-store")],
        Json(state.resources.sample().await?),
    ))
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use std::{
        fs,
        io::{BufRead, BufReader},
    };

    pub(super) fn read(sample: &mut Sample) {
        // Only the first line is needed, even on hosts with hundreds of CPUs.
        if let Ok(file) = fs::File::open("/proc/stat") {
            let mut line = String::new();
            if BufReader::with_capacity(512, file)
                .read_line(&mut line)
                .is_ok()
            {
                sample.ticks = cpu(&line);
            }
        }
        if let Ok(info) = fs::read_to_string("/proc/meminfo") {
            sample.ram = capacity(&info, "MemTotal:", "MemAvailable:");
            sample.swap = capacity(&info, "SwapTotal:", "SwapFree:");
        }
    }

    fn cpu(line: &str) -> Option<Cpu> {
        let mut fields = line.split_ascii_whitespace();
        if fields.next()? != "cpu" {
            return None;
        }
        // guest and guest_nice are already included in user and nice.
        let mut ticks = [0u64; 8];
        for tick in &mut ticks {
            *tick = fields.next()?.parse().ok()?;
        }
        let [user, nice, system, idle, wait, irq, softirq, steal] = ticks;
        Some(Cpu {
            busy: [user, nice, system, irq, softirq, steal]
                .into_iter()
                .try_fold(0u64, u64::checked_add)?,
            idle: idle.checked_add(wait)?,
        })
    }

    fn capacity(info: &str, total: &str, available: &str) -> Option<Capacity> {
        let bytes = |key: &str| {
            let field = info.lines().find_map(|line| line.strip_prefix(key))?;
            field
                .split_ascii_whitespace()
                .next()?
                .parse::<u64>()
                .ok()?
                .checked_mul(1024)
        };
        let total = bytes(total)?;
        Some(Capacity {
            total,
            available: bytes(available)?.min(total),
        })
    }

    #[test]
    fn reads_aggregate_ticks_and_reclaimable_memory() {
        assert_eq!(
            cpu("cpu 30 2 11 55 4 1 2 3 10 1"),
            Some(Cpu { busy: 49, idle: 59 })
        );
        assert_eq!(cpu("cpu 1 2 3"), None);
        let info =
            "MemTotal: 16 kB\nMemFree: 1 kB\nMemAvailable: 5 kB\nSwapTotal: 0 kB\nSwapFree: 0 kB";
        assert_eq!(
            capacity(info, "MemTotal:", "MemAvailable:"),
            Some(Capacity {
                total: 16384,
                available: 5120
            })
        );
        assert_eq!(
            capacity(info, "SwapTotal:", "SwapFree:"),
            Some(Capacity {
                total: 0,
                available: 0
            })
        );
        assert_eq!(capacity(info, "MemTotal:", "Missing:"), None);
    }
}

#[cfg(target_os = "macos")]
mod macos;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_requires_two_distinct_monotonic_readings() {
        let before = Cpu {
            busy: 140,
            idle: 150,
        };
        let after = Cpu {
            busy: 150,
            idle: 180,
        };
        assert_eq!(after.percent_since(before), Some(25.0));
        assert_eq!(before.percent_since(before), None);
        assert_eq!(before.percent_since(after), None);
    }

    #[tokio::test]
    async fn shares_one_sample_and_discards_stale_cpu_baselines() {
        let monitor = Monitor::new(Path::new("."));
        assert!(monitor.last.lock().await.is_none());
        let first = monitor.sample().await.unwrap();
        assert!(first.cpu_percent.is_none());
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        assert!(first.cpu_pending && first.ram.is_some() && first.disk.is_some());
        let at = monitor.last.lock().await.unwrap().0;
        monitor.sample().await.unwrap();
        assert_eq!(monitor.last.lock().await.unwrap().0, at);
        monitor.last.lock().await.as_mut().unwrap().0 -= Duration::from_secs(60);
        assert!(monitor.sample().await.unwrap().cpu_percent.is_none());
    }
}
