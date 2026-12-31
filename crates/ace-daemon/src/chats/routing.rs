//! Resolve explicit destinations and short corrections locally. For automatic
//! routing, validate the model's choice against the request and live tasks.
use super::{MAX_ACTIVE, RunId, Workers, cli, targets};
use ace_protocol::ChatTarget;
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

const MAX_PARTS: usize = 4;

pub(super) fn voice_plan(plan: &str) -> anyhow::Result<String> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct VoicePlan {
        say: String,
    }
    if plan.is_empty() {
        return Ok("I’ll take that on in the background.".into());
    }
    let spoken: VoicePlan = serde_json::from_str(plan)
        .map_err(|_| anyhow::anyhow!("Invalid voice handoff. No task started."))?;
    let text = spoken.say.trim();
    anyhow::ensure!(
        !text.is_empty()
            && text.chars().count() <= 200
            && !text.contains(char::is_control)
            && !text.contains("[[ACE_")
            && !text.contains('`'),
        "Invalid spoken plan. No task started."
    );
    Ok(text.to_owned())
}

#[derive(Default)]
pub(super) struct Options {
    pub voice_chat: bool,
    pub announce_handoff: bool,
    pub active: Vec<(Uuid, i64, String)>,
    // A worker can open a different question without changing its message ID.
    pub questions: HashMap<Uuid, Uuid>,
    pub capacity: usize,
    pub worker_target: Option<ChatTarget>,
    pub context: String,
    pub targets_hint: Option<String>,
}

pub(super) fn capacity(runs: &Workers, chat: Uuid, replacing_main: bool) -> usize {
    let busy = runs.keys().filter(|(id, _)| *id == chat).count();
    (MAX_ACTIVE + usize::from(replacing_main))
        .saturating_sub(busy)
        .clamp(1, MAX_PARTS)
}

#[cfg(test)]
pub(super) fn options(runs: &Workers, chat: Uuid, target: &ChatTarget, text: &str) -> Options {
    options_for(runs, chat, target, target, text)
}

pub(super) fn options_for(
    runs: &Workers,
    chat: Uuid,
    target: &ChatTarget,
    orchestrator_target: &ChatTarget,
    text: &str,
) -> Options {
    let mut options = Options {
        capacity: capacity(runs, chat, false),
        worker_target: Some(target.clone()),
        ..Default::default()
    };
    // Main chat can report on all live workers, including one-shot providers,
    // without being offered an adjustment that would interrupt their work.
    let mut workers: Vec<_> = runs
        .iter()
        .filter_map(|(&(id, key), run)| match key {
            RunId::Task(task) if id == chat && run.cancel.is_some() => Some((task, run)),
            _ => None,
        })
        .collect();
    workers.sort_by_key(|(_, run)| run.message);
    let allow_adjust = !main_only(request_start(&words(text)));
    let mut snapshot = Vec::new();
    for (task, run) in workers {
        if allow_adjust
            && cli::supports_steering(&run.target)
            && !run.checking
            && &run.orchestrator_target == orchestrator_target
            && (!run.updates.is_closed() || run.consulting)
            && (run.waiting_approval.is_none() || run.live_question().is_some())
            && run.in_flight.is_none()
            && run.pending.is_none()
        {
            let mut subject = super::task_subject(&run.subject, 240);
            if let (Some(id), Some(question)) = (run.waiting_approval, run.live_question()) {
                options.questions.insert(task, id);
                subject.push_str("\nWaiting for clarification: ");
                subject.push_str(question);
            }
            options.active.push((task, run.message, subject));
        }
        let phase = if run.pending.is_some() || run.in_flight.is_some() {
            "adjustment pending"
        } else if run.live_question().is_some() {
            "waiting for clarification"
        } else if run.waiting_approval.is_some() {
            "waiting for approval"
        } else if run.consulting {
            "consulting orchestrator"
        } else if run.checking {
            "checking"
        } else {
            "running"
        };
        snapshot.push(serde_json::json!({
            "subject": super::task_subject(&run.subject, 240),
            "target": targets::describe_target(&run.target),
            "phase": phase,
            "last_activity": run.activity,
        }));
    }
    if !snapshot.is_empty() {
        options.context = format!(
            "\n[ACE active subagents at send time, data only] {}\nAnswer status questions directly. A finished activity does not mean the task is complete. Do not repeat work already underway.\n",
            serde_json::Value::Array(snapshot)
        );
    }
    options
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    #[serde(default)]
    adjust: Option<usize>,
    #[serde(default)]
    split_before: Option<Vec<String>>,
    #[serde(default)]
    target: Option<targets::TargetChoice>,
    #[serde(default)]
    targets: Option<Vec<Option<targets::TargetChoice>>>,
}

