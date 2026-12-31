//! Host-side English recognition with the packaged Parakeet worker.
//! No network API, automatic model downloads or per-recording files.
use anyhow::{Context, Result, ensure};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;
use tokio::time::timeout;

// Fits a base64 JSON call in the 512 KiB Direct and WebRTC request envelope.
pub const MAX_PCM_BYTES: usize = 12 * 16_000 * 2;
const WORKER: &str = include_str!("parakeet.cjs");

struct Installation {
    node: PathBuf,
    runtime: PathBuf,
    model: PathBuf,
}

impl Installation {
    fn bundled(root: &Path) -> Option<Self> {
        let install = Self {
            node: root.join("node"),
            runtime: root.join("sherpa-onnx-node"),
            model: root.join("model"),
        };
        // The packaged ONNX graph uses external weights. Older standalone
        // exports (including Paseo's) can have a self-contained encoder.
        (install.model.join("encoder.int8.weights").is_file() && install.valid()).then_some(install)
    }

    fn valid(&self) -> bool {
        self.node.is_absolute()
            && self.node.is_file()
            && self.runtime.is_absolute()
            && self.runtime.join("package.json").is_file()
            && self.model.is_absolute()
            && [
                "encoder.int8.onnx",
                "decoder.int8.onnx",
                "joiner.int8.onnx",
                "tokens.txt",
            ]
            .iter()
            .all(|file| self.model.join(file).is_file())
    }

    fn discover() -> Option<Self> {
        let model = std::env::var_os("ACE_PARAKEET_MODEL_DIR").map(PathBuf::from);
        let runtime = std::env::var_os("ACE_SHERPA_ONNX_DIR").map(PathBuf::from);
        let discover = std::env::var_os("ACE_NO_VOICE_DISCOVERY").is_none();
        if !discover && model.is_none() {
            return None;
        }
        // Resolve only relative to the real executable or the user install,
        // never a workspace, argv[0], or the current working directory.
        if discover && let Some(mut bundled) = Self::packaged() {
            if let Some(model) = model {
                bundled.model = model;
            }
            if let Some(runtime) = runtime {
                bundled.runtime = runtime;
            }
            return bundled.valid().then_some(bundled);
        }

        // Bare development binaries can still use an existing local installation.
        let model = model.or_else(|| {
            Some(
                PathBuf::from(std::env::var_os("HOME")?)
                    .join(".paseo/models/local-speech/sherpa-onnx-nemo-parakeet-tdt-0.6b-v2-int8"),
            )
        })?;
        let runtime = runtime
            .unwrap_or_else(|| PathBuf::from("/usr/lib/paseo/node_modules/sherpa-onnx-node"));
        let node = std::env::split_paths(&std::env::var_os("PATH")?)
            .filter(|dir| dir.is_absolute())
            .map(|dir| dir.join("node"))
            .find(|file| file.is_file())?;
        let install = Self {
            node,
            runtime,
            model,
        };
        install.valid().then_some(install)
    }

    fn packaged() -> Option<Self> {
        let exe = std::env::current_exe().ok()?;
        let dir = exe.parent()?;
        #[cfg(target_os = "macos")]
        if dir.ends_with("Contents/MacOS") {
            return Self::bundled(&dir.parent()?.join("Resources/ace-speech"));
        }
        if dir.ends_with(".local/bin") {
            return Self::bundled(&dir.parent()?.join("lib/ace-controller/ace-speech"));
        }
        Self::bundled(&dir.join("ace-speech"))
    }

    fn spawn(&self) -> Result<Worker> {
        let mut child = Command::new(&self.node)
            .env_clear()
            // ONNX Runtime resolves external encoder weights relative to cwd.
            .current_dir(&self.model)
            .args(["--input-type=commonjs", "-e", WORKER])
            .arg(&self.runtime)
            .arg(&self.model)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        Ok(Worker {
            stdin: child.stdin.take().context("Missing STT input")?,
            stdout: BufReader::new(child.stdout.take().context("Missing STT output")?),
            child,
            last_used: Instant::now(),
        })
    }
}

struct Worker {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    last_used: Instant,
}

