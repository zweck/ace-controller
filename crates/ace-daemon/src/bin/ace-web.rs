//! Dedicated HTTPS web origin. No database, dashboard, agent or admin routes.
use ace_daemon::{PwaOptions, serve_web};
use anyhow::Result;
use std::env;

#[tokio::main]
async fn main() -> Result<()> {
    serve_web(
        PwaOptions {
            bind: Some(env::var("ACE_WEB_BIND")?.parse()?),
            host: Some(env::var("ACE_WEB_HOST")?),
            cert: Some(
                env::var_os("ACE_WEB_CERT")
                    .ok_or_else(|| anyhow::anyhow!("Set ACE_WEB_CERT"))?
                    .into(),
            ),
            key: Some(
                env::var_os("ACE_WEB_KEY")
                    .ok_or_else(|| anyhow::anyhow!("Set ACE_WEB_KEY"))?
                    .into(),
            ),
        },
        env::var("ACE_WEB_STUN_PORT")
            .ok()
            .map(|s| s.parse())
            .transpose()?,
    )
    .await
}
