use ace_protocol::{ComputeBackend, GpuDevice, HardwareProfile, MemoryTier};
use std::process::Command;

/// Probes the host across Linux, macOS, and Windows to detect CPU, RAM,
/// NVIDIA CUDA, Apple Metal, and cross-vendor Vulkan compute accelerators.
/// Never requires vendor SDK libraries to be dynamically linked at startup.
pub fn probe_hardware() -> HardwareProfile {
    let os = std::env::consts::OS.to_string();
    let arch = std::env::consts::ARCH.to_string();
    let cpu_cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    let simd_features = detect_simd_features();
    let (total_ram_mb, available_ram_mb) = detect_system_memory_mb();

    let mut gpus = Vec::new();
    let mut available_backends = Vec::new();

    // 1. NVIDIA CUDA probe
    let cuda_gpus = probe_cuda_gpus();
    if !cuda_gpus.is_empty() {
        available_backends.push(ComputeBackend::Cuda);
        gpus.extend(cuda_gpus);
    }

    // 2. Apple Metal probe (macOS)
    let metal_gpus = probe_metal_gpus(total_ram_mb);
    if !metal_gpus.is_empty() {
        available_backends.push(ComputeBackend::Metal);
        gpus.extend(metal_gpus);
    }

    // 3. Cross-vendor Vulkan probe (AMD / Intel / NVIDIA / MoltenVK)
    let vulkan_gpus = probe_vulkan_gpus();
    if !vulkan_gpus.is_empty() {
        available_backends.push(ComputeBackend::Vulkan);
        for vg in vulkan_gpus {
            // Avoid duplicating an identical device already listed under CUDA/Metal
            if !gpus.iter().any(|g| g.name.eq_ignore_ascii_case(&vg.name)) {
                gpus.push(vg);
            }
        }
    }

    // CPU is always available as universal fallback
    available_backends.push(ComputeBackend::Cpu);

    // Allow explicit override via ACE_BACKEND=cuda|metal|vulkan|cpu
    let selected_backend = std::env::var("ACE_BACKEND")
        .ok()
        .and_then(|s| match s.to_ascii_lowercase().as_str() {
            "cuda" => Some(ComputeBackend::Cuda),
            "metal" => Some(ComputeBackend::Metal),
            "vulkan" => Some(ComputeBackend::Vulkan),
            "cpu" => Some(ComputeBackend::Cpu),
            _ => None,
        })
        .unwrap_or_else(|| {
            if available_backends.contains(&ComputeBackend::Cuda) {
                ComputeBackend::Cuda
            } else if available_backends.contains(&ComputeBackend::Metal) {
                ComputeBackend::Metal
            } else if available_backends.contains(&ComputeBackend::Vulkan) {
                ComputeBackend::Vulkan
            } else {
                ComputeBackend::Cpu
            }
        });

    let max_vram_mb = gpus.iter().filter_map(|g| g.vram_mb).max().unwrap_or(0);

    let memory_tier = match selected_backend {
        ComputeBackend::Cuda | ComputeBackend::Vulkan => {
            if max_vram_mb >= 14_000 {
                MemoryTier::Performance
            } else if max_vram_mb >= 4_000 {
                MemoryTier::Balanced
            } else {
                MemoryTier::Eco
            }
        }
        ComputeBackend::Metal => {
            if total_ram_mb >= 32_000 {
                MemoryTier::Performance
            } else if total_ram_mb >= 16_000 {
                MemoryTier::Balanced
            } else {
                MemoryTier::Eco
            }
        }
        ComputeBackend::Cpu => {
            if available_ram_mb >= 12_000 {
                MemoryTier::Balanced
            } else {
                MemoryTier::Eco
            }
        }
    };

    let (recommended_tts, recommended_stt, idle_evict_secs) = match (selected_backend, memory_tier)
    {
        (ComputeBackend::Cuda, MemoryTier::Performance) => (
            "qwen3-tts-12hz-1.7b-customvoice (CUDA BF16)".into(),
            "parakeet-tdt-0.6b-v2 (CUDA FP16)".into(),
            180,
        ),
        (ComputeBackend::Cuda, _) => (
            "qwen3-tts-12hz-0.6b-customvoice (CUDA FP16)".into(),
            "whisper-large-v3-turbo-q8 (CUDA)".into(),
            90,
        ),
        (ComputeBackend::Metal, MemoryTier::Performance) => (
            "qwen3-tts-12hz-1.7b-customvoice (Metal Unified)".into(),
            "parakeet-tdt-0.6b-v2 (Metal/CoreML)".into(),
            180,
        ),
        (ComputeBackend::Metal, _) => (
            "qwen3-tts-12hz-0.6b-customvoice (Metal)".into(),
            "whisper-small-q8 (Metal)".into(),
            90,
        ),
        (ComputeBackend::Vulkan, MemoryTier::Performance) => (
            "qwen3-tts-12hz-0.6b-onnx (Vulkan FP16) + kokoro-82m".into(),
            "whisper-large-v3-turbo (Vulkan Compute)".into(),
            120,
        ),
        (ComputeBackend::Vulkan, _) => (
            "kokoro-82m-v1 (Vulkan/ONNX) + qwen3-tts-0.6b".into(),
            "whisper-base-q8 (Vulkan Compute)".into(),
            60,
        ),
        (ComputeBackend::Cpu, _) => (
            "kokoro-82m-q8 (CPU SIMD)".into(),
            "parakeet-tdt-0.6b-int8 (CPU SIMD)".into(),
            45,
        ),
    };

    HardwareProfile {
        os,
        arch,
        cpu_cores,
        simd_features,
        total_ram_mb,
        available_ram_mb,
        gpus,
        selected_backend,
        available_backends,
        memory_tier,
        recommended_tts,
        recommended_stt,
        idle_evict_secs,
    }
}