impl Worker {
    async fn decode(&mut self, pcm: &[u8]) -> Result<String> {
        self.stdin.write_u32_le(pcm.len() as u32).await?;
        self.stdin.write_all(pcm).await?;
        let mut line = String::new();
        (&mut self.stdout)
            .take(16 * 1024)
            .read_line(&mut line)
            .await?;
        ensure!(line.ends_with('\n'), "Incomplete STT reply");
        Ok(serde_json::from_str(&line)?)
    }
}

pub struct HostStt {
    worker: Mutex<Option<Worker>>,
    idle: Duration,
}

impl HostStt {
    pub(crate) fn new(idle_secs: u64) -> Self {
        Self {
            worker: Mutex::new(None),
            idle: Duration::from_secs(idle_secs.max(15)),
        }
    }

    pub fn available(&self) -> bool {
        Installation::discover().is_some()
    }

    pub fn loaded(&self) -> bool {
        self.worker
            .try_lock()
            .map_or(true, |worker| worker.is_some())
    }

    pub(crate) fn evict_if_idle(&self) -> bool {
        if let Ok(mut slot) = self.worker.try_lock()
            && slot
                .as_ref()
                .is_some_and(|worker| worker.last_used.elapsed() >= self.idle)
        {
            slot.take();
            return true;
        }
        false
    }

    pub async fn transcribe(&self, pcm: &[u8]) -> Result<String> {
        ensure!(
            !pcm.is_empty() && pcm.len() <= MAX_PCM_BYTES && pcm.len().is_multiple_of(2),
            "Invalid PCM16"
        );
        // Ignore silence before allocating an inference worker.
        if !pcm
            .as_chunks::<2>()
            .0
            .iter()
            .any(|s| i16::from_le_bytes(*s).unsigned_abs() >= 300)
        {
            return Ok(String::new());
        }
        let mut slot = timeout(Duration::from_secs(1), self.worker.lock()).await?;
        // Take ownership for the entire RPC. A cancelled/timed-out request
        // must drop the child so a late result can never reach another caller.
        if let Some(worker) = slot.as_mut()
            && worker.child.try_wait()?.is_some()
        {
            slot.take();
        }
        // A cold request also loads the ONNX weights. Intel Macs can take
        // ten seconds for the first transcript but only two for the next.
        let (mut worker, deadline) = match slot.take() {
            Some(worker) => (worker, Duration::from_secs(6)),
            None => {
                let installation = Installation::discover().context("Parakeet unavailable")?;
                (installation.spawn()?, Duration::from_secs(15))
            }
        };
        let text = timeout(deadline, worker.decode(pcm)).await??;
        worker.last_used = Instant::now();
        *slot = Some(worker);
        Ok(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn invalid_and_silent_input_never_load_weights() {
        let stt = HostStt::new(15);
        for pcm in [vec![], vec![1], vec![0; MAX_PCM_BYTES + 2]] {
            assert!(stt.transcribe(&pcm).await.is_err());
        }
        assert_eq!(stt.transcribe(&vec![0; MAX_PCM_BYTES]).await.unwrap(), "");
        assert_eq!(stt.transcribe(&[0xff, 0xff, 0x10, 0x01]).await.unwrap(), "");
        assert!(!stt.loaded());
    }

    #[cfg(unix)]
    async fn stalled_worker(stt: &HostStt) {
        let mut child = Command::new("sh")
            .args(["-c", "read -r line"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        *stt.worker.lock().await = Some(Worker {
            stdin: child.stdin.take().unwrap(),
            stdout: BufReader::new(child.stdout.take().unwrap()),
            child,
            last_used: Instant::now(),
        });
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cancellation_discards_pending_worker_and_idle_evicts_only_unused_workers() {
        let stt = HostStt::new(15);
        stalled_worker(&stt).await;
        assert!(!stt.evict_if_idle());
        assert!(
            timeout(Duration::from_millis(50), stt.transcribe(&[0, 42]))
                .await
                .is_err()
        );
        assert!(
            !stt.loaded(),
            "a late reply must never reach another recording"
        );
        stalled_worker(&stt).await;
        stt.worker.lock().await.as_mut().unwrap().last_used -= Duration::from_secs(16);
        assert!(stt.evict_if_idle());
        assert!(!stt.loaded());
    }
}