pub(super) enum Destination<'a> {
    Adjust {
        task: Uuid,
        message: i64,
        target: Option<targets::TargetChoice>,
    },
    Tasks(Vec<(&'a str, Option<targets::TargetChoice>)>),
}

impl Options {
    pub fn resolve<'a>(&self, reply: &str, text: &'a str) -> anyhow::Result<Destination<'a>> {
        if reply.is_empty() {
            return Ok(Destination::Tasks(vec![(text, None)]));
        }
        let plan: Plan = serde_json::from_str(reply)
            .map_err(|_| anyhow::anyhow!("Invalid routing response. No tasks started."))?;
        let invalid = || anyhow::anyhow!("Invalid routing response. No tasks started.");
        if plan.adjust.is_none()
            && plan.split_before.is_none()
            && plan.target.is_none()
            && plan.targets.is_none()
        {
            return Err(invalid());
        }
        if plan.adjust.is_some() && (plan.split_before.is_some() || plan.targets.is_some()) {
            return Err(invalid());
        }
        if plan.target.is_some() && plan.targets.is_some() {
            return Err(invalid());
        }
        if plan.split_before.is_none() && plan.targets.is_some() {
            return Err(invalid());
        }
        let shared_target = plan.target.filter(|t| !t.is_empty());
        if let Some(index) = plan.adjust {
            let (task, message, _) = index
                .checked_sub(1)
                .and_then(|i| self.active.get(i))
                .ok_or_else(|| {
                    anyhow::anyhow!("No matching live task. Choose Adjust to target a task.")
                })?;
            return Ok(Destination::Adjust {
                task: *task,
                message: *message,
                target: shared_target,
            });
        }
        if let Some(starts) = plan.split_before {
            let fallback_target = shared_target.clone().or_else(|| {
                plan.targets
                    .as_ref()
                    .and_then(|list| list.first().and_then(|t| t.clone()))
                    .filter(|t| !t.is_empty())
            });
            // Only allow cuts in the actual request. No generated commands,
            // missing clauses or duplicate work if the model misquotes it.
            let mut parts = Vec::new();
            let mut remaining = text;
            if starts.len() >= self.capacity {
                return Ok(Destination::Tasks(vec![(text, fallback_target)]));
            }
            for start in starts {
                let Some((part, _)) = remaining.split_once(&start) else {
                    return Ok(Destination::Tasks(vec![(text, fallback_target)]));
                };
                if start.trim().is_empty()
                    || !part.chars().any(char::is_alphanumeric)
                    || text.matches(&start).count() != 1
                    || !start.chars().any(char::is_alphanumeric)
                    || part.ends_with(char::is_alphanumeric)
                        && start.starts_with(char::is_alphanumeric)
                {
                    return Ok(Destination::Tasks(vec![(text, fallback_target)]));
                }
                parts.push(part.trim());
                remaining = &remaining[part.len()..];
            }
            parts.push(remaining.trim());
            if let Some(per_part) = plan.targets {
                if per_part.len() != parts.len() {
                    return Err(invalid());
                }
                let assigned = parts
                    .into_iter()
                    .zip(per_part)
                    .map(|(part, choice)| (part, choice.filter(|t| !t.is_empty())))
                    .collect();
                return Ok(Destination::Tasks(assigned));
            }
            let assigned = parts
                .into_iter()
                .map(|part| (part, shared_target.clone()))
                .collect();
            return Ok(Destination::Tasks(assigned));
        }
        Ok(Destination::Tasks(vec![(text, shared_target)]))
    }
}

#[derive(Debug, PartialEq)]
pub(super) enum Route {
    New,
    Delegate,
    Adjust(Uuid),
    Choose,
}

fn words(text: &str) -> String {
    text.split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|w| !w.is_empty())
        // A 1024-character subject can include short words before its latest correction.
        .take(512)
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}

