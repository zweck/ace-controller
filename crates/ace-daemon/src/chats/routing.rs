//! Resolve explicit destinations and short corrections locally. For automatic
//! routing, validate the model's choice against the request and live tasks.
use super::{MAX_ACTIVE, RunId, Workers, cli};
use ace_protocol::ChatTarget;
use std::collections::HashSet;
use uuid::Uuid;

const MAX_PARTS: usize = 4;

#[derive(Default)]
pub(super) struct Options {
    pub active: Vec<(Uuid, i64, String)>,
    pub capacity: usize,
    pub worker_target: Option<ChatTarget>,
    pub context: String,
}

pub(super) fn capacity(runs: &Workers, chat: Uuid, replacing_main: bool) -> usize {
    let busy = runs.keys().filter(|(id, _)| *id == chat).count();
    (MAX_ACTIVE + usize::from(replacing_main))
        .saturating_sub(busy)
        .clamp(1, MAX_PARTS)
}

pub(super) fn options(runs: &Workers, chat: Uuid, target: &ChatTarget, text: &str) -> Options {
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
    let can_adjust = cli::supports_steering(target) && !main_only(request_start(&words(text)));
    let mut snapshot = Vec::new();
    for (task, run) in workers {
        if can_adjust
            && &run.target == target
            && (!run.updates.is_closed() || run.consulting)
            && run.waiting_approval.is_none()
            && run.in_flight.is_none()
            && run.pending.is_none()
        {
            options
                .active
                .push((task, run.message, super::task_subject(&run.subject, 240)));
        }
        let phase = if run.pending.is_some() || run.in_flight.is_some() {
            "adjustment pending"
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
#[serde(deny_unknown_fields, rename_all = "snake_case")]
enum Plan {
    Adjust(usize),
    SplitBefore(Vec<String>),
}

pub(super) enum Destination<'a> {
    Adjust(Uuid, i64),
    Tasks(Vec<&'a str>),
}

impl Options {
    pub fn resolve<'a>(&self, reply: &str, text: &'a str) -> anyhow::Result<Destination<'a>> {
        if reply.is_empty() {
            return Ok(Destination::Tasks(vec![text]));
        }
        let plan: Plan = serde_json::from_str(reply)
            .map_err(|_| anyhow::anyhow!("Invalid routing response. No tasks started."))?;
        match plan {
            Plan::Adjust(index) => {
                let (task, message, _) = index
                    .checked_sub(1)
                    .and_then(|i| self.active.get(i))
                    .ok_or_else(|| {
                        anyhow::anyhow!("No matching live task. Choose Adjust to target a task.")
                    })?;
                Ok(Destination::Adjust(*task, *message))
            }
            Plan::SplitBefore(starts) => {
                // Only allow cuts in the actual request. No generated commands,
                // missing clauses or duplicate work if the model misquotes it.
                let mut parts = Vec::new();
                let mut remaining = text;
                if starts.len() >= self.capacity {
                    return Ok(Destination::Tasks(vec![text]));
                }
                for start in starts {
                    let Some((part, _)) = remaining.split_once(&start) else {
                        return Ok(Destination::Tasks(vec![text]));
                    };
                    if start.trim().is_empty()
                        || !part.chars().any(char::is_alphanumeric)
                        || text.matches(&start).count() != 1
                        || !start.chars().any(char::is_alphanumeric)
                        || part.ends_with(char::is_alphanumeric)
                            && start.starts_with(char::is_alphanumeric)
                    {
                        return Ok(Destination::Tasks(vec![text]));
                    }
                    parts.push(part.trim());
                    remaining = &remaining[part.len()..];
                }
                parts.push(remaining.trim());
                Ok(Destination::Tasks(parts))
            }
        }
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
        assert!(
            matches!(resolve(r#"{"adjust":1}"#).unwrap(), Destination::Adjust(task,7) if task==id)
        );
        for invalid in [
            r#"{"adjust":2}"#,
            r#"{"adjust":0}"#,
            r#"{"adjust":1,"split_before":["Audit"]}"#,
        ] {
            assert!(resolve(invalid).is_err());
        }
        let parts = |s: &str| match resolve(s).unwrap() {
            Destination::Tasks(parts) => parts,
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
            #[cfg(unix)]
            browser: None,
            target: target.clone(),
            orchestrator_target: target.clone(),
            orchestrator_launcher: None,
            dir: Default::default(),
            orchestrator_queries: 0,
            subject: subject.into(),
            cancel: Some(oneshot::channel().0),
            stop_signal: watch::channel(false).0,
            idle_paused: watch::channel(false).0,
            updates: updates.clone(),
            pending: None,
            in_flight: None,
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
        assert_eq!(routes.worker_target, Some(target));
        assert_eq!(routes.active.len(), 1);
        assert_eq!(routes.active[0].0, live);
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
}
