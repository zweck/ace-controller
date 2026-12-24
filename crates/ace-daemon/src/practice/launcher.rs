use ace_agents::providers::which_binary;
use ace_daemon::state::AppState;
use anyhow::{Context, Result, ensure};
use rustix::process::{self, Pid, Signal, WaitOptions};
use std::{
    env, fs, net::SocketAddr, os::unix::fs::DirBuilderExt, path::Path, process::Stdio, sync::Arc,
    time::Duration,
};
use tokio::{
    net::TcpListener,
    process::Command,
    signal::unix::{SignalKind, signal},
    sync::Notify,
    time::timeout,
};
use uuid::Uuid;

pub fn run() -> Result<()> {
    let mut browser = browser_command()?;
    let root = Path::new("/tmp").join(format!("ace-practice-{}", Uuid::new_v4()));
    // SAFETY: single-threaded entry point, before creating Tokio or any threads.
    // The browser command has its own desktop environment. The host and fixed
    // reply get neither the user's provider search path nor their credentials.
    unsafe {
        for (key, _) in env::vars_os() {
            env::remove_var(key);
        }
        env::set_var("HOME", &root);
        env::set_var("ACE_HOME", root.join("data"));
        env::set_var("PATH", root.join("bin"));
        env::set_var("ACE_NO_VOICE_DISCOVERY", "1");
        env::set_var("ACE_NO_DESKTOP_NOTIFY", "1");
    }
    // Chromium helpers may outlive the main window and finish writing the
    // profile after it exits. Adopt them so we can wait before deleting it.
    process::set_child_subreaper(Some(Pid::INIT))?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let guard = runtime.enter();
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    let mut hangup = signal(SignalKind::hangup())?;
    drop(guard);
    let stop = async {
        tokio::select! {
            _ = interrupt.recv() => {},
            _ = terminate.recv() => {},
            _ = hangup.recv() => {},
        }
    };
    // Only remove a directory we successfully created, including on startup errors.
    fs::DirBuilder::new().mode(0o700).create(&root)?;
    let result = runtime.block_on(session(&root, &mut browser, stop));
    drop(runtime);
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while std::time::Instant::now() < deadline {
        match process::wait(WaitOptions::NOHANG) {
            Ok(Some(_)) | Err(rustix::io::Errno::INTR) => continue,
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(_) => break,
        }
    }
    fs::remove_dir_all(&root)
        .with_context(|| format!("Could not remove the practice folder {}", root.display()))?;
    result
}

fn browser_command() -> Result<Command> {
    let program = [
        "chromium",
        "chromium-browser",
        "brave",
        "brave-browser",
        "google-chrome",
        "google-chrome-stable",
    ]
    .into_iter()
    .find_map(which_binary)
    .context("ACE Practice needs a local installation of Chromium, Brave or Chrome.")?;
    let mut command = Command::new(program);
    command.env_clear().env("PATH", "/usr/bin:/bin");
    for key in [
        "DISPLAY",
        "WAYLAND_DISPLAY",
        "XAUTHORITY",
        "XDG_RUNTIME_DIR",
        "XDG_SESSION_TYPE",
        "DBUS_SESSION_BUS_ADDRESS",
        "LANG",
        "LC_ALL",
    ] {
        if let Some(value) = env::var_os(key) {
            command.env(key, value);
        }
    }
    command
        .args([
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-background-mode",
            "--disable-background-networking",
            "--disable-component-update",
            "--disable-sync",
            "--disable-notifications",
            "--disable-extensions",
            "--no-proxy-server",
            "--password-store=basic",
        ])
        .stdin(Stdio::null())
        .kill_on_drop(true);
    Ok(command)
}

async fn session(root: &Path, browser: &mut Command, stop: impl Future<Output = ()>) -> Result<()> {
    let project = root.join("project");
    let data = root.join("data");
    let home = root.join("browser");
    for dir in [&project, &data, &home, &root.join("bin")] {
        fs::DirBuilder::new().mode(0o700).create(dir)?;
    }
    fs::write(data.join("providers.json"), br#"{"practice":{"provider":"custom","label":"Practice","command":["/proc/self/exe","--reply"]}}"#)?;
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let addr = listener.local_addr()?;
    let state = AppState::initialize(
        &data.join("ace.db"),
        addr.port(),
        project.display().to_string(),
        None,
    )?;
    let (connections, mut windows) = tokio::sync::watch::channel(0);
    let finish = Arc::new(Notify::new());
    let ticket = Uuid::new_v4();
    let app = ace_daemon::practice::router(state, addr, ticket, connections, finish.clone());
    let mut server = tokio::spawn(
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .into_future(),
    );

    let mut window = browser
        .env("HOME", &home)
        .env("TMPDIR", &home)
        .current_dir(&home)
        .arg(format!("--user-data-dir={}/profile", home.display()))
        .arg(format!("--app=http://{addr}/start/{ticket}"))
        .spawn()
        .context("Could not open the ACE Practice window.")?;
    let mut started = false;
    tokio::pin!(stop);
    let result = loop {
        // Some browser builds stay alive after the last window closes.
        // Leave a grace period for the socket to reconnect during a reload.
        let empty = *windows.borrow_and_update() == 0;
        let grace = Duration::from_secs(if started { 6 } else { 45 });
        tokio::select! {
            change = windows.changed() => {
                if change.is_err() { break Err(anyhow::anyhow!("Practice server stopped.")); }
                started = true;
            }
            status = window.wait() => {
                ensure!(status?.success() && started, "The practice browser closed before connecting or exited unexpectedly.");
                return Ok(());
            }
            _ = &mut stop => break Ok(()),
            _ = finish.notified() => break Ok(()),
            _ = tokio::time::sleep(grace), if empty => {
                if started { break Ok(()); }
                break Err(anyhow::anyhow!("The browser could not connect to ACE Practice."));
            }
            result = &mut server => break Err(anyhow::anyhow!("Practice server stopped unexpectedly: {result:?}")),
        }
    };
    // Signal only the child with our private profile. Its PID cannot be reused
    // until this handle reaps it. Allow the browser to finish its profile writes.
    if let Some(pid) = window.id().and_then(|id| Pid::from_raw(id as i32)) {
        let _ = process::kill_process(pid, Signal::TERM);
        if timeout(Duration::from_secs(4), window.wait())
            .await
            .is_err()
        {
            window.kill().await?;
        }
    }
    result
}
