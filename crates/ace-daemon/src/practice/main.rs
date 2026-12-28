//! Standalone Linux practice launcher. No installer, existing ACE service or provider CLI required.
#[cfg(target_os = "linux")]
mod launcher;

#[cfg(target_os = "linux")]
fn main() -> anyhow::Result<()> {
    if std::env::args_os().nth(1).as_deref() == Some("--reply".as_ref()) {
        // ACE passes the prompt as a final argument. Never evaluate or echo it.
        println!("ACE practice is ready.");
        return Ok(());
    }
    let mut notice = std::process::Command::new("/usr/bin/notify-send");
    notice.env_clear();
    for key in [
        "DBUS_SESSION_BUS_ADDRESS",
        "XDG_RUNTIME_DIR",
        "DISPLAY",
        "LANG",
    ] {
        if let Some(value) = std::env::var_os(key) {
            notice.env(key, value);
        }
    }
    launcher::run().inspect_err(|error| {
        let _ = notice.args(["ACE Practice", &format!("{error}")]).status();
    })
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("ACE Practice requires a Linux desktop.");
    std::process::exit(1);
}