fn request_start(msg: &str) -> &str {
    msg.trim_start_matches("please ")
        .trim_start_matches("can you ")
        .trim_start_matches("could you ")
        .trim_start_matches("would you ")
        .trim_start_matches("can we ")
        .trim_start_matches("let s ")
        .trim_start_matches("please ")
}

fn starts_with_phrase(start: &str, phrases: &[&str]) -> bool {
    phrases.iter().any(|p| {
        start == *p
            || start
                .strip_prefix(p)
                .is_some_and(|tail| tail.starts_with(' '))
    })
}

// In "tell the microphone agent to match the settings button", only
// "microphone" names the recipient. The rest can mention another task.
fn addressed(start: &str) -> Option<(&str, &str)> {
    let (verb, rest) = start.split_once(' ')?;
    if !matches!(verb, "tell" | "ask" | "for" | "on" | "have") {
        return None;
    }
    let rest = rest.strip_prefix("the ").unwrap_or(rest);
    if starts_with_phrase(rest, &["a", "another", "new", "next", "different", "me"]) {
        return None;
    }
    let mut tail = rest;
    for _ in 0..=5 {
        let (word, body) = tail.split_once(' ')?;
        if matches!(word, "task" | "agent" | "subagent" | "worker") {
            let name = rest[..rest.len() - tail.len()].trim_end();
            return (!name.is_empty()).then_some((name, body));
        }
        tail = body;
    }
    None
}

// Apply the same guard locally and when offering targets to the model.
// A question about a worker should leave that worker's turn untouched.
fn main_only(start: &str) -> bool {
    let body = addressed(start).map_or(start, |(_, body)| request_start(body));
    starts_with_phrase(
        body,
        &[
            "separately",
            "unrelated",
            "another task",
            "different question",
            "new question",
            "in parallel",
            "how do",
            "how does",
            "how is",
            "how s",
            "how are",
            "how far",
            "how long",
            "have you",
            "should we",
            "tell me",
            "any progress",
            "any update",
            "any updates",
            "status update",
            "status of",
            "give me a status update",
        ],
    ) || matches!(
        body.split_whitespace().next(),
        Some(
            "what"
                | "why"
                | "when"
                | "where"
                | "who"
                | "which"
                | "is"
                | "are"
                | "was"
                | "were"
                | "did"
                | "does"
                | "has"
                | "will"
                | "explain"
        )
    ) || body == "status"
}

// A full build or a change plus its tests is normally one long task. Only
// skip the estimate for a single, unambiguous instruction. Leave other
// commands, questions and possible split points to the selected model.
pub(super) fn single_workflow(text: &str) -> bool {
    let text = text.trim().trim_end_matches(['.', '!']);
    if text.len() > 512 || text.contains(['.', '?', '!', ';', '\n', ':', '&', '|', '/']) {
        return false;
    }
    // Allow commas between leading verbs, never between possible tasks.
    let text = text
        .to_lowercase()
        .replace("implement, test", "implement test")
        .replace("test, and stage", "test and stage");
    if text.contains(',') || text.split_whitespace().count() > 32 {
        return false;
    }
    let msg = words(&text);
    let start = request_start(&msg);
    if matches!(
        start,
        "run the full test suite"
            | "run the entire test suite"
            | "run all integration tests"
            | "run a full build"
            | "build the release apk"
            | "build a release apk"
    ) {
        return true;
    }
    let Some((verb, rest)) = start.split_once(' ') else {
        return false;
    };
    if !matches!(verb, "implement" | "build" | "refactor" | "fix") {
        return false;
    }
    let scope = rest
        .strip_prefix("and test ")
        .or_else(|| rest.strip_prefix("test and stage "))
        .or_else(|| rest.strip_prefix("and package "))
        .or_else(|| rest.strip_suffix(" and test it"))
        .or_else(|| rest.strip_suffix(" and add tests"))
        .or_else(|| rest.strip_suffix(" and run the full test suite"));
    const AMBIGUOUS: &str =
        "and also then separately parallel or instead but only if unless first another later";
    scope.is_some_and(|scope| {
        !scope
            .split_whitespace()
            .any(|word| AMBIGUOUS.split_whitespace().any(|w| word == w))
    })
}

