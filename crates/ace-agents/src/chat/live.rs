//! One private stdio app server per Codex task. Only the parent thread's
//! assistant messages, public summaries and task activity are exposed.
use super::{LiveUpdate, Output, Session, activity, read_record};
use ace_protocol::{ChatTarget, ReplyStatus};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet, VecDeque};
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
    enum Steering {
        Adjustment,
        Peer,
    }
    let mut pending = None;
    let mut has_text = false;
    let mut streaming: Option<(String, String)> = None;
    // A steer keeps the same thread and turn IDs. Retire earlier items on
    // acknowledgement so their late deltas and completions cannot be reported
    // as the answer to the correction. Keep the same bound as the timeline.
    let mut recent = VecDeque::<(String, bool)>::new();
    // Some server versions only supply the text in deltas. Prefer the final
    // record, and keep separate, bounded fallbacks per item until completion.
    let mut commands = HashMap::<String, activity::output::Buffer>::new();
    let mut active_commands = HashSet::<String>::new();
    let mut summaries = HashMap::<String, (u64, activity::output::Buffer)>::new();
    let mut line = Vec::new();
    loop {
        let silence_limit = if active_commands.is_empty() {
            super::AGENT_IDLE_LIMIT
        } else {
            super::COMMAND_SILENCE_LIMIT
        };
        tokio::select! {
            Some(()) = session.updates.recv(), if !turn.is_empty() && pending.is_none() => {
                let (kind, text) = match (session.take_update)()? {
                    LiveUpdate::Restart => return Ok(ReplyStatus::Stopped),
                    LiveUpdate::Skip => continue,
                    LiveUpdate::Adjustment(text) => (Steering::Adjustment, text),
                    LiveUpdate::Peer(text) => (Steering::Peer, text),
                };
                rpc += 1;
                write(&mut stdin,json!({"id":rpc,"method":"turn/steer","params":{
                    "threadId":thread,"expectedTurnId":turn,"input":[{"type":"text","text":text}]
                }})).await?;
                pending = Some(kind);
                continue;
            }
            _ = super::sleep_unless_paused(silence_limit, &mut session.idle_paused) => {
                if active_commands.is_empty() {
                    bail!("Agent timed out after five minutes of silence");
                }
                bail!("Agent timed out after {}s of silence", silence_limit.as_secs());
            }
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
                // Peer delivery is advisory. A rejected steer must not fail
                // or retry the user's task. The note remains in team status.
                if id.as_u64() == Some(rpc) && matches!(pending, Some(Steering::Peer)) {
                    pending = None;
                    continue;
                }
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
                        params["summary"] = json!("detailed");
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
                Some(n) if n == rpc && pending.is_some() => {
                    ensure!(result["turnId"] == turn, "Codex steered the wrong turn");
                    if matches!(pending.take(), Some(Steering::Peer)) {
                        // Same user message, output stream and activity history.
                        continue;
                    }
                    has_text = false;
                    streaming = None;
                    for (_, closed) in &mut recent {
                        *closed = true;
                    }
                    commands.clear();
                    active_commands.clear();
                    summaries.clear();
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
        let method = event["method"].as_str();
        if method.is_some_and(|m| m.starts_with("item/")) {
            if turn.is_empty() || params["turnId"] != turn {
                continue;
            }
            if let Some(id) = params["itemId"]
                .as_str()
                .or_else(|| params["item"]["id"].as_str())
                .filter(|id| !id.is_empty() && id.len() <= 256)
            {
                let completed = method == Some("item/completed");
                if let Some((_, closed)) = recent.iter_mut().rev().find(|(key, _)| key == id) {
                    if *closed {
                        continue;
                    }
                    *closed = completed;
                } else {
                    if recent.len() == activity::MAX_STEPS {
                        recent.pop_front();
                    }
                    recent.push_back((id.to_owned(), completed));
                }
            }
        }
        match method {
            Some("thread/tokenUsage/updated") if !turn.is_empty() && params["turnId"] == turn => {
                // Each task starts a fresh thread. "total" includes earlier
                // steps and steering updates, so never sum these snapshots.
                if let Some(total) = params["tokenUsage"]["total"]["totalTokens"].as_u64() {
                    emit(Output::Tokens(total))?;
                }
            }
            Some(
                method @ ("item/reasoning/summaryTextDelta" | "item/commandExecution/outputDelta"),
            ) if session.task.is_some() => {
                let (Some(id), Some(delta)) = (
                    params["itemId"]
                        .as_str()
                        .filter(|id| !id.is_empty() && id.len() <= 256),
                    params["delta"].as_str(),
                ) else {
                    continue;
                };
                if method == "item/reasoning/summaryTextDelta" {
                    if summaries.len() < activity::MAX_STEPS || summaries.contains_key(id) {
                        let (index, text) = summaries.entry(id.to_owned()).or_default();
                        let part = params["summaryIndex"].as_u64().unwrap_or_default();
                        if *index != part {
                            text.push("\n\n");
                            *index = part;
                        }
                        text.push(delta);
                    }
                } else if commands.len() < activity::MAX_STEPS || commands.contains_key(id) {
                    commands.entry(id.to_owned()).or_default().push(delta);
                }
            }
            // Main chat uses the same public text stream. The daemon holds
            // possible handoff prefixes before persisting or broadcasting.
            Some("item/agentMessage/delta") => {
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
            Some("item/completed") if params["item"]["type"] == "agentMessage" => {
                let item = &params["item"];
                if let Some(text) = item["text"].as_str().filter(|s| !s.is_empty()) {
                    if streaming
                        .as_ref()
                        .is_some_and(|(id, _)| Some(id.as_str()) == item["id"].as_str())
                    {
                        let (_, sent) = streaming.take().unwrap();
                        let tail = text.strip_prefix(&sent).context(
                            "Codex's final answer disagrees with its streamed text. Check the partial reply before retrying.",
                        )?;
                        if !tail.is_empty() {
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
            Some(method @ ("item/started" | "item/completed")) => {
                let item = &params["item"];
                let id = item["id"].as_str().unwrap_or_default();
                if item["type"] == "commandExecution" && !id.is_empty() && id.len() <= 256 {
                    if method == "item/started" {
                        active_commands.insert(id.to_owned());
                    } else {
                        active_commands.remove(id);
                    }
                }
                if session.task.is_some()
                    && method == "item/completed"
                    && item["type"] == "reasoning"
                {
                    let fallback = summaries.remove(id);
                    let mut parts = activity::public_summary(item).peekable();
                    if parts.peek().is_none()
                        && let Some(text) = fallback.and_then(|(_, b)| b.finish())
                    {
                        emit(Output::Summary(&text))?;
                    }
                    for part in parts {
                        emit(Output::Summary(part))?;
                    }
                }
                if let Some(mut activity) = activity::codex(method, item) {
                    if method == "item/completed"
                        && item["type"] == "commandExecution"
                        && let Some(buffer) = commands.remove(id)
                        && activity.output.is_none()
                    {
                        activity.output = buffer.finish();
                    }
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

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::chat::permissions::{Permissions, Source};
    use std::{process::Stdio, time::Duration};
    use tokio::{process::Command, sync::mpsc, time::timeout};
    use uuid::Uuid;

    async fn steered_answer(final_text: &str) -> Result<String> {
        let mut child = Command::new("sh")
            .args(["-c", r#"
                read -r init
                echo '{"id":1,"result":{}}'
                read -r initialized
                read -r thread
                echo '{"id":2,"result":{"thread":{"id":"t"},"sandbox":{"type":"workspaceWrite"},"approvalPolicy":"never"}}'
                read -r turn
                echo '{"id":3,"result":{"turn":{"id":"a"}}}'
                event() {
                    printf '{"method":"%s","params":{"threadId":"t","turnId":"a",%s}}\n' "$1" "$2"
                }
                event item/started '"item":{"id":"pending","type":"agentMessage"}'
                event item/agentMessage/delta '"itemId":"old","delta":"Before"'
                read -r steer
                echo '{"id":4,"result":{"turnId":"a"}}'
                event item/agentMessage/delta '"itemId":"old","delta":" correction"'
                event item/completed '"item":{"id":"pending","type":"agentMessage","text":"Outdated"}'
                event item/agentMessage/delta '"itemId":"new","delta":"After "'
                event item/completed '"item":{"id":"old","type":"agentMessage","text":"Before correction"}'
                event item/completed "$1"
                event item/completed "$1"
                event turn/completed '"turn":{"id":"a","status":"completed"}'
            "#, "fixture", &format!(r#""item":{{"id":"new","type":"agentMessage","text":"{final_text}"}}"#)])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let (signal, updates) = mpsc::channel(1);
        let session = Session {
            context: Uuid::new_v4(),
            task: Some(Uuid::new_v4()),
            team_session: None,
            source: Source::Agent {
                agent_id: Uuid::new_v4(),
                title: "fixture".into(),
            },
            permissions: Permissions::deny_all(),
            port: 0,
            updates,
            idle_paused: None,
            fallback_target: None,
            restart: None,
            take_update: Box::new(|| Ok(LiveUpdate::Adjustment("Use teal".into()))),
        };
        let target = serde_json::from_value(json!({"provider":"codex","mode":"dontAsk"}))?;
        let mut text = String::new();
        let result = run(
            child.stdin.take().unwrap(),
            child.stdout.take().unwrap(),
            &target,
            "Pick a colour",
            session,
            |event| {
                match event {
                    Output::Text("Before") => signal.try_send(())?,
                    Output::Adjusted => text.clear(),
                    Output::Text(part) | Output::Response(part) => text.push_str(part),
                    _ => {}
                }
                Ok(())
            },
        );
        let status = timeout(Duration::from_secs(2), result).await??;
        assert_eq!(status, ReplyStatus::Completed);
        child.wait().await?;
        Ok(text)
    }

    #[tokio::test]
    async fn steered_reply_ignores_late_items_and_duplicate_completions() {
        assert_eq!(steered_answer("After 🦊").await.unwrap(), "After 🦊");
    }

    #[tokio::test]
    async fn conflicting_final_text_cannot_complete_a_partial_stream() {
        let error = steered_answer("Unexpected rewrite").await.unwrap_err();
        assert!(error.to_string().contains("streamed text"));
    }
}
