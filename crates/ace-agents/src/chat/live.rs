//! One private stdio app server per Codex task. Only the parent thread's
//! assistant messages, public summaries and action labels are exposed.
use super::{Output, Session, activity, read_record};
use ace_protocol::{ChatTarget, ReplyStatus};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncWriteExt, BufReader},
    process::{ChildStdin, ChildStdout},
};

async fn write(input: &mut ChildStdin, value: Value) -> Result<()> {
    let mut data = serde_json::to_vec(&value)?;
    data.push(b'\n');
    input.write_all(&data).await?;
    Ok(())
}

pub(super) async fn run(
    mut stdin: ChildStdin,
    stdout: ChildStdout,
    target: &ChatTarget,
    prompt: &str,
    mut session: Session,
    mut emit: impl FnMut(Output<'_>) -> Result<()>,
) -> Result<ReplyStatus> {
    let auto = target.options.mode.as_deref() == Some("auto-review");
    let (sandbox, expected) = if target.options.mode.as_deref() == Some("danger-full-access") {
        ("danger-full-access", "dangerFullAccess")
    } else {
        ("workspace-write", "workspaceWrite")
    };
    let policy = if auto { "on-request" } else { "never" };
    let reviewer = if auto { "auto_review" } else { "user" };
    let mut reader = BufReader::new(stdout);
    write(
        &mut stdin,
        json!({"id":1,"method":"initialize","params":{"clientInfo":{
            "name":"ace_controller","title":"ACE Controller","version":env!("CARGO_PKG_VERSION")
        }}}),
    )
    .await?;
    let mut thread = String::new();
    let mut turn = String::new();
    let mut rpc = 3;
    let mut pending = false;
    let mut has_text = false;
    let mut streaming: Option<(String, String)> = None;
    let mut line = Vec::new();
    loop {
        tokio::select! {
            Some(()) = session.updates.recv(), if !turn.is_empty() && !pending => {
                let text = (session.take_update)()?;
                rpc += 1;
                write(&mut stdin,json!({"id":rpc,"method":"turn/steer","params":{
                    "threadId":thread,"expectedTurnId":turn,"input":[{"type":"text","text":text}]
                }})).await?;
                pending = true;
                continue;
            }
            _ = tokio::time::sleep(std::time::Duration::from_secs(300)) => bail!("Agent timed out after five minutes of silence"),
            n = read_record(&mut reader, &mut line, 8*1024*1024) => {
                ensure!(n? != 0,"Codex app server closed before the reply finished");
            }
        }
        let event: Value =
            serde_json::from_slice(&line).context("Invalid Codex app server response")?;
        line.clear();
        if let Some(id) = event.get("id") {
            if event.get("method").is_some() {
                // This non-interactive client never grants a tool permission.
                // Auto-review is handled by Codex itself.
                write(&mut stdin,json!({"id":id,"error":{"code":-32601,"message":"Interactive requests are unavailable in ACE"}})).await?;
                continue;
            }
            if let Some(error) = event.get("error") {
                bail!(
                    "Codex: {}",
                    error["message"]
                        .as_str()
                        .unwrap_or("Request failed")
                        .chars()
                        .take(480)
                        .collect::<String>()
                );
            }
            let result = &event["result"];
            match id.as_u64() {
                Some(1) => {
                    write(&mut stdin, json!({"method":"initialized"})).await?;
                    write(
                        &mut stdin,
                        json!({"id":2,"method":"thread/start","params":{
                            "sandbox":sandbox,"approvalPolicy":policy,"approvalsReviewer":reviewer,
                            "model":target.model,"ephemeral":!target.options.swarm
                        }}),
                    )
                    .await?;
                }
                Some(2) => {
                    ensure!(
                        result["sandbox"]["type"] == expected
                            && result["approvalPolicy"] == policy
                            && (!auto || result["approvalsReviewer"] == reviewer),
                        "Codex did not apply the requested permission mode"
                    );
                    thread = result["thread"]["id"]
                        .as_str()
                        .context("Missing Codex thread")?
                        .into();
                    let mut params = json!({
                        "threadId":thread,"effort":target.options.effort,"input":[{"type":"text","text":prompt}]
                    });
                    if session.task.is_some() {
                        params["summary"] = json!("auto");
                    }
                    write(
                        &mut stdin,
                        json!({"id":3,"method":"turn/start","params":params}),
                    )
                    .await?;
                }
                Some(3) => {
                    turn = result["turn"]["id"]
                        .as_str()
                        .context("Missing Codex turn")?
                        .into()
                }
                Some(n) if n == rpc && pending => {
                    ensure!(result["turnId"] == turn, "Codex steered the wrong turn");
                    pending = false;
                    has_text = false;
                    streaming = None;
                    emit(Output::Adjusted)?;
                }
                _ => {}
            }
            continue;
        }
        let params = &event["params"];
        if thread.is_empty() || params["threadId"] != thread {
            continue;
        }
        match event["method"].as_str() {
            Some("item/agentMessage/delta")
                if session.task.is_some() && !turn.is_empty() && params["turnId"] == turn =>
            {
                if let (Some(id), Some(delta)) =
                    (params["itemId"].as_str(), params["delta"].as_str())
                    && !delta.is_empty()
                {
                    if streaming.as_ref().is_none_or(|(item, _)| item != id) {
                        if has_text {
                            emit(Output::Response("\n\n"))?;
                        }
                        streaming = Some((id.to_owned(), String::new()));
                    }
                    streaming.as_mut().unwrap().1.push_str(delta);
                    emit(Output::Text(delta))?;
                    has_text = true;
                }
            }
            Some("item/completed")
                if !turn.is_empty()
                    && params["turnId"] == turn
                    && params["item"]["type"] == "agentMessage" =>
            {
                let item = &params["item"];
                if let Some(text) = item["text"].as_str().filter(|s| !s.is_empty()) {
                    if streaming
                        .as_ref()
                        .is_some_and(|(id, _)| Some(id.as_str()) == item["id"].as_str())
                    {
                        let (_, sent) = streaming.take().unwrap();
                        if let Some(tail) = text.strip_prefix(&sent).filter(|s| !s.is_empty()) {
                            emit(Output::Text(tail))?;
                        }
                    } else {
                        if has_text {
                            emit(Output::Response("\n\n"))?;
                        }
                        emit(Output::Text(text))?;
                    }
                    has_text = true;
                }
            }
            Some(method @ ("item/started" | "item/completed"))
                if !turn.is_empty() && params["turnId"] == turn =>
            {
                let item = &params["item"];
                // Only explicit public summaries are displayable. A reasoning
                // item without one still supplies a thinking interval.
                if session.task.is_some()
                    && method == "item/completed"
                    && item["type"] == "reasoning"
                    && let Some(parts) = item["summary"].as_array()
                {
                    for part in parts.iter().filter_map(Value::as_str) {
                        if !part.trim().is_empty() {
                            emit(Output::Summary(part.trim()))?;
                        }
                    }
                }
                if let Some(activity) = activity::codex(method, item) {
                    emit(Output::Activity(activity))?;
                }
            }
            Some("turn/completed") if params["turn"]["id"] == turn => {
                return match params["turn"]["status"].as_str() {
                    Some("completed") => Ok(ReplyStatus::Completed),
                    Some("interrupted") => Ok(ReplyStatus::Stopped),
                    _ => bail!(
                        "Codex: {}",
                        params["turn"]["error"]["message"]
                            .as_str()
                            .unwrap_or("Turn failed")
                            .chars()
                            .take(480)
                            .collect::<String>()
                    ),
                };
            }
            _ => {}
        }
    }
}
