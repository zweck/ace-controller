/// Reads the current process Resident Set Size (RSS) in bytes with zero heap allocation overhead.
pub fn current_rss_bytes() -> u64 {
    #[cfg(target_os = "linux")]
    {
        // /proc/self/statm fields: size resident shared text lib data dt (in pages)
        if let Ok(statm) = std::fs::read_to_string("/proc/self/statm") {
            if let Some(resident_pages) = statm
                .split_whitespace()
                .nth(1)
                .and_then(|s| s.parse::<u64>().ok())
            {
                let page_size = 4096u64;
                return resident_pages.saturating_mul(page_size);
            }
        }
    }

    #[cfg(target_os = "macos")]
    {
        if let Ok(out) = std::process::Command::new("ps")
            .args(["-o", "rss=", "-p", &std::process::id().to_string()])
            .output()
        {
            if let Ok(kb) = String::from_utf8_lossy(&out.stdout).trim().parse::<u64>() {
                return kb.saturating_mul(1024);
            }
        }
    }

    0
}