fn topics(text: &str) -> HashSet<&str> {
    const COMMON: &str = "the for and can you please could would that this make from with also instead just use add change fix update new task one same but actually only not your our should want need don let now how what work more than able says all these those them were are have has needs must";
    text.split_whitespace()
        .filter(|word| word.len() >= 3 && !COMMON.split_whitespace().any(|w| w == *word))
        .collect()
}

pub(super) fn assess<'a>(text: &str, candidates: impl Iterator<Item = (Uuid, &'a str)>) -> Route {
    let msg = words(text);
    let start = request_start(&msg);
    let starts = |phrases: &[&str]| starts_with_phrase(start, phrases);
    if starts(&[
        "new task",
        "new agent",
        "new subagent",
        "delegate",
        "use a subagent",
    ]) {
        return Route::Delegate;
    }
    if main_only(start) || (msg.ends_with(" why") && text.trim_end().ends_with('?')) {
        return Route::New;
    }
    // Give the main chat a chance to separate compound requests, even
    // when the first sentence would be a clear adjustment on its own.
    if msg.split_whitespace().count() > 16
        || text.contains('\n')
        || msg.contains(" and ")
        || msg.contains(" also ")
        || text.contains(';')
    {
        return Route::New;
    }
    let correction = starts(&[
        "actually",
        "instead",
        "i meant",
        "no",
        "correction",
        "one more thing on that",
        "small change",
        "quick correction",
        "change the colour",
        "change the color",
        "that should",
        "it should",
        "they should",
        "that needs",
        "for the same",
        "keep going",
        "i mean",
        "scratch that",
        "change that",
        "change it",
        "make it",
        "make that",
        "use that",
        "keep it",
        "keep that",
        "do that",
        "do it",
        "don t",
        "dont",
        "stop that",
        "wait don t",
        "not that",
        "also make it",
        "also make that",
        "for that",
        "while you re at it",
        "same thing",
        "try again",
        "continue",
    ]) || msg.split_whitespace().any(|w| w == "instead")
        || (starts(&[
            "use", "make", "add", "remove", "move", "change", "include", "also", "switch", "leave",
            "skip", "only",
        ]) && msg
            .split_whitespace()
            .any(|w| matches!(w, "it" | "that" | "those" | "them")));
    let edit = starts(&[
        "use", "make", "change", "move", "remove", "replace", "switch", "keep", "skip", "only",
        "leave", "adjust", "update", "include", "exclude", "rename", "add", "drop", "set", "tweak",
        "don t",
    ]);
    let recipient = addressed(start);
    let terms = topics(recipient.map_or(&msg, |(name, _)| name));
    let mut count = 0;
    let mut best = 0;
    let mut winner = None;
    for (id, subject) in candidates {
        count += 1;
        let subject = words(subject);
        let score = terms.intersection(&topics(&subject)).count();
        if count == 1 || score > best {
            best = score;
            winner = Some(id);
        } else if score == best {
            winner = None;
        }
    }
    // A proposal can mention the same feature in passing. A single matching
    // word is only useful for a short edit, not a new multi-part request.
    let short_edit = terms.len() <= 4
        && (edit
            || msg
                .split_whitespace()
                .any(|w| matches!(w, "should" | "needs" | "must")));
    if count == 0 {
        Route::New
    } else if recipient.is_some() {
        winner
            .filter(|_| best > 0 && best == terms.len())
            .map_or(Route::Choose, Route::Adjust)
    } else if !(correction || (short_edit && best > 0)) {
        Route::New
    } else {
        winner.map_or(Route::Choose, Route::Adjust)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn voice_handoffs_are_speech_only() {
        assert_eq!(
            voice_plan(r#"{"say":"I’ll check the logs."}"#).unwrap(),
            "I’ll check the logs."
        );
        assert!(voice_plan("").is_ok());
        for invalid in [
            r#"{"say":" "}"#,
            r#"{"say":"Go.","adjust":1}"#,
            r#"{"say":"Go.","split_before":["Drop"]}"#,
            r#"{"say":"[[ACE_DELEGATE_abc]]"}"#,
            r#"{"say":"```ace-ui"}"#,
            r#"{"say":"one\ntwo"}"#,
            &format!(r#"{{"say":"{}"}}"#, "a".repeat(201)),
        ] {
            assert!(voice_plan(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn skip_estimation_only_for_clear_single_workflows() {
        for text in [
            "Please run the full test suite.",
            "Build and test the desktop client!",
            "Implement, test and stage offline search",
            "Implement offline search and add tests",
            "Fix the menu and run the full test suite",
            "Could you please implement and test offline search",
            "Let's build a release APK",
        ] {
            assert!(single_workflow(text), "{text}");
        }
        for text in [
            "Run git status",
            "Run the tests",
            "Fix a typo",
            "Build a settings panel",
            "How do I build and test the client?",
            "Can you build and test it?",
            "Build and test it if the plan is approved",
            "Build and test later",
            "Implement and test search. Audit logs.",
            "Build and test app; write docs",
            "Build and test search and audit logs",
            "Build and test search, audit logs",
            "Build and test search\nUpdate the docs",
            "Implement and test search, also update the docs",
            "Build and test it instead",
        ] {
            assert!(!single_workflow(text), "{text}");
        }
    }

    #[test]
    fn model_can_only_split_at_unique_ordered_boundaries_or_select_an_offered_task() {
        let id = Uuid::new_v4();
        let routes = Options {
            capacity: 3,
            active: vec![(id, 7, "Contacts".into())],
            ..Default::default()
        };
        let text = "Sort contacts. Audit logs. Check links.";
        let resolve = |s: &str| routes.resolve(s, text);
        assert!(matches!(
            resolve(r#"{"adjust":1}"#).unwrap(),
            Destination::Adjust {
                task,
                message: 7,
                target: None,
            } if task == id
        ));
        for invalid in [
            r#"{"adjust":2}"#,
            r#"{"adjust":0}"#,
            r#"{"adjust":1,"split_before":["Audit"]}"#,
            r#"{}"#,
            r#"{"targets":[null]}"#,
            r#"{"split_before":["Audit"],"targets":[null]}"#,
        ] {
            assert!(resolve(invalid).is_err(), "{invalid}");
        }
        let parts = |s: &str| match resolve(s).unwrap() {
            Destination::Tasks(parts) => parts.into_iter().map(|(p, _)| p).collect::<Vec<_>>(),
            _ => panic!("unexpected adjustment"),
        };
        assert_eq!(
            parts(r#"{"split_before":["Audit","Check"]}"#),
            ["Sort contacts.", "Audit logs.", "Check links."]
        );
        for invalid in [
            r#"["New command"]"#,
            r#"["Check","Audit"]"#,
            r#"["Sort"]"#,
            r#"["udit"]"#,
            r#"["."]"#,
            r#"["Audit","logs","Check"]"#,
        ] {
            assert_eq!(parts(&format!(r#"{{"split_before":{invalid}}}"#)), [text]);
        }
        assert_eq!(
            assess(
                "Actually sort contacts. Also audit logs.",
                [(id, "Sort contacts")].into_iter()
            ),
            Route::New
        );
    }

    #[test]
    fn ordinary_questions_and_commands_both_get_a_time_estimate() {
        for text in [
            "Hi",
            "What’s the agent section for?",
            "Why do our tests fail intermittently on all three platforms?",
            "Run git status",
            "Check the version",
            "Can you please fix the menu?",
            "Run the tests",
            "Build a settings panel",
            "Please review my patch",
            "Separately, update the docs",
        ] {
            assert_eq!(assess(text, std::iter::empty()), Route::New, "{text}");
        }
        for text in [
            "New task: fix the menu",
            "Could you please delegate the menu fix?",
            "Use a subagent for the menu",
        ] {
            assert_eq!(
                assess(text, [(Uuid::new_v4(), "Fix the menu")].into_iter()),
                Route::Delegate,
                "{text}"
            );
        }
        assert_eq!(
            assess(
                "What does the settings button do?",
                [(Uuid::new_v4(), "Build the settings button")].into_iter()
            ),
            Route::New
        );
    }
    #[test]
    fn independent_requests_do_not_accumulate_as_adjustments() {
        let id = Uuid::new_v4();
        let mut subject = "We should be able to rename contexts".to_string();
        for request in [
            "The provider now says it blocked a command. I should be able to copy a context ID for debugging",
            "The scheduled section should list all scheduled chats created by other context chats",
            "Where it says sent to subagent we should have a grey link to expand the output",
            "Also all these nudges were sent to the same subagent. Why?",
        ] {
            assert_eq!(
                assess(request, [(id, subject.as_str())].into_iter()),
                Route::New,
                "{request}"
            );
            // Also cover tasks that already received unrelated adjustments.
            subject.push(' ');
            subject.push_str(request);
        }
        assert_eq!(
            assess("It should say Rename", [(id, subject.as_str())].into_iter()),
            Route::Adjust(id)
        );
    }

    #[test]
    fn status_and_separate_requests_never_interrupt_a_worker() {
        let tasks = [
            (Uuid::new_v4(), "Build the microphone button"),
            (Uuid::new_v4(), "Build the settings button"),
        ];
        for text in [
            "Any progress?",
            "Any updates on the microphone button?",
            "How’s it going?",
            "Is the settings button ready?",
            "Did the microphone button tests pass?",
            "Can you please give me a status update?",
            "For the settings task, is it ready?",
            "Please, separately, review the settings button.",
            "Run the settings button tests",
        ] {
            for count in 1..=tasks.len() {
                assert_eq!(
                    assess(text, tasks.into_iter().take(count)),
                    Route::New,
                    "{text}"
                );
            }
        }
    }

    #[test]
    fn main_chat_sees_bounded_live_status_separately_from_adjustment_targets() {
        use ace_protocol::{AgentProviderKind, TaskAction, TaskActivity};
        use tokio::sync::{mpsc, oneshot, watch};

        let chat = Uuid::new_v4();
        let target = ChatTarget::from_mode(AgentProviderKind::Codex, Some("dontAsk".into()));
        let (updates, _input) = mpsc::channel(1);
        let worker = |message, subject: &str| super::super::Run {
            request: watch::channel(Uuid::new_v4()).0,
            message,
            schedule: None,
            countdown_cancelled: false,
            adjustment: None,
            activity: Some(TaskActivity {
                action: TaskAction::ReadFiles,
                finished: true,
                at: chrono::Utc::now(),
            }),
            checking: false,
            consulting: false,
            waiting_approval: None,
            routing_question: None,
            team: Default::default(),
            #[cfg(unix)]
            browser: None,
            target: target.clone(),
            orchestrator_target: target.clone(),
            orchestrator_launcher: None,
            dynamic_target: false,
            context: Default::default(),
            dir: Default::default(),
            orchestrator_queries: 0,
            orchestrator_hops: 0,
            subject: subject.into(),
            cancel: Some(oneshot::channel().0),
            stop_signal: watch::channel(false).0,
            idle_paused: watch::channel(false).0,
            restart_signal: watch::channel(false).0,
            updates: updates.clone(),
            pending: None,
            in_flight: None,
            follow_up: None,
        };
        let mut runs = Workers::new();
        let live = Uuid::new_v4();
        let key = || RunId::Task(Uuid::new_v4());
        let mut checking = worker(1, "Invoice");
        checking.target = ChatTarget::from_mode(AgentProviderKind::Custom, None);
        checking.checking = true;
        runs.insert((chat, key()), checking);
        let mut consulting = worker(2, &format!("Search {} use green", "界".repeat(500)));
        consulting.consulting = true;
        consulting.updates = mpsc::channel(1).0;
        runs.insert((chat, RunId::Task(live)), consulting);
        runs.insert((Uuid::new_v4(), key()), worker(3, "Other chat"));
        let mut cancelled = worker(4, "Cancelled");
        cancelled.cancel = None;
        runs.insert((chat, key()), cancelled);
        runs.insert((chat, RunId::Main(5)), worker(5, "Other main"));

        for query in ["Any progress?", "Could you please separately test this?"] {
            let routes = options(&runs, chat, &target, query);
            assert!(routes.active.is_empty());
            assert!(routes.resolve(r#"{"adjust":1}"#, query).is_err());
            for visible in [
                "Invoice",
                "checking",
                "Search",
                "use green",
                "consulting",
                "read_files",
            ] {
                assert!(routes.context.contains(visible));
            }
            for hidden in ["Other chat", "Other main", "Cancelled", &"界".repeat(250)] {
                assert!(!routes.context.contains(hidden));
            }
        }
        let routes = options(
            &runs,
            chat,
            &target,
            "The latest specification takes priority.",
        );
        assert_eq!(routes.worker_target, Some(target.clone()));
        assert_eq!(routes.active.len(), 1);
        assert_eq!(routes.active[0].0, live);

        let question = Uuid::new_v4();
        let mut waiting = worker(6, "Build the racing game");
        waiting.waiting_approval = Some(question);
        waiting.routing_question = Some((question, "Which language?".into()));
        let owner = Uuid::new_v4();
        let mut runs = Workers::new();
        runs.insert((chat, RunId::Task(owner)), waiting);
        let reply = "Blood and Bloodshot please";
        let routes = options(&runs, chat, &target, reply);
        assert!(routes.active[0].2.contains("Which language?"));
        assert_eq!(routes.questions.get(&owner), Some(&question));
        assert!(
            options(&runs, chat, &target, "Any progress?")
                .active
                .is_empty()
        );
        // A later approval on the same pass must stay out of routing.
        runs.get_mut(&(chat, RunId::Task(owner)))
            .unwrap()
            .waiting_approval = Some(Uuid::new_v4());
        let routes = options(&runs, chat, &target, reply);
        assert!(routes.active.is_empty() && routes.questions.is_empty());
    }

    #[test]
    fn explicit_recipient_takes_priority_over_topics_in_the_edit() {
        let mic = Uuid::new_v4();
        let menu = Uuid::new_v4();
        let tasks = [
            (mic, "Build a microphone button"),
            (menu, "Build the settings button"),
        ];
        let route = |text: &str| assess(text, tasks.into_iter());
        assert_eq!(
            route("Tell the microphone agent to match the settings button"),
            Route::Adjust(mic)
        );
        assert_eq!(
            route("For the settings task, leave the microphone button alone"),
            Route::Adjust(menu)
        );
        assert_eq!(route("Ask the button worker to wait"), Route::Choose);
        assert_eq!(
            route("Tell the invoices agent to change the settings"),
            Route::Choose
        );
        assert_eq!(
            route("Tell the invoices button agent to wait"),
            Route::Choose
        );
        assert_eq!(route("Tell me about the microphone task"), Route::New);
    }

    #[test]
    fn corrections_use_subjects_and_never_guess_on_ties() {
        let mic = Uuid::new_v4();
        let menu = Uuid::new_v4();
        let tasks = [
            (mic, "Build a microphone button"),
            (menu, "Build the settings button"),
        ];
        let route = |text: &str| assess(text, tasks.into_iter());
        assert_eq!(
            route("Actually make the microphone green"),
            Route::Adjust(mic)
        );
        assert_eq!(route("Move the settings to the left"), Route::Adjust(menu));
        assert_eq!(route("Make the button smaller"), Route::Choose);
        assert_eq!(route("Use blue instead"), Route::Choose);
        assert_eq!(
            assess("Use blue instead", tasks.into_iter().take(1)),
            Route::Adjust(mic)
        );
        assert_eq!(route("Separately, test the microphone button"), Route::New);
        assert_eq!(route("Also write a changelog"), Route::New);
    }

    #[test]
    fn dynamic_routing_plan_supports_target_per_split_and_adjust_switch() {
        use ace_protocol::AgentProviderKind;
        let id = Uuid::new_v4();
        let routes = Options {
            capacity: 3,
            active: vec![(id, 7, "Contacts".into())],
            ..Default::default()
        };
        let text = "Sort contacts. Audit logs. Check links.";

        // Single task with explicit provider/model/effort.
        let single = routes
            .resolve(
                r#"{"target":{"provider":"claude_code","model":"haiku","effort":"low"}}"#,
                text,
            )
            .unwrap();
        match single {
            Destination::Tasks(parts) => {
                assert_eq!(parts.len(), 1);
                assert_eq!(parts[0].0, text);
                let choice = parts[0].1.as_ref().unwrap();
                assert_eq!(choice.provider, Some(AgentProviderKind::ClaudeCode));
                assert_eq!(choice.model.as_deref(), Some("haiku"));
                assert_eq!(choice.effort.as_deref(), Some("low"));
            }
            _ => panic!("expected single task"),
        }

        // Split with distinct per-part targets (and null = default).
        let split = routes
            .resolve(
                r#"{"split_before":["Audit","Check"],"targets":[{"launcher":"cheap"},null,{"profile":"Strong"}]}"#,
                text,
            )
            .unwrap();
        match split {
            Destination::Tasks(parts) => {
                assert_eq!(parts.len(), 3);
                assert_eq!(parts[0].0, "Sort contacts.");
                assert_eq!(
                    parts[0].1.as_ref().unwrap().launcher.as_deref(),
                    Some("cheap")
                );
                assert_eq!(parts[1].0, "Audit logs.");
                assert!(parts[1].1.is_none());
                assert_eq!(parts[2].0, "Check links.");
                assert_eq!(
                    parts[2].1.as_ref().unwrap().profile.as_deref(),
                    Some("Strong")
                );
            }
            _ => panic!("expected split tasks"),
        }

        // Adjust with mid-run target switch.
        let adj = routes
            .resolve(
                r#"{"adjust":1,"target":{"launcher":"strong","model":"pro"}}"#,
                text,
            )
            .unwrap();
        match adj {
            Destination::Adjust {
                task,
                message,
                target,
            } => {
                assert_eq!(task, id);
                assert_eq!(message, 7);
                let choice = target.unwrap();
                assert_eq!(choice.launcher.as_deref(), Some("strong"));
                assert_eq!(choice.model.as_deref(), Some("pro"));
            }
            _ => panic!("expected adjust"),
        }

        // Reject invalid combinations.
        for bad in [
            r#"{"adjust":1,"targets":[null]}"#,
            r#"{"split_before":["Audit"],"target":{"launcher":"a"},"targets":[null,null]}"#,
            r#"{"split_before":["Audit"],"targets":[null]}"#,
            r#"{"target":{"unknown":true}}"#,
        ] {
            assert!(routes.resolve(bad, text).is_err(), "{bad}");
        }
    }

    #[test]
    fn options_for_offers_steerable_dynamic_worker_across_different_worker_targets() {
        use ace_protocol::AgentProviderKind;
        use tokio::sync::{mpsc, oneshot, watch};

        let chat = Uuid::new_v4();
        let orch =
            ChatTarget::from_mode(AgentProviderKind::Antigravity, Some("full-access".into()));
        let default_sub = ChatTarget::from_mode(AgentProviderKind::Codex, Some("dontAsk".into()));
        let mut dynamic_worker_target = default_sub.clone();
        dynamic_worker_target.model = Some("gpt-5.4-mini".into());

        let (updates, _input) = mpsc::channel(1);
        let mk_run =
            |worker_target: ChatTarget, run_orch: ChatTarget, subject: &str| super::super::Run {
                request: watch::channel(Uuid::new_v4()).0,
                message: 10,
                schedule: None,
                countdown_cancelled: false,
                adjustment: None,
                activity: None,
                checking: false,
                consulting: false,
                waiting_approval: None,
                routing_question: None,
                team: Default::default(),
                #[cfg(unix)]
                browser: None,
                target: worker_target,
                orchestrator_target: run_orch,
                orchestrator_launcher: None,
                dynamic_target: true,
                context: Default::default(),
                dir: Default::default(),
                orchestrator_queries: 0,
                orchestrator_hops: 0,
                subject: subject.into(),
                cancel: Some(oneshot::channel().0),
                stop_signal: watch::channel(false).0,
                idle_paused: watch::channel(false).0,
                restart_signal: watch::channel(false).0,
                updates: updates.clone(),
                pending: None,
                in_flight: None,
                follow_up: None,
            };

        let mut runs = Workers::new();
        let live_id = Uuid::new_v4();
        let stale_orch_id = Uuid::new_v4();
        runs.insert(
            (chat, RunId::Task(live_id)),
            mk_run(dynamic_worker_target, orch.clone(), "Refactor parser"),
        );
        runs.insert(
            (chat, RunId::Task(stale_orch_id)),
            mk_run(
                default_sub.clone(),
                default_sub.clone(),
                "Old chat target task",
            ),
        );

        let routes = options_for(&runs, chat, &default_sub, &orch, "Update the parser");
        assert_eq!(routes.active.len(), 1);
        assert_eq!(routes.active[0].0, live_id);
        assert!(routes.context.contains("codex/gpt-5.4-mini"));
    }
}