fn detect_simd_features() -> Vec<String> {
    let mut feats = Vec::new();
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            feats.push("avx2".into());
        }
        if std::arch::is_x86_feature_detected!("fma") {
            feats.push("fma".into());
        }
        if std::arch::is_x86_feature_detected!("avx512f") {
            feats.push("avx512f".into());
        }
    }
    #[cfg(target_arch = "aarch64")]
    {
        feats.push("neon".into());
    }
    feats
}

fn detect_system_memory_mb() -> (u64, u64) {
    #[cfg(target_os = "linux")]
    {
        if let Ok(content) = std::fs::read_to_string("/proc/meminfo") {
            let mut total_kb = 0u64;
            let mut avail_kb = 0u64;
            for line in content.lines() {
                if let Some(rest) = line.strip_prefix("MemTotal:") {
                    total_kb = rest
                        .split_whitespace()
                        .next()
                        .and_then(|s| s.parse().ok())
                        .unwrap_or(0);
                } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
                    avail_kb = rest
                        .split_whitespace()
                        .next()
                        .and_then(|s| s.parse().ok())
                        .unwrap_or(0);
                }
            }
            if total_kb > 0 {
                return (total_kb / 1024, avail_kb / 1024);
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(out) = Command::new("sysctl").args(["-n", "hw.memsize"]).output() {
            if out.status.success() {
                if let Ok(bytes) = String::from_utf8_lossy(&out.stdout).trim().parse::<u64>() {
                    let mb = bytes / (1024 * 1024);
                    return (mb, mb / 2);
                }
            }
        }
    }
    (8192, 4096)
}

fn probe_cuda_gpus() -> Vec<GpuDevice> {
    let Ok(out) = Command::new("nvidia-smi")
        .args([
            "--query-gpu=name,memory.total,driver_version",
            "--format=csv,noheader,nounits",
        ])
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| {
            let parts: Vec<&str> = line.split(',').map(|p| p.trim()).collect();
            if parts.len() >= 2 && !parts[0].is_empty() {
                Some(GpuDevice {
                    name: parts[0].to_string(),
                    backend: ComputeBackend::Cuda,
                    vram_mb: parts[1].parse::<u64>().ok(),
                    driver: parts.get(2).map(|s| format!("NVIDIA {}", s)),
                })
            } else {
                None
            }
        })
        .collect()
}

fn probe_metal_gpus(total_ram_mb: u64) -> Vec<GpuDevice> {
    #[cfg(target_os = "macos")]
    {
        let chip = Command::new("sysctl")
            .args(["-n", "machdep.cpu.brand_string"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Apple Silicon Metal GPU".into());
        return vec![GpuDevice {
            name: chip,
            backend: ComputeBackend::Metal,
            // macOS allocates up to ~75% of unified memory to Metal GPU
            vram_mb: Some((total_ram_mb * 3) / 4),
            driver: Some("Metal".into()),
        }];
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = total_ram_mb;
        Vec::new()
    }
}

fn probe_vulkan_gpus() -> Vec<GpuDevice> {
    if let Ok(out) = Command::new("vulkaninfo").arg("--summary").output() {
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout);
            let mut found = Vec::new();
            for line in text.lines() {
                let trimmed = line.trim();
                if let Some(rest) = trimmed.strip_prefix("deviceName") {
                    if let Some((_, val)) = rest.split_once('=') {
                        let name = val.trim().to_string();
                        if !name.to_ascii_lowercase().contains("llvmpipe") && !name.is_empty() {
                            found.push(GpuDevice {
                                name,
                                backend: ComputeBackend::Vulkan,
                                vram_mb: None,
                                driver: Some("Vulkan".into()),
                            });
                        }
                    }
                }
            }
            if !found.is_empty() {
                return found;
            }
        }
    }

    // Fallback on Linux: check DRM render nodes + AMD/Intel sysfs VRAM
    #[cfg(target_os = "linux")]
    {
        let mut found = Vec::new();
        if let Ok(entries) = std::fs::read_dir("/sys/class/drm") {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                if !name.starts_with("card") || name.contains('-') {
                    continue;
                }
                let dev_dir = entry.path().join("device");
                let vendor = std::fs::read_to_string(dev_dir.join("vendor"))
                    .unwrap_or_default()
                    .trim()
                    .to_string();
                let vram_bytes = std::fs::read_to_string(dev_dir.join("mem_info_vram_total"))
                    .ok()
                    .and_then(|s| s.trim().parse::<u64>().ok());
                let label = match vendor.as_str() {
                    "0x1002" => Some("AMD Radeon GPU (Vulkan)"),
                    "0x8086" => Some("Intel Arc / Xe GPU (Vulkan)"),
                    _ => None,
                };
                if let Some(gpu_name) = label {
                    found.push(GpuDevice {
                        name: gpu_name.into(),
                        backend: ComputeBackend::Vulkan,
                        vram_mb: vram_bytes.map(|b| b / (1024 * 1024)),
                        driver: Some("DRM/Vulkan".into()),
                    });
                }
            }
        }
        return found;
    }

    #[cfg(not(target_os = "linux"))]
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hardware_probe_always_includes_cpu() {
        let profile = probe_hardware();
        assert!(profile.available_backends.contains(&ComputeBackend::Cpu));
        assert!(profile.cpu_cores >= 1);
        assert!(profile.total_ram_mb > 0);
    }
}
