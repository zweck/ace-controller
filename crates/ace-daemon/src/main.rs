use ace_daemon::{DaemonOptions, run_daemon};
use anyhow::Result;

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "ace_daemon=info,ace_loops=info,ace_voice=info".into()),
        )
        .init();

    let host = std::env::var("ACE_HOST").unwrap_or_else(|_| "127.0.0.1".into());
    let port = std::env::var("ACE_PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(7070);
    let workspace = std::env::var("ACE_WORKSPACE").unwrap_or_else(|_| {
        std::env::current_dir()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|_| ".".into())
    });

    run_daemon(DaemonOptions {
        host,
        pwa: ace_daemon::PwaOptions {
            bind: std::env::var("ACE_PWA_BIND")
                .ok()
                .map(|s| s.parse())
                .transpose()?,
            host: std::env::var("ACE_PWA_HOST").ok(),
            cert: std::env::var_os("ACE_PWA_CERT").map(Into::into),
            key: std::env::var_os("ACE_PWA_KEY").map(Into::into),
        },
        internet: std::env::var("ACE_INTERNET").ok(),
        internet_bind: std::env::var("ACE_INTERNET_BIND")
            .ok()
            .map(|s| s.parse())
            .transpose()?,
        address: std::env::var("ACE_MESH_IP")
            .ok()
            .map(|s| s.parse())
            .transpose()?,
        port,
        workspace,
        print_qr: true,
    })
    .await
}
