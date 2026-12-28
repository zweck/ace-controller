//! One private ACP v1 connection per built-in Antigravity turn. The CLI owns
//! all tools. ACE advertises no filesystem or terminal capabilities.
use super::{
    Output, activity, antigravity,
    permissions::{Permissions, Request, Source, Ticket},
    read_record, spawn, terminate,
};
use ace_protocol::{ChatTarget, ReplyStatus, TaskAction};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    process::Stdio,
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncWriteExt, BufReader},
    process::{ChildStdin, ChildStdout, Command},
    sync::{mpsc, watch},
    time::{Instant, sleep_until, timeout},
};
use uuid::Uuid;

// agy can go quiet until a background command finishes. Bound that wait
// even if the command hangs or the provider never sends its final update.
const COMMAND_SILENCE_LIMIT: Duration = super::COMMAND_SILENCE_LIMIT;

fn sanitize_acp_detail(raw: &str) -> String {
    let clean: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let collapsed = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = String::new();
    for (i, ch) in collapsed.chars().enumerate() {
        if i >= 240 {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

/// Standalone agent runs retain their configurable stall alert and recovery.
pub struct Watchdog {
    pub limit: Duration,
    pub on_stall: Option<Box<dyn FnOnce() -> bool + Send>>,
}
impl Default for Watchdog {
    fn default() -> Self {
        Self {
            limit: super::AGENT_IDLE_LIMIT,
            on_stall: None,
        }
    }
}

impl Watchdog {
    fn silence_limit(&self, running_command: bool) -> Duration {
        if running_command && self.on_stall.is_none() {
            COMMAND_SILENCE_LIMIT
        } else {
            self.limit
        }
    }

    async fn silence(
        &mut self,
        running_command: bool,
        paused: &mut Option<watch::Receiver<bool>>,
    ) -> anyhow::Error {
        let limit = self.silence_limit(running_command);
        super::sleep_unless_paused(limit, paused).await;
        if let Some(alert) = self.on_stall.take()
            && !alert()
        {
            // Notify-only sessions remain available for a manual stop.
            self.on_stall = Some(Box::new(|| false));
            return std::future::pending().await;
        }
        anyhow::anyhow!(
            "Antigravity timed out after {}s of silence",
            limit.as_secs()
        )
    }
}

#[derive(Debug)]
pub struct ReviewClosed(&'static str);

impl std::fmt::Display for ReviewClosed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for ReviewClosed {}

pub struct Review {
    pub permissions: Arc<Permissions>,
    pub source: Source,
}

pub(super) fn command(target: &ChatTarget) -> Command {
    let mut cmd = Command::new("agy");
    cmd.arg("acp");
    if target.options.mode.as_deref() == Some("auto") {
        cmd.arg("--sandbox");
    }
    cmd
}

pub(super) struct Turn<'a> {
    pub prompt: &'a str,
    pub review: Review,
    pub watchdog: Watchdog,
    pub idle_paused: Option<watch::Receiver<bool>>,
    pub fallback_target: Option<&'a ChatTarget>,
}

pub(super) async fn run(
    mut cmd: Command,
    target: &ChatTarget,
    mut turn: Turn<'_>,
    stop: impl Future<Output = Result<()>>,
    output: impl FnMut(Output<'_>) -> Result<()>,
) -> Result<ReplyStatus> {
    let dir = cmd
        .as_std()
        .get_current_dir()
        .context("Missing workspace")?
        .canonicalize()?;
    let cwd = dir
        .to_str()
        .context("Antigravity requires a UTF-8 workspace")?;
    let (mut child, _errors) = spawn(cmd.stdin(Stdio::piped()))?;
    let mut rpc = Connection {
        input: child.stdin.take().unwrap(),
        reader: BufReader::new(child.stdout.take().unwrap()),
        line: vec![],
        id: 0,
        declined: false,
        auto_accept: false,
    };
    let result = tokio::select! {
        biased;
        stopped = stop => stopped.map(|()| ReplyStatus::Stopped),
        res = async {
            let session = tokio::select! {
                error = turn.watchdog.silence(false, &mut turn.idle_paused) => return Err(error),
                result = rpc.open(cwd, target, turn.fallback_target) => result?,
            };
            rpc.turn(&session, cwd, turn, output).await
        } => res,
    };
    terminate(&mut child).await;
    if rpc.declined && !matches!(result, Ok(ReplyStatus::Stopped)) {
        bail!(ReviewClosed("Antigravity permission denied."));
    }
    result
}

struct Connection {
    input: ChildStdin,
    reader: BufReader<ChildStdout>,
    line: Vec<u8>,
    id: u32,
    declined: bool,
    auto_accept: bool,
}

impl Connection {
    async fn send(&mut self, message: Value) -> Result<()> {
        let mut data = serde_json::to_vec(&message)?;
        data.push(b'\n');
        timeout(Duration::from_secs(10), self.input.write_all(&data))
            .await
            .context("Antigravity stopped reading ACP messages")??;
        Ok(())
    }

    async fn read(&mut self) -> Result<Value> {
        ensure!(
            read_record(&mut self.reader, &mut self.line, 4 * 1024 * 1024).await? != 0,
            "Antigravity ACP closed unexpectedly. Check agy acp and sign-in on the host."
        );
        let value: Value =
            serde_json::from_slice(&self.line).context("Invalid Antigravity ACP response")?;
        self.line.clear();
        ensure!(value["jsonrpc"] == "2.0", "Invalid Antigravity RPC version");
        Ok(value)
    }

    async fn unsupported(&mut self, id: &Value) -> Result<()> {
        self.send(json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Unsupported client method"}})).await
    }

    async fn configure(&mut self, method: &str, params: Value) -> Result<Value> {
        self.id += 1;
        self.send(json!({"jsonrpc":"2.0","id":self.id,"method":method,"params":params}))
            .await?;
        loop {
            let mut v = self.read().await?;
            if v.get("method").is_some() {
                if v.get("id").is_some() {
                    self.unsupported(&v["id"]).await?;
                }
                continue;
            }
            ensure!(v["id"] == self.id, "Unexpected Antigravity ACP response");
            if v["error"]["code"] == -32000 {
                bail!("Antigravity needs sign-in on the host.");
            }
            ensure!(
                v["result"].is_object() && v.get("error").is_none(),
                "Antigravity could not complete {method}. Check agy acp, sign-in and the selected options."
            );
            return Ok(v["result"].take());
        }
    }

    async fn open(
        &mut self,
        cwd: &str,
        target: &ChatTarget,
        fallback_target: Option<&ChatTarget>,
    ) -> Result<String> {
        let init = self
            .configure(
                "initialize",
                json!({
                    "protocolVersion":1,"clientCapabilities":{},
                    "clientInfo":{"name":"ace","version":env!("CARGO_PKG_VERSION")}
                }),
            )
            .await?;
        ensure!(
            init["protocolVersion"] == 1,
            "Antigravity must support ACP v1"
        );
        let mut catalog = self
            .configure("session/new", json!({"cwd":cwd,"mcpServers":[]}))
            .await?;
        let session = catalog["sessionId"]
            .as_str()
            .filter(|s| !s.is_empty())
            .context("Missing Antigravity session ID")?
            .to_owned();
        let (model, mut effort) = selection(target, &catalog);
        let fallback_effort = fallback_target.map(|orig| selection(orig, &catalog).1);
        let mode = match target.options.mode.as_deref() {
            // The existing wire ID is a sandboxed policy. Never upgrade saved
            // chats, jobs or loops to agy's more permissive native Auto.
            Some("auto") => Some(antigravity::sandbox_mode(dirs::home_dir().as_deref())),
            Some("native-auto") => Some("auto"),
            Some("full-access") => Some("default"),
            other => other,
        };
        if let Some(value) = model {
            let opt = option(&catalog, "model").context("Antigravity ACP does not offer model")?;
            if opt["currentValue"] != value {
                ensure!(
                    offers(opt, value),
                    "Antigravity ACP does not support the selected model ({value}) on this host."
                );
                catalog = self
                    .configure(
                        "session/set_config_option",
                        json!({
                            "sessionId":session,"configId":opt["id"],"value":value
                        }),
                    )
                    .await?;
            }
        }
        // Voice step-down is opportunistic: if the selected model's live
        // thought_level options omit the stepped-down value, fall back cleanly
        // to the original target's effort instead of failing the turn.
        if let Some(fallback) = fallback_effort
            && let Some(desired) = effort
            && !option(&catalog, "thought_level")
                .is_some_and(|opt| opt["currentValue"] == desired || offers(opt, desired))
        {
            effort = fallback;
        }
        let options = [("model", model), ("thought_level", effort), ("mode", mode)];
        for (key, value) in [("thought_level", effort), ("mode", mode)] {
            let Some(value) = value else { continue };
            let opt = option(&catalog, key)
                .with_context(|| format!("Antigravity ACP does not offer {key}"))?;
            if opt["currentValue"] == value {
                continue;
            }
            ensure!(
                offers(opt, value),
                "Antigravity ACP does not support the selected {key} ({value}) on this host."
            );
            catalog = self
                .configure(
                    "session/set_config_option",
                    json!({
                        "sessionId":session,"configId":opt["id"],"value":value
                    }),
                )
                .await?;
        }
        // Model changes replace the available thinking options. Verify the
        // entire final snapshot before sending any user text.
        for (key, value) in options {
            if let Some(value) = value {
                ensure!(
                    option(&catalog, key).is_some_and(|o| o["currentValue"] == value),
                    "Antigravity did not apply the selected {key} ({value}). Check availability and host policy."
                );
            }
        }
        // Full access is an ACE policy on a verified native Default session.
        // Never accept on the basis of a provider-reported mode alone.
        self.auto_accept = target.options.mode.as_deref() == Some("full-access");
        Ok(session)
    }

    async fn answer(&mut self, id: &Value, selection: Option<&str>) -> Result<()> {
        let outcome = match selection {
            Some(option) => json!({"outcome":"selected","optionId":option}),
            None => json!({"outcome":"cancelled"}),
        };
        self.send(json!({"jsonrpc":"2.0","id":id,"result":{"outcome":outcome}}))
            .await
    }
}

fn option<'a>(catalog: &'a Value, key: &str) -> Option<&'a Value> {
    let mut matches = catalog["configOptions"]
        .as_array()?
        .iter()
        .filter(|o| o["id"] == key);
    let found = matches.next()?;
    matches.next().is_none().then_some(found)
}

fn offers(opt: &Value, value: &str) -> bool {
    opt["options"]
        .as_array()
        .is_some_and(|opts| opts.iter().any(|o| o["value"] == value))
}

fn selection<'a>(target: &'a ChatTarget, catalog: &Value) -> (Option<&'a str>, Option<&'a str>) {
    let model = target.model.as_deref();
    let effort = target.options.effort.as_deref();
    if let Some(id) = model
        && let Some((base, level)) = id.rsplit_once('-')
        && super::choices(&target.provider).1.contains(&level)
        && option(catalog, "model").is_some_and(|o| !offers(o, id) && offers(o, base))
    {
        return (Some(base), effort.or(Some(level)));
    }
    (model, effort)
}

struct Pending {
    ticket: Ticket,
    rpc_id: Value,
    call_id: String,
    allow: String,
    deny: Option<String>,
    linked_read: Option<([String; 2], String)>,
}

fn once(options: &Value, kind: &str) -> Option<String> {
    let opts = options.as_array()?;
    let mut matches = opts.iter().filter(|v| v["kind"] == kind);
    let id = matches.next()?["optionId"].as_str()?;
    if id.trim().is_empty()
        || id.chars().any(char::is_control)
        || id.len() > 256
        || matches.next().is_some()
        || opts.iter().filter(|v| v["optionId"] == id).count() != 1
    {
        return None;
    }
    Some(id.to_owned())
}

// Only ordinary ACP choices with a single unambiguous one-time grant qualify.
// Extra or repeated allow variants require review even under Full access.
fn standard_options(options: &Value) -> bool {
    let mut kinds = HashSet::new();
    let mut ids = HashSet::new();
    options.as_array().is_some_and(|opts| {
        opts.iter().all(|opt| {
            let Some(kind) = opt["kind"].as_str() else {
                return false;
            };
            let Some(id) = opt["optionId"]
                .as_str()
                .filter(|s| s.len() <= 256 && !s.chars().any(char::is_control))
            else {
                return false;
            };
            matches!(
                kind,
                "allow_once" | "allow_always" | "reject_once" | "reject_always"
            ) && !id.trim().is_empty()
                && kinds.insert(kind)
                && ids.insert(id)
        }) && kinds.contains("allow_once")
    })
}

const MAX_DISPLAY_BYTES: usize = 8192;
const MAX_AUTO_COMMAND_BYTES: usize = 256 * 1024;

// Keep only the details needed for review. Displayable result text is
// handled separately, never as part of a permission request.
#[derive(Clone, Default)]
struct Tool {
    kind: String,
    name: String,
    in_progress: bool,
    daemon: bool,
    paths: Vec<String>,
    command: Option<String>,
    command_digest: Option<String>,
    oversized_command: bool,
    cwd: Option<String>,
    bypass: bool,
    unsafe_chars: bool,
    unsafe_details: bool,
    input_digest: Option<String>,
    // ACP may replace display content in an update before sending the
    // final status. Never populate this from a permission request.
    result: Option<String>,
}

fn has_unsafe_chars(s: &str) -> bool {
    s.trim().is_empty()
        || s.chars().any(|c| {
            (c.is_control() && !matches!(c, '\n' | '\t'))
                || matches!(
                    c,
                    '\u{202a}'..='\u{202e}'
                        | '\u{2066}'..='\u{2069}'
                        | '\u{200b}'..='\u{200f}'
                )
        })
}

fn displayable(s: &str) -> bool {
    s.len() <= MAX_DISPLAY_BYTES && !has_unsafe_chars(s)
}

impl Tool {
    fn record_path(&mut self, value: &Value) {
        // agy can report the requested link and its resolved target in
        // separate updates. Check them only when permission is requested.
        let Some(path) = value.as_str() else {
            self.unsafe_details = true;
            return;
        };
        if has_unsafe_chars(path) {
            self.unsafe_chars = true;
            self.unsafe_details = true;
            return;
        }
        if !displayable(path) {
            self.unsafe_details = true;
            return;
        }
        if self.paths.iter().any(|p| p == path) {
            return;
        }
        if self.paths.len() < 2 {
            self.paths.push(path.to_owned());
        } else {
            self.unsafe_details = true;
        }
    }

    fn update(&mut self, call: &Value) {
        // Tool updates are deltas. A progress message may omit the status,
        // tool name or original input.
        if let Some(status) = call["status"].as_str() {
            self.in_progress = status == "in_progress";
        }
        if let Some(kind) = call["kind"].as_str().filter(|s| s.len() < 64) {
            self.kind = kind.to_owned();
        }
        if let Some(name) = call["name"].as_str().filter(|s| s.len() <= 80) {
            self.name = name.to_owned();
        }
        let input = &call["rawInput"];
        if let Some(fields) = input.as_object() {
            if !fields.is_empty() {
                // Distinguish e.g. two different edits at the same path without
                // retaining or sharing their contents.
                self.input_digest = Some(ace_core::auth::hash_token(&input.to_string()));
            }
            for (key, value) in fields {
                match key.to_ascii_lowercase().as_str() {
                    "isdaemon" | "is_daemon" => {
                        self.daemon |= value == true || value == "true";
                    }
                    "bypasssandbox" | "bypass_sandbox" => {
                        self.bypass |= value != false;
                    }
                    "path" | "filepath" | "file_path" | "absolutepath" | "targetfile"
                    | "target_file" | "directorypath" => {
                        self.record_path(value);
                    }
                    "commandline" | "command" => {
                        let Some(s) = value.as_str() else {
                            self.unsafe_details = true;
                            continue;
                        };
                        if has_unsafe_chars(s) {
                            self.unsafe_chars = true;
                            self.unsafe_details = true;
                            continue;
                        }
                        if s.len() > MAX_AUTO_COMMAND_BYTES {
                            self.unsafe_details = true;
                            continue;
                        }
                        let digest = ace_core::auth::hash_token(s);
                        if self
                            .command_digest
                            .as_deref()
                            .is_some_and(|old| old != digest)
                        {
                            self.unsafe_details = true;
                            continue;
                        }
                        self.command_digest = Some(digest);
                        if s.len() <= MAX_DISPLAY_BYTES {
                            self.command = Some(s.to_owned());
                        } else {
                            self.oversized_command = true;
                        }
                    }
                    "cwd" | "workingdirectory" => {
                        let Some(s) = value.as_str() else {
                            self.unsafe_details = true;
                            continue;
                        };
                        if has_unsafe_chars(s) {
                            self.unsafe_chars = true;
                            self.unsafe_details = true;
                            continue;
                        }
                        if !displayable(s) {
                            self.unsafe_details = true;
                            continue;
                        }
                        if self.cwd.as_deref().is_some_and(|old| old != s) {
                            self.unsafe_details = true;
                        }
                        self.cwd = Some(s.to_owned());
                    }
                    _ => {}
                }
            }
        }
        if let Some(locations) = call["locations"].as_array() {
            for location in locations {
                self.record_path(&location["path"]);
            }
        }
    }

    fn can_auto_accept_oversized_command(&self) -> bool {
        self.oversized_command
            && !self.unsafe_details
            && !self.unsafe_chars
            && !self.bypass
            && self.paths.len() <= 1
            && self.action() == TaskAction::Command
    }

    fn running_command(&self) -> bool {
        self.in_progress && !self.daemon && self.action() == TaskAction::Command
    }

    fn action(&self) -> TaskAction {
        match self.kind.as_str() {
            "execute" => TaskAction::Command,
            "edit" | "delete" | "move" => TaskAction::EditFiles,
            "read" => TaskAction::ReadFiles,
            "search" => TaskAction::SearchFiles,
            "fetch" => TaskAction::SearchWeb,
            _ => match self.name.as_str() {
                "run_command" => TaskAction::Command,
                "ReadFile" | "read_file" | "view_file" | "list_dir" => TaskAction::ReadFiles,
                "write_file"
                | "edit_file"
                | "replace_file_content"
                | "multi_replace_file_content" => TaskAction::EditFiles,
                _ => TaskAction::Tool,
            },
        }
    }

    async fn preview(&self) -> Option<(&'static str, String)> {
        if self.unsafe_details || self.bypass || self.oversized_command {
            return None;
        }
        if let [a, b] = self.paths.as_slice() {
            // Reads follow symlinks. Edits, deletes and commands can act on
            // the link itself, so never merge their differing paths.
            if self.action() != TaskAction::ReadFiles || self.command.is_some() {
                return None;
            }
            return Some(("Read", linked_read(a, b).await?));
        }
        if let Some(command) = &self.command {
            let detail = match &self.cwd {
                Some(cwd) => format!("In {cwd}\n\n{command}"),
                None => command.clone(),
            };
            return Some(("Run command", detail));
        }
        let action = match self.action() {
            TaskAction::ReadFiles => "Read",
            TaskAction::EditFiles if self.kind == "delete" => "Delete",
            TaskAction::EditFiles if self.kind != "move" => "Edit",
            TaskAction::SearchFiles => "Search",
            _ => return None,
        };
        Some((action, self.paths.first()?.clone()))
    }
}

// Never resolve a relative path against the daemon's own working directory.
// Both names must identify the same existing target, and agy must have supplied
// the canonical name itself. Don't reveal additional host paths in a review.
async fn linked_read(a: &str, b: &str) -> Option<String> {
    if !Path::new(a).is_absolute() || !Path::new(b).is_absolute() {
        return None;
    }
    let (first, second) = timeout(Duration::from_secs(2), async {
        tokio::try_join!(tokio::fs::canonicalize(a), tokio::fs::canonicalize(b))
    })
    .await
    .ok()?
    .ok()?;
    if first != second {
        return None;
    }
    let real = first.to_str()?;
    let link = if real == a {
        b
    } else if real == b {
        a
    } else {
        return None;
    };
    Some(format!("{link}\nResolves to {real}"))
}

impl Connection {
    async fn turn(
        &mut self,
        session: &str,
        cwd: &str,
        turn: Turn<'_>,
        mut output: impl FnMut(Output<'_>) -> Result<()>,
    ) -> Result<ReplyStatus> {
        let Turn {
            prompt,
            review,
            mut watchdog,
            mut idle_paused,
            fallback_target: _,
        } = turn;
        self.id += 1;
        self.send(
            json!({"jsonrpc":"2.0","id":self.id,"method":"session/prompt","params":{
                "sessionId":session,"prompt":[{"type":"text","text":prompt}]
            }}),
        )
        .await?;
        let (tx, mut answers) = mpsc::unbounded_channel();
        let mut pending: HashMap<Uuid, Pending> = HashMap::new();
        let mut tools: HashMap<String, Tool> = HashMap::new();
        let mut granted = HashSet::new();
        let mut denial = None;
        let mut has_text = false;
        let mut separate = false;
        let mut tail = String::new();
        loop {
            // A human review suspends the provider silence check. Its own
            // deadline is absolute even if agy continues streaming updates.
            let deadline = pending.values().map(|p| p.ticket.deadline).min();
            let running_command = tools.values().any(Tool::running_command);
            let event = tokio::select! {
                biased;
                error = watchdog.silence(running_command, &mut idle_paused), if deadline.is_none() => return Err(error),
                _ = sleep_until(deadline.unwrap_or_else(Instant::now)), if deadline.is_some() => {
                    bail!(ReviewClosed("Antigravity permission expired without approval."));
                }
                Some((id, allow)) = answers.recv() => {
                    if let Some(p) = pending.remove(&id) {
                        let selection = if allow && !self.declined {
                            // The link may have changed while the review was open.
                            if let Some(([a, b], shown)) = &p.linked_read
                                && (linked_read(a, b).await.as_ref() != Some(shown)
                                    || Instant::now() >= p.ticket.deadline)
                            {
                                self.answer(&p.rpc_id, p.deny.as_deref()).await?;
                                bail!(ReviewClosed("ACE could no longer verify the reviewed Antigravity file link."));
                            }
                            granted.insert(p.call_id);
                            Some(p.allow.as_str())
                        } else {
                            self.declined = true;
                            p.deny.as_deref()
                        };
                        self.answer(&p.rpc_id, selection).await?;
                    }
                    continue;
                }
                v = self.read() => v?,
            };
            let params = &event["params"];
            let id = &event["id"];
            let method = event["method"].as_str();
            if method.is_none() {
                ensure!(*id == self.id, "Unexpected response from Antigravity");
                if let Some(err) = event.get("error") {
                    let detail = err["message"]
                        .as_str()
                        .or_else(|| err["data"]["message"].as_str())
                        .map(sanitize_acp_detail)
                        .unwrap_or_default();
                    if detail.is_empty() {
                        bail!("Antigravity ACP failed during the turn.");
                    }
                    bail!("Antigravity ACP failed during the turn. {detail}");
                }
                ensure!(
                    pending.is_empty(),
                    "Antigravity ended while waiting for permission."
                );
                if let Some(reason) = denial {
                    bail!("{reason}");
                }
                ensure!(
                    event["result"]["stopReason"] == "end_turn",
                    "Antigravity stopped before completing the turn."
                );
                ensure!(has_text, "Antigravity returned an empty response.");
                if let Some(last) = tail.lines().rev().find(|s| !s.trim().is_empty()) {
                    let s = last.trim_start_matches(['⚠', '\u{fe0f}', ' ']);
                    if s.starts_with("agent executor error:")
                        || s.starts_with("failed to construct executor:")
                    {
                        let detail = sanitize_acp_detail(s);
                        bail!("Antigravity reported an executor failure. {detail}");
                    }
                }
                return Ok(ReplyStatus::Completed);
            }
            if !id.is_null() {
                if method != Some("session/request_permission") {
                    self.unsupported(id).await?;
                    continue;
                }
                ensure!(
                    id.is_string() || id.is_number(),
                    "Invalid Antigravity request ID"
                );
                ensure!(
                    !pending.values().any(|p| p.rpc_id == *id),
                    "Duplicate Antigravity request"
                );
                let call = &params["toolCall"];
                let call_id = call["toolCallId"].as_str().unwrap_or_default();
                if self.declined
                    || denial.is_some()
                    || params["sessionId"] != session
                    || call_id.trim().is_empty()
                    || granted.contains(call_id)
                    || pending.values().any(|p| p.call_id == call_id)
                    || call_id.len() > 256
                {
                    self.answer(id, None).await?;
                    continue;
                }
                let mut tool = tools.get(call_id).cloned().unwrap_or_default();
                tool.update(call);
                let deny = once(&params["options"], "reject_once");
                if review.permissions.is_deny_all() {
                    self.declined = true;
                    denial = Some("Tool permissions are disabled during read-only consultation.");
                    self.answer(id, deny.as_deref()).await?;
                    continue;
                }
                let Some(allow) = once(&params["options"], "allow_once") else {
                    denial =
                        Some("Antigravity did not offer a unique Allow once option for this tool.");
                    self.answer(id, deny.as_deref()).await?;
                    continue;
                };
                let can_auto_accept = self.auto_accept
                    && pending.is_empty()
                    && standard_options(&params["options"])
                    && antigravity::unattended_allowed(dirs::home_dir().as_deref());
                let Some((action, target)) = tool.preview().await else {
                    if can_auto_accept && tool.can_auto_accept_oversized_command() {
                        granted.insert(call_id.to_owned());
                        self.answer(id, Some(&allow)).await?;
                        continue;
                    }
                    denial = Some(if tool.bypass {
                        "Antigravity blocked a terminal command outside the sandbox."
                    } else if tool.paths.len() > 1 {
                        "ACE blocked the Antigravity request because it could not verify a single file target."
                    } else if tool.unsafe_chars {
                        "ACE blocked the Antigravity request because it contained disallowed control or formatting characters."
                    } else if tool.oversized_command && !tool.unsafe_details {
                        "ACE blocked the Antigravity command because it exceeded the 8 KiB review limit."
                    } else {
                        "ACE could not verify the target of this Antigravity tool request."
                    });
                    self.answer(id, deny.as_deref()).await?;
                    continue;
                };
                if can_auto_accept {
                    granted.insert(call_id.to_owned());
                    self.answer(id, Some(&allow)).await?;
                    continue;
                }
                let linked_read = tool
                    .paths
                    .try_into()
                    .ok()
                    .map(|paths| (paths, target.clone()));
                let ticket = review.permissions.ask(
                    Request {
                        id: Uuid::new_v4(),
                        source: review.source.clone(),
                        workspace: cwd.into(),
                        action: action.into(),
                        tool_digest: ace_core::auth::hash_token(
                            &json!([tool.kind, tool.name, tool.input_digest]).to_string(),
                        ),
                        target,
                    },
                    tx.clone(),
                )?;
                pending.insert(
                    ticket.id,
                    Pending {
                        ticket,
                        rpc_id: id.clone(),
                        call_id: call_id.to_owned(),
                        allow,
                        deny,
                        linked_read,
                    },
                );
                continue;
            }
            if method == Some("$/cancel_request") {
                pending.retain(|_, p| p.rpc_id != params["requestId"]);
                continue;
            }
            if method != Some("session/update") || params["sessionId"] != session {
                continue;
            }
            let update = &params["update"];
            match update["sessionUpdate"].as_str() {
                // A provider-side mode change revokes unattended grants for
                // the rest of this turn, even if the mode later changes back.
                Some("current_mode_update") => {
                    self.auto_accept &= update["currentModeId"] == "default";
                }
                Some("config_option_update") => {
                    self.auto_accept &=
                        option(update, "mode").is_some_and(|o| o["currentValue"] == "default");
                }
                Some("agent_message_chunk") if update["content"]["type"] == "text" => {
                    if let Some(text) = update["content"]["text"].as_str().filter(|s| !s.is_empty())
                    {
                        if separate && has_text {
                            output(Output::Response("\n\n"))?;
                        }
                        separate = false;
                        has_text |= !text.trim().is_empty();
                        tail.push_str(text);
                        if tail.len() > 2048 {
                            tail.drain(..tail.ceil_char_boundary(tail.len() - 2048));
                        }
                        output(Output::Text(text))?;
                    }
                }
                Some("tool_call" | "tool_call_update") => {
                    let Some(key) = update["toolCallId"]
                        .as_str()
                        .filter(|s| !s.is_empty() && s.len() <= 256)
                    else {
                        continue;
                    };
                    let finished =
                        matches!(update["status"].as_str(), Some("completed" | "failed"));
                    let mut tool = tools.remove(key).unwrap_or_default();
                    tool.update(update);
                    let mut event = activity::Event::new(
                        tool.action(),
                        finished,
                        &update["toolCallId"],
                        Some(&tool.name),
                    );
                    event.step.failed = update["status"] == "failed";
                    if update["content"].is_array() {
                        tool.result = activity::output::acp(update);
                    }
                    if finished {
                        event.output = tool.result;
                        pending.retain(|_, p| p.call_id != key);
                    } else {
                        ensure!(tools.len() < 128, "Too many active Antigravity tools");
                        tools.insert(key.to_owned(), tool);
                    }
                    separate = true;
                    output(Output::Activity(event))?;
                }
                // Never forward private thought chunks or raw tool results.
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::broadcast;

    #[test]
    fn only_one_unambiguous_nonpersistent_choice_can_be_forwarded() {
        assert_eq!(
            once(
                &json!([{"kind":"allow_always","optionId":"A"},
            {"kind":"allow_once","optionId":"B"}]),
                "allow_once"
            )
            .as_deref(),
            Some("B")
        );
        for opts in [
            json!([{"kind":"allow_always","optionId":"forever"}]),
            json!([{"kind":"allow_once","optionId":"A"},{"kind":"allow_always","optionId":"A"}]),
            json!([{"kind":"allow_once","optionId":"A"},{"kind":"allow_once","optionId":"B"}]),
            json!([{"kind":"allow_once","optionId":""}]),
        ] {
            assert!(once(&opts, "allow_once").is_none());
        }
    }

    #[test]
    fn unattended_grants_require_unambiguous_standard_options_and_mode() {
        let options = json!([
            {"kind":"allow_always","optionId":"forever"},
            {"kind":"allow_once","optionId":"once"},
            {"kind":"reject_once","optionId":"deny"}
        ]);
        assert!(standard_options(&options));
        for extra in [
            json!({"kind":"allow_once", "optionId":"other"}),
            json!({"kind":"allow_always", "optionId":"another"}),
            json!({"kind":"reject_always", "optionId":"once"}),
            json!({"kind":"allow_session", "optionId":"session"}),
            json!({"kind":"reject_always", "optionId":"   "}),
            json!({}),
        ] {
            let mut ambiguous = options.clone();
            ambiguous.as_array_mut().unwrap().push(extra);
            assert!(!standard_options(&ambiguous));
        }
        assert!(!standard_options(
            &json!([{"kind":"allow_always","optionId":"always"}])
        ));
        let conflicting = json!({"configOptions":[
            {"id":"mode","currentValue":"default"}, {"id":"mode","currentValue":"plan"}
        ]});
        assert!(option(&conflicting, "mode").is_none());
    }

    #[tokio::test]
    async fn preview_requires_an_unambiguous_target_and_rejects_sandbox_escape() {
        let mut tool = Tool::default();
        tool.update(
            &json!({"kind":"read","rawInput":{"Path":"/demo/SKILL.md","Content":"private"}}),
        );
        assert_eq!(
            tool.preview().await,
            Some(("Read", "/demo/SKILL.md".into()))
        );
        tool.update(&json!({"locations":[{"path":"/another"}]}));
        assert_eq!(tool.preview().await, None);
        let mut shell = Tool::default();
        shell.update(&json!({"kind":"execute","rawInput":{"CommandLine":"pwd","Cwd":"/tmp"}}));
        assert_eq!(
            shell.preview().await,
            Some(("Run command", "In /tmp\n\npwd".into()))
        );
        shell.update(&json!({"rawInput":{"BypassSandbox":true}}));
        shell.update(&json!({"rawInput":{"BypassSandbox":false}}));
        assert_eq!(shell.preview().await, None);
        assert!(!displayable("benign\u{202e}other"));
        assert!(!displayable(&"a".repeat(8193)));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn only_a_verified_link_and_its_read_target_can_share_a_permission() {
        use std::{fs, os::unix::fs::symlink};
        let dir = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("ace-read-{}", Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        let link = dir.join("link");
        let real = dir.join("target");
        let other = dir.join("different");
        fs::write(&real, "private").unwrap();
        fs::write(&other, "private").unwrap();
        symlink("target", &link).unwrap();
        let mut read = Tool::default();
        read.update(&json!({"kind":"read", "rawInput":{"Path":link}}));
        read.update(&json!({"locations":[{"path":real},{"path":link}]}));
        let detail = format!("{}\nResolves to {}", link.display(), real.display());
        assert_eq!(read.preview().await, Some(("Read", detail.clone())));
        let mut reversed = Tool::default();
        reversed.update(&json!({"name":"read_file","rawInput":{"Path":real}}));
        reversed.update(&json!({"rawInput":{"Path":link}}));
        assert_eq!(reversed.preview().await, Some(("Read", detail)));
        for conflict in [
            json!({"kind":"delete"}),
            json!({"kind":"edit"}),
            json!({"rawInput":{"CommandLine":"pwd"}}),
            json!({"rawInput":{"BypassSandbox":true}}),
            json!({"locations":[{"path":other}]}),
            json!({"locations":[{"path":"\u{202e}"}]}),
        ] {
            let mut tool = read.clone();
            tool.update(&conflict);
            assert_eq!(tool.preview().await, None);
        }
        // Decisions must use the link at request time, not an earlier update.
        fs::remove_file(&link).unwrap();
        symlink("different", &link).unwrap();
        assert_eq!(read.preview().await, None);
        fs::remove_file(&other).unwrap();
        assert_eq!(read.preview().await, None);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn only_running_commands_extend_the_default_silence_limit() {
        let watchdog = Watchdog::default();
        let mut tool = Tool::default();
        tool.update(&json!({"name":"run_command","status":"pending"}));
        assert!(!tool.running_command());
        tool.update(&json!({"status":"in_progress"}));
        tool.update(&json!({"title":"Building"}));
        assert!(tool.running_command());
        assert_eq!(watchdog.silence_limit(true), Duration::from_secs(1800));
        assert_eq!(watchdog.silence_limit(false), Duration::from_secs(300));
        for change in [
            json!({"status":"completed"}),
            json!({"status":"failed"}),
            json!({"kind":"read","name":"read_file"}),
            json!({"rawInput":{"IsDaemon":true}}),
        ] {
            let mut updated = tool.clone();
            updated.update(&change);
            assert!(!updated.running_command());
        }
        let standalone = Watchdog {
            limit: Duration::from_secs(45),
            on_stall: Some(Box::new(|| true)),
        };
        assert_eq!(standalone.silence_limit(true), standalone.limit);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn quiet_command_survives_the_idle_limit_until_it_finishes() {
        let mut cmd = Command::new("sh");
        cmd.current_dir(std::env::temp_dir()).args(["-c", r#"
            read -r init
            echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1}}'
            read -r new
            echo '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"ours"}}'
            read -r prompt
            echo '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"ours","update":{"sessionUpdate":"tool_call","toolCallId":"build","name":"run_command","kind":"execute","status":"pending","rawInput":{"NotificationTimeoutSeconds":600}}}}'
            echo '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"ours","update":{"sessionUpdate":"tool_call_update","toolCallId":"build","status":"in_progress"}}}'
            echo '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"ours","update":{"sessionUpdate":"tool_call_update","toolCallId":"other","status":"completed"}}}'
            sleep 0.5
            echo '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"ours","update":{"sessionUpdate":"tool_call_update","toolCallId":"build","status":"completed"}}}'
            echo '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"ours","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"verified"}}}}'
            echo '{"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn"}}'
        "#]);
        let (events, _) = broadcast::channel(4);
        let review = Review {
            permissions: Permissions::new(events),
            source: Source::Chat {
                chat_id: Uuid::new_v4(),
                message_id: 1,
                task_id: None,
                title: "build".into(),
            },
        };
        let target = serde_json::from_value(json!({"provider":"antigravity"})).unwrap();
        let mut reply = String::new();
        let status = run(
            cmd,
            &target,
            Turn {
                prompt: "test",
                review,
                watchdog: Watchdog {
                    limit: Duration::from_millis(250),
                    on_stall: None,
                },
                idle_paused: None,
                fallback_target: None,
            },
            std::future::pending(),
            |event| {
                if let Output::Text(text) = event {
                    reply.push_str(text);
                }
                Ok(())
            },
        )
        .await;
        assert_eq!(status.unwrap(), ReplyStatus::Completed);
        assert_eq!(reply, "verified");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn review_suspends_silence_limit_but_cannot_outlive_the_turn() {
        let mut cmd = Command::new("sh");
        cmd.current_dir(std::env::temp_dir()).args(["-c", r#"
            read -r init
            echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1}}'
            read -r new
            echo '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"ours"}}'
            read -r prompt
            echo '{"jsonrpc":"2.0","id":"foreign","method":"session/request_permission","params":{"sessionId":"wrong","toolCall":{"kind":"read","toolCallId":"a","rawInput":{"Path":"/bad"}},"options":[{"kind":"allow_once","optionId":"yes"}]}}'
            read -r answer
            case "$answer" in *cancelled*) ;; *) exit 1;; esac
            echo '{"jsonrpc":"2.0","id":0,"method":"session/request_permission","params":{"sessionId":"ours","toolCall":{"kind":"read","toolCallId":"a","locations":[{"path":"/demo"}]},"options":[{"kind":"allow_once","optionId":"read"}]}}'
            read -r decision
            case "$decision" in *'"optionId":"read"'*) ;; *) exit 1;; esac
            echo '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"ours","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"done"}}}}'
            echo '{"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn"}}'
        "#]);
        let (events, mut rx) = broadcast::channel(4);
        let permissions = Permissions::new(events);
        let review = Review {
            permissions: permissions.clone(),
            source: Source::Agent {
                agent_id: Uuid::new_v4(),
                title: "review".into(),
            },
        };
        let target: ChatTarget = serde_json::from_value(json!({"provider":"antigravity"})).unwrap();
        let simulate = async {
            timeout(Duration::from_secs(2), rx.recv())
                .await
                .unwrap()
                .unwrap();
            tokio::time::sleep(Duration::from_millis(400)).await;
            let items = permissions.list();
            assert_eq!(items.len(), 1);
            assert_eq!(items[0].target, "/demo");
            assert!(permissions.decide(items[0].id, true).is_some());
        };
        let task = run(
            cmd,
            &target,
            Turn {
                prompt: "test",
                review,
                watchdog: Watchdog {
                    limit: Duration::from_millis(250),
                    on_stall: None,
                },
                idle_paused: None,
                fallback_target: None,
            },
            std::future::pending(),
            |_| Ok(()),
        );
        let (status, ()) = tokio::join!(task, simulate);
        assert_eq!(status.unwrap(), ReplyStatus::Completed);
        assert!(permissions.list().is_empty());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn deny_all_rejects_acp_tool_permission_without_blocking() {
        let mut cmd = Command::new("sh");
        cmd.current_dir(std::env::temp_dir()).args(["-c", r#"
            read -r init
            echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1}}'
            read -r new
            echo '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"ours"}}'
            read -r prompt
            echo '{"jsonrpc":"2.0","id":0,"method":"session/request_permission","params":{"sessionId":"ours","toolCall":{"kind":"read","toolCallId":"a","locations":[{"path":"/demo"}]},"options":[{"kind":"allow_once","optionId":"yes"},{"kind":"reject_once","optionId":"no"}]}}'
            read -r decision
            case "$decision" in *'"optionId":"no"'*) ;; *) exit 1;; esac
            echo '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"ours","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"declined"}}}}'
            echo '{"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn"}}'
        "#]);
        let permissions = Permissions::deny_all();
        let review = Review {
            permissions: permissions.clone(),
            source: Source::Agent {
                agent_id: Uuid::new_v4(),
                title: "consult".into(),
            },
        };
        let target: ChatTarget = serde_json::from_value(json!({"provider":"antigravity"})).unwrap();
        let err = run(
            cmd,
            &target,
            Turn {
                prompt: "test",
                review,
                watchdog: Watchdog {
                    limit: Duration::from_secs(2),
                    on_stall: None,
                },
                idle_paused: None,
                fallback_target: None,
            },
            std::future::pending(),
            |_| Ok(()),
        )
        .await
        .expect_err("deny_all should reject tool permissions and fail closed");
        assert!(
            err.to_string().contains("permission denied")
                || err.to_string().contains("read-only consultation"),
            "unexpected error: {err}"
        );
        assert!(permissions.list().is_empty());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn voice_step_down_uses_low_when_offered_and_falls_back_when_unavailable() {
        async fn run_case(
            catalog_mode: &str,
            target: ChatTarget,
            fallback: Option<ChatTarget>,
        ) -> Result<String> {
            let mut cmd = Command::new("sh");
            cmd.current_dir(std::env::temp_dir()).args([
                "-c",
                r#"
                mode="$1"
                read -r init
                echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1}}'
                read -r new
                case "$mode" in
                    with_low)
                        opts='[{"id":"model","currentValue":"gemini-4-carbon","options":[{"value":"gemini-4-carbon"},{"value":"gemini-4-neon"}]},{"id":"thought_level","currentValue":"medium","options":[{"value":"low"},{"value":"medium"},{"value":"high"},{"value":"xhigh"}]},{"id":"mode","currentValue":"default","options":[{"value":"default"},{"value":"plan"}]}]'
                        ;;
                    no_low)
                        opts='[{"id":"model","currentValue":"gemini-4-carbon","options":[{"value":"gemini-4-carbon"},{"value":"gemini-4-neon"}]},{"id":"thought_level","currentValue":"medium","options":[{"value":"medium"},{"value":"high"},{"value":"xhigh"}]},{"id":"mode","currentValue":"default","options":[{"value":"default"},{"value":"plan"}]}]'
                        ;;
                    no_thought)
                        opts='[{"id":"model","currentValue":"gemini-pro-orchestrator","options":[{"value":"gemini-pro-orchestrator"}]},{"id":"mode","currentValue":"default","options":[{"value":"default"}]}]'
                        ;;
                esac
                printf '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"s1","configOptions":%s}}\n' "$opts"
                cur_model="gemini-4-carbon"
                cur_effort="none"
                [ "$mode" = "no_thought" ] && cur_model="gemini-pro-orchestrator"
                [ "$mode" != "no_thought" ] && cur_effort="medium"
                while IFS= read -r line; do
                    case "$line" in
                        *'"method":"session/set_config_option"'*)
                            id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
                            cfg=$(printf '%s' "$line" | sed -n 's/.*"configId":"\([^"]*\)".*/\1/p')
                            val=$(printf '%s' "$line" | sed -n 's/.*"value":"\([^"]*\)".*/\1/p')
                            [ "$cfg" = "model" ] && cur_model="$val"
                            [ "$cfg" = "thought_level" ] && cur_effort="$val"
                            if [ "$mode" = "with_low" ]; then
                                opts=$(printf '[{"id":"model","currentValue":"%s","options":[{"value":"gemini-4-carbon"},{"value":"gemini-4-neon"}]},{"id":"thought_level","currentValue":"%s","options":[{"value":"low"},{"value":"medium"},{"value":"high"},{"value":"xhigh"}]},{"id":"mode","currentValue":"default","options":[{"value":"default"},{"value":"plan"}]}]' "$cur_model" "$cur_effort")
                            elif [ "$mode" = "no_low" ]; then
                                opts=$(printf '[{"id":"model","currentValue":"%s","options":[{"value":"gemini-4-carbon"},{"value":"gemini-4-neon"}]},{"id":"thought_level","currentValue":"%s","options":[{"value":"medium"},{"value":"high"},{"value":"xhigh"}]},{"id":"mode","currentValue":"default","options":[{"value":"default"},{"value":"plan"}]}]' "$cur_model" "$cur_effort")
                            fi
                            printf '{"jsonrpc":"2.0","id":%s,"result":{"configOptions":%s}}\n' "$id" "$opts"
                            ;;
                        *'"method":"session/prompt"'*)
                            id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
                            printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"%s/%s"}}}}\n' "$cur_model" "$cur_effort"
                            printf '{"jsonrpc":"2.0","id":%s,"result":{"stopReason":"end_turn"}}\n' "$id"
                            exit 0
                            ;;
                    esac
                done
                "#,
                "fixture",
                catalog_mode,
            ]);
            let (events, _) = broadcast::channel(4);
            let review = Review {
                permissions: Permissions::new(events),
                source: Source::Agent {
                    agent_id: Uuid::new_v4(),
                    title: "voice-acp".into(),
                },
            };
            let mut reply = String::new();
            let status = run(
                cmd,
                &target,
                Turn {
                    prompt: "hello",
                    review,
                    watchdog: Watchdog {
                        limit: Duration::from_secs(2),
                        on_stall: None,
                    },
                    idle_paused: None,
                    fallback_target: fallback.as_ref(),
                },
                std::future::pending(),
                |event| {
                    if let Output::Text(text) = event {
                        reply.push_str(text);
                    }
                    Ok(())
                },
            )
            .await?;
            assert_eq!(status, ReplyStatus::Completed);
            Ok(reply)
        }

        let orig: ChatTarget = serde_json::from_value(json!({
            "provider":"antigravity","model":"gemini-4-neon-xhigh","mode":"full-access"
        }))
        .unwrap();
        let voice = crate::chat::voice_target(&orig, None).await.unwrap();
        assert_eq!(
            run_case("with_low", voice.clone(), Some(orig.clone()))
                .await
                .unwrap(),
            "gemini-4-neon/low"
        );
        assert_eq!(
            run_case("no_low", voice.clone(), Some(orig.clone()))
                .await
                .unwrap(),
            "gemini-4-neon/xhigh"
        );
        // Without fallback (explicit user choice), unsupported thought_level still fails closed.
        let err = run_case("no_low", voice, None).await.unwrap_err();
        assert!(
            err.to_string().contains("thought_level (low)"),
            "unexpected error: {err}"
        );

        let no_thought_orig: ChatTarget = serde_json::from_value(json!({
            "provider":"antigravity","model":"gemini-pro-orchestrator","mode":"full-access"
        }))
        .unwrap();
        let no_thought_voice = crate::chat::voice_target(&no_thought_orig, None)
            .await
            .unwrap();
        assert_eq!(
            run_case("no_thought", no_thought_voice, Some(no_thought_orig))
                .await
                .unwrap(),
            "gemini-pro-orchestrator/none"
        );
    }

    #[tokio::test]
    async fn oversized_command_is_unpreviewable_for_review_and_gated_for_auto_accept() {
        let big = format!("python3 - <<'PY'\n{}\nPY", "x".repeat(9500));
        let mut tool = Tool::default();
        tool.update(&json!({
            "kind": "execute",
            "name": "run_command",
            "rawInput": { "CommandLine": big }
        }));
        assert_eq!(tool.preview().await, None);
        assert!(tool.can_auto_accept_oversized_command());
        // Identical delta preserves eligibility.
        tool.update(&json!({ "rawInput": { "CommandLine": big } }));
        assert!(tool.can_auto_accept_oversized_command());

        // Conflicting command delta revokes auto-accept eligibility.
        let mut conflict = tool.clone();
        conflict.update(&json!({ "rawInput": { "CommandLine": format!("{big}\n# extra") } }));
        assert!(!conflict.can_auto_accept_oversized_command());

        // BypassSandbox revokes auto-accept eligibility.
        let mut bypass = tool.clone();
        bypass.update(&json!({ "rawInput": { "BypassSandbox": true } }));
        assert!(!bypass.can_auto_accept_oversized_command());

        // Multiple paths revoke auto-accept eligibility.
        let mut multi = tool.clone();
        multi.update(&json!({ "locations": [{ "path": "/a" }, { "path": "/b" }] }));
        assert!(!multi.can_auto_accept_oversized_command());

        // Disallowed bidi/control chars fail closed.
        let mut bidi = Tool::default();
        bidi.update(&json!({
            "kind": "execute",
            "name": "run_command",
            "rawInput": { "CommandLine": format!("{}\u{202e}", "a".repeat(9000)) }
        }));
        assert!(bidi.unsafe_chars);
        assert!(!bidi.can_auto_accept_oversized_command());

        // Commands above the hard 256 KiB auto-accept ceiling fail closed.
        let mut huge = Tool::default();
        huge.update(&json!({
            "kind": "execute",
            "name": "run_command",
            "rawInput": { "CommandLine": "a".repeat(MAX_AUTO_COMMAND_BYTES + 1) }
        }));
        assert!(!huge.can_auto_accept_oversized_command());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn acp_oversized_command_auto_accepts_only_when_clean_in_full_access() {
        async fn run_oversized_case(mode: &str, variant: &str) -> Result<String> {
            let mut cmd = Command::new("sh");
            cmd.current_dir(std::env::temp_dir()).args([
                "-c",
                r#"
                variant="$1"
                read -r init
                echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1}}'
                read -r new
                echo '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"s1","configOptions":[{"id":"mode","currentValue":"default","options":[{"value":"default"},{"value":"plan"}]}]}}'
                read -r prompt
                big=$(printf '%09500d' 0 | tr '0' 'x')
                case "$variant" in
                    clean)
                        printf '{"jsonrpc":"2.0","id":"p1","method":"session/request_permission","params":{"sessionId":"s1","toolCall":{"toolCallId":"t1","kind":"execute","name":"run_command","rawInput":{"CommandLine":"echo %s"}},"options":[{"kind":"allow_once","optionId":"once"},{"kind":"reject_once","optionId":"no"}]}}\n' "$big"
                        ;;
                    bidi)
                        printf '{"jsonrpc":"2.0","id":"p1","method":"session/request_permission","params":{"sessionId":"s1","toolCall":{"toolCallId":"t1","kind":"execute","name":"run_command","rawInput":{"CommandLine":"echo %s\\u202e"}},"options":[{"kind":"allow_once","optionId":"once"},{"kind":"reject_once","optionId":"no"}]}}\n' "$big"
                        ;;
                    bypass)
                        printf '{"jsonrpc":"2.0","id":"p1","method":"session/request_permission","params":{"sessionId":"s1","toolCall":{"toolCallId":"t1","kind":"execute","name":"run_command","rawInput":{"CommandLine":"echo %s","BypassSandbox":true}},"options":[{"kind":"allow_once","optionId":"once"},{"kind":"reject_once","optionId":"no"}]}}\n' "$big"
                        ;;
                esac
                read -r decision
                case "$decision" in
                    *'"optionId":"once"'*)
                        echo '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"ran-clean-big"}}}}'
                        ;;
                    *'"optionId":"no"'*)
                        echo '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"denied-big"}}}}'
                        ;;
                    *) exit 1 ;;
                esac
                echo '{"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn"}}'
                "#,
                "fixture",
                variant,
            ]);
            let (events, _) = broadcast::channel(4);
            let review = Review {
                permissions: Permissions::new(events),
                source: Source::Agent {
                    agent_id: Uuid::new_v4(),
                    title: "oversized".into(),
                },
            };
            let target: ChatTarget = serde_json::from_value(json!({
                "provider": "antigravity",
                "mode": mode,
            }))
            .unwrap();
            let mut reply = String::new();
            let status = run(
                cmd,
                &target,
                Turn {
                    prompt: "test",
                    review,
                    watchdog: Watchdog {
                        limit: Duration::from_secs(2),
                        on_stall: None,
                    },
                    idle_paused: None,
                    fallback_target: None,
                },
                std::future::pending(),
                |event| {
                    if let Output::Text(text) = event {
                        reply.push_str(text);
                    }
                    Ok(())
                },
            )
            .await?;
            assert_eq!(status, ReplyStatus::Completed);
            Ok(reply)
        }

        // Interactive mode rejects oversized commands with an actionable 8 KiB review limit message.
        let err = run_oversized_case("default", "clean").await.unwrap_err();
        assert!(
            err.to_string().contains("exceeded the 8 KiB review limit"),
            "unexpected interactive error: {err}"
        );

        // Bidi formatting chars and BypassSandbox are always rejected even in full-access.
        let bidi_err = run_oversized_case("full-access", "bidi").await.unwrap_err();
        assert!(
            bidi_err
                .to_string()
                .contains("disallowed control or formatting characters"),
            "unexpected bidi error: {bidi_err}"
        );
        let bypass_err = run_oversized_case("full-access", "bypass")
            .await
            .unwrap_err();
        assert!(
            bypass_err.to_string().contains("outside the sandbox"),
            "unexpected bypass error: {bypass_err}"
        );

        // Full-access auto-accepts clean oversized commands when host policy permits unattended grants.
        if antigravity::unattended_allowed(dirs::home_dir().as_deref()) {
            let reply = run_oversized_case("full-access", "clean").await.unwrap();
            assert_eq!(reply, "ran-clean-big");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn acp_error_and_executor_failure_preserve_sanitized_detail() {
        async fn run_err_case(mode: &str) -> anyhow::Error {
            let mut cmd = Command::new("sh");
            // Some shells expand \n in echo arguments, splitting a JSON record across lines.
            cmd.current_dir(std::env::temp_dir()).args([
                "-c",
                r#"
                read -r init
                printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1}}'
                read -r new
                printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"s1"}}'
                read -r prompt
                if [ "$1" = "rpc_error" ]; then
                    printf '%s\n' '{"jsonrpc":"2.0","id":3,"error":{"code":-32603,"message":"API timed out after 300 seconds\nwith no answer"}}'
                else
                    printf '%s\n' '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"Working...\n⚠ agent executor error: 300s API stream timeout\n\n"}}}}'
                    printf '%s\n' '{"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn"}}'
                fi
                "#,
                "fixture",
                mode,
            ]);
            let (events, _) = broadcast::channel(4);
            let review = Review {
                permissions: Permissions::new(events),
                source: Source::Agent {
                    agent_id: Uuid::new_v4(),
                    title: "err-detail".into(),
                },
            };
            let target: ChatTarget =
                serde_json::from_value(json!({"provider":"antigravity"})).unwrap();
            run(
                cmd,
                &target,
                Turn {
                    prompt: "test",
                    review,
                    watchdog: Watchdog {
                        limit: Duration::from_secs(2),
                        on_stall: None,
                    },
                    idle_paused: None,
                    fallback_target: None,
                },
                std::future::pending(),
                |_| Ok(()),
            )
            .await
            .unwrap_err()
        }

        let rpc_err = run_err_case("rpc_error").await.to_string();
        assert!(
            rpc_err.starts_with("Antigravity ACP failed during the turn."),
            "{rpc_err}"
        );
        assert!(
            rpc_err.contains("API timed out after 300 seconds with no answer"),
            "{rpc_err}"
        );

        let exec_err = run_err_case("executor_error").await.to_string();
        assert!(
            exec_err.starts_with("Antigravity reported an executor failure."),
            "{exec_err}"
        );
        assert!(exec_err.contains("300s API stream timeout"), "{exec_err}");
    }

    // Optional real compatibility check. No model prompt or user content is sent.
    #[tokio::test]
    #[ignore = "requires a signed-in agy installation and a local language server socket"]
    async fn installed_acp_can_open_and_configure_a_session() {
        let dir = std::env::temp_dir().join(format!("ace-acp-{}", Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        for mode in ["plan", "full-access"] {
            let target: ChatTarget = serde_json::from_value(json!({
                "provider":"antigravity","model":"gemini-4-neon-xhigh","mode":mode
            }))
            .unwrap();
            let mut cmd = command(&target);
            cmd.args(["--sandbox", "--disable-telemetry"])
                .current_dir(&dir)
                .stdin(Stdio::piped());
            let (mut child, _stderr) = spawn(&mut cmd).unwrap();
            let mut rpc = Connection {
                input: child.stdin.take().unwrap(),
                reader: BufReader::new(child.stdout.take().unwrap()),
                line: vec![],
                id: 0,
                declined: false,
                auto_accept: false,
            };
            let result = timeout(
                Duration::from_secs(30),
                rpc.open(dir.to_str().unwrap(), &target, None),
            )
            .await;
            terminate(&mut child).await;
            result.unwrap().unwrap();
            assert_eq!(rpc.auto_accept, mode == "full-access");
        }
        let _ = std::fs::remove_dir(&dir);
    }
}
