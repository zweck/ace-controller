//! One disposable browser, one tab and one private CDP session. No URLs,
//! target IDs, JavaScript or CDP methods are accepted from either client.
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{io, os::unix::io::AsRawFd, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::unix::pipe,
    process::Child,
    time::timeout,
};

pub const WIDTH: u32 = 400;
pub const HEIGHT: u32 = 440;

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Browser {
    Brave,
    Chromium,
}

impl Browser {
    fn program(self) -> &'static str {
        match self {
            Self::Brave => "brave",
            Self::Chromium => "chromium",
        }
    }
}

pub struct Tab {
    child: Child,
    tx: pipe::Sender,
    rx: BufReader<pipe::Receiver>,
    sequence: u64,
    session: Option<String>,
}

impl Tab {
    pub async fn launch(browser: Browser) -> Result<Self> {
        let (tx, input) = pipe::pipe()?;
        let (output, rx) = pipe::pipe()?;
        // Chromium reads fd 3 and writes fd 4. Keep both source descriptors
        // above those numbers even when the parent has unused low fds.
        let input = rustix::io::fcntl_dupfd_cloexec(input.into_blocking_fd()?, 5)?;
        let output = rustix::io::fcntl_dupfd_cloexec(output.into_blocking_fd()?, 5)?;
        let mut cmd = ace_agents::chat::browser::sandbox();
        cmd.args(["--ro-bind", "/etc/fonts", "/etc/fonts"]);
        if matches!(browser, Browser::Brave) {
            cmd.args([
                "--ro-bind-try",
                "/opt/brave-bin",
                "/opt/brave-bin",
                "--ro-bind-try",
                "/opt/brave.com",
                "/opt/brave.com",
            ]);
        }
        cmd.arg("--")
            .arg(format!("/usr/bin/{}", browser.program()))
            .arg("--user-data-dir=/tmp/home/data")
            .args([
                "--headless",
                "--remote-debugging-pipe",
                "--no-first-run",
                "--no-default-browser-check",
                "--disable-background-networking",
                "--disable-component-update",
                "--disable-sync",
                "--disable-extensions",
                "--disable-gpu",
                "--disable-breakpad",
                "--disable-crash-reporter",
                "--host-resolver-rules=MAP * ~NOTFOUND",
                "--no-proxy-server",
                "--password-store=basic",
                "--no-startup-window",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        // SAFETY: only async-signal-safe dup2 calls between fork and exec.
        // The closure owns the blocking pipe ends until spawn completes.
        unsafe {
            cmd.pre_exec(move || {
                if libc::dup2(input.as_raw_fd(), 3) < 0 || libc::dup2(output.as_raw_fd(), 4) < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = cmd.spawn()?;
        drop(cmd);
        let mut tab = Self {
            child,
            tx,
            rx: BufReader::new(rx),
            sequence: 0,
            session: None,
        };
        let target = tab
            .call("Target.createTarget", json!({"url":"about:blank"}))
            .await?;
        let reply = tab
            .call(
                "Target.attachToTarget",
                json!({
                    "targetId": target["targetId"], "flatten": true,
                }),
            )
            .await?;
        tab.session = Some(reply["sessionId"].as_str().context("No session")?.into());
        tab.call("Network.enable", json!({})).await?;
        tab.call(
            "Network.emulateNetworkConditions",
            json!({
                "offline": true, "latency": 0, "downloadThroughput": 0, "uploadThroughput": 0
            }),
        )
        .await?;
        tab.call(
            "Emulation.setDeviceMetricsOverride",
            json!({
                "width": WIDTH, "height": HEIGHT, "deviceScaleFactor": 1, "mobile": false,
            }),
        )
        .await?;
        let frame = tab.call("Page.getFrameTree", json!({})).await?;
        tab.call(
            "Page.setDocumentContent",
            json!({
                "frameId": frame["frameTree"]["frame"]["id"], "html": include_str!("demo.html"),
            }),
        )
        .await?;
        Ok(tab)
    }

    // Exactly one command outstanding. Discard asynchronous protocol events.
    async fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        self.sequence += 1;
        let mut req = json!({"id": self.sequence, "method": method, "params": params});
        if let Some(session) = &self.session {
            req["sessionId"] = json!(session);
        }
        let mut bytes = serde_json::to_vec(&req)?;
        bytes.push(0);
        timeout(Duration::from_secs(5), async {
            self.tx.write_all(&bytes).await?;
            let mut data = Vec::new();
            loop {
                data.clear();
                (&mut self.rx)
                    .take(512 * 1024)
                    .read_until(0, &mut data)
                    .await?;
                ensure!(
                    data.pop() == Some(0),
                    "CDP stream ended or exceeded its limit"
                );
                let mut reply: Value = serde_json::from_slice(&data)?;
                if reply["id"] == self.sequence {
                    ensure!(reply.get("result").is_some(), "CDP command failed");
                    return Ok(reply["result"].take());
                }
            }
        })
        .await?
    }

    pub async fn capture(&mut self, low_data: bool) -> Result<Vec<u8>> {
        let result = self
            .call(
                "Page.captureScreenshot",
                json!({
                    "format": "jpeg", "quality": if low_data { 44 } else { 84 },
                    "captureBeyondViewport": false,
                }),
            )
            .await?;
        let jpeg = STANDARD.decode(result["data"].as_str().context("Missing image")?)?;
        ensure!(jpeg.len() <= 128 * 1024, "Frame too large");
        Ok(jpeg)
    }

    pub async fn tap(&mut self, x: u32, y: u32) -> Result<()> {
        ensure!(x < WIDTH && y < HEIGHT);
        for kind in ["mousePressed", "mouseReleased"] {
            self.call(
                "Input.dispatchMouseEvent",
                json!({
                    "type": kind, "x": x, "y": y, "button": "left", "clickCount": 1,
                }),
            )
            .await?;
        }
        Ok(())
    }

    pub async fn scroll(&mut self, delta: i32) -> Result<()> {
        self.call(
            "Input.dispatchMouseEvent",
            json!({
                "type": "mouseWheel", "x": WIDTH/2, "y": HEIGHT/2,
                "deltaX": 0, "deltaY": delta.clamp(-HEIGHT.cast_signed(), HEIGHT.cast_signed()),
            }),
        )
        .await?;
        Ok(())
    }

    pub async fn type_digits(&mut self, digits: &str) -> Result<()> {
        ensure!((1..=4).contains(&digits.len()) && digits.bytes().all(|c| c.is_ascii_digit()));
        self.call("Input.insertText", json!({"text": digits}))
            .await?;
        Ok(())
    }

    pub async fn key(&mut self, enter: bool) -> Result<()> {
        let (key, code) = if enter {
            ("Enter", 13)
        } else {
            ("Backspace", 8)
        };
        for kind in ["keyDown", "keyUp"] {
            let mut event =
                json!({"type":kind, "key":key, "code":key, "windowsVirtualKeyCode":code});
            if enter && kind == "keyDown" {
                event["text"] = json!("\r");
            }
            self.call("Input.dispatchKeyEvent", event).await?;
        }
        Ok(())
    }

    pub async fn signed_in(&mut self) -> Result<bool> {
        let result = self
            .call(
                "Runtime.evaluate",
                json!({
                    "expression": "document.querySelector('section')?.hidden === false",
                    "returnByValue": true,
                }),
            )
            .await?;
        Ok(result["result"]["value"] == true)
    }

    pub async fn close(mut self) {
        let _ = self.child.kill().await;
    }

    /// The only agent operation after handback. Run in the original tab.
    pub async fn finish(&mut self) -> Result<bool> {
        let result = self
            .call(
                "Runtime.evaluate",
                json!({
                    "expression": "window.finishPracticeTask()",
                    "returnByValue": true,
                }),
            )
            .await?;
        Ok(result["result"]["value"] == true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "requires Brave and Chromium with sandbox support"]
    async fn isolated_demo_tabs() -> Result<()> {
        for browser in [Browser::Chromium, Browser::Brave] {
            let mut tab = Tab::launch(browser).await.context(browser.program())?;
            let before = tab.capture(false).await?;
            ensure!(!tab.signed_in().await?);
            tab.tap(180, 248).await?;
            tab.type_digits("2460").await?;
            tab.key(false).await?;
            tab.type_digits("8").await?;
            tab.key(true).await?;
            ensure!(
                tab.signed_in().await?,
                "Demo failed in {}",
                browser.program()
            );
            ensure!(tab.capture(false).await? != before);
            tab.close().await;
        }
        Ok(())
    }
}
