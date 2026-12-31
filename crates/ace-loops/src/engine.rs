use ace_agents::chat::{
    Launcher, Review,
    permissions::{Permissions, Source},
};
use ace_agents::memory::{self, Permit};
use ace_agents::worktree::diff_stat;
use ace_core::store::AceStore;
use ace_protocol::{
    AgentProviderKind, ChatTarget, LoopStage, LoopStatus, MemoryEntry, MethodologyPreset,
    PerpetualLoop, PerpetualLoopConfig, Workload,
};
use chrono::Utc;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::process::Command;
use tokio::sync::watch;
use uuid::Uuid;

pub type LoopEventCallback = Arc<dyn Fn(PerpetualLoop) + Send + Sync>;
pub type LoopLogCallback = Arc<dyn Fn(Uuid, String, String) + Send + Sync>;
type Resolve = Box<dyn Fn(&ChatTarget) -> anyhow::Result<Option<Launcher>> + Send + Sync>;
pub type MemoryCallback = Arc<dyn Fn(MemoryEntry) + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ControlSignal {
    Run,
    Pause,
    Stop,
}

fn execution_minutes(provider: &AgentProviderKind, configured: Option<u16>) -> u16 {
    configured.unwrap_or(match provider {
        AgentProviderKind::Antigravity => 30,
        _ => 5,
    })
}

// Keep the wall-clock deadline separate from the provider's inactivity watchdog.
// The provider owns cleanup of its child process and any outstanding approvals.
async fn iteration_stop(
    control: &mut watch::Receiver<ControlSignal>,
    minutes: u16,
) -> anyhow::Result<()> {
    tokio::select! {
        biased;
        _ = control.wait_for(|s| *s != ControlSignal::Run) => Ok(()),
        _ = tokio::time::sleep(Duration::from_secs(u64::from(minutes) * 60)) => {
            anyhow::bail!("Agent reached the {minutes}-minute iteration limit")
        }
    }
}

/// Opinionated Perpetual Loop & Methodology Engine.
/// Implements Ralph fresh-context loops, deterministic verify gates, adversarial reviews,
/// context hygiene handoffs, circuit breakers, and compounding repository memory.
pub struct LoopEngine {
    loops: Mutex<HashMap<Uuid, PerpetualLoop>>,
    controls: Mutex<HashMap<Uuid, watch::Sender<ControlSignal>>>,
    store: Arc<AceStore>,
    permissions: Arc<Permissions>,
    intent: fn(&AceStore, Uuid) -> String,
    resolve: Resolve,
}

impl LoopEngine {
    pub fn new(
        store: Arc<AceStore>,
        initial: Vec<PerpetualLoop>,
        intent: fn(&AceStore, Uuid) -> String,
        permissions: Arc<Permissions>,
        resolve: Resolve,
    ) -> Self {
        let mut map = HashMap::new();
        for mut lp in initial {
            if lp.status == LoopStatus::Running {
                lp.status = LoopStatus::Paused;
            }
            map.insert(lp.id, lp);
        }
        Self {
            loops: Mutex::new(map),
            controls: Mutex::new(HashMap::new()),
            store,
            permissions,
            intent,
            resolve,
        }
    }

    pub fn list(&self) -> Vec<PerpetualLoop> {
        let mut out: Vec<_> = self.loops.lock().values().cloned().collect();
        out.sort_by_key(|item| std::cmp::Reverse(item.updated_at));
        out
    }

    pub fn active_count(&self) -> usize {
        self.loops
            .lock()
            .values()
            .filter(|l| l.status == LoopStatus::Running)
            .count()
    }

    /// Edit only a suspended run. Resume remains a separate, explicit action.
    pub fn set_iteration_timeout(
        &self,
        id: Uuid,
        minutes: Option<u16>,
        on_update: &LoopEventCallback,
    ) -> anyhow::Result<Option<PerpetualLoop>> {
        let mut loops = self.loops.lock();
        let Some(lp) = loops
            .get_mut(&id)
            .filter(|lp| matches!(lp.status, LoopStatus::Paused | LoopStatus::TrippedBreaker))
        else {
            return Ok(None);
        };
        let mut updated = lp.clone();
        updated.config.iteration_timeout_minutes = minutes;
        updated.updated_at = Utc::now();
        self.store.upsert_loop(&updated)?;
        *lp = updated.clone();
        drop(loops);
        on_update(updated.clone());
        Ok(Some(updated))
    }

    pub fn start_loop(
        self: &Arc<Self>,
        id: Uuid,
        config: PerpetualLoopConfig,
        on_update: LoopEventCallback,
        on_log: LoopLogCallback,
        on_memory: MemoryCallback,
    ) -> PerpetualLoop {
        let now = Utc::now();
        let lp = PerpetualLoop {
            id,
            config,
            status: LoopStatus::Running,
            stage: LoopStage::Plan,
            iteration: 0,
            consecutive_failures: 0,
            last_summary: Some("Initialized perpetual loop with fresh-context hygiene".into()),
            handoff_digest: None,
            active_agent_id: None,
            created_at: now,
            updated_at: now,
        };

        let (tx, rx) = watch::channel(ControlSignal::Run);
        self.controls.lock().insert(lp.id, tx);
        self.loops.lock().insert(lp.id, lp.clone());
        let _ = self.store.upsert_loop(&lp);
        on_update(lp.clone());

        let engine = Arc::clone(self);
        let loop_id = lp.id;
        tokio::spawn(async move {
            engine
                .run_loop_task(loop_id, rx, on_update, on_log, on_memory)
                .await;
        });

        lp
    }

    pub fn pause(&self, id: Uuid, on_update: &LoopEventCallback) -> Option<PerpetualLoop> {
        self.interrupt(id, LoopStatus::Paused, on_update)
    }

    pub fn resume(
        self: &Arc<Self>,
        id: Uuid,
        on_update: LoopEventCallback,
        on_log: LoopLogCallback,
        on_memory: MemoryCallback,
    ) -> Option<PerpetualLoop> {
        // Reserve the task before publishing Running. Replayed Resume requests
        // must not bypass cooldown, duplicate a task or undo a Stop.
        let (updated, rx) = {
            let mut controls = self.controls.lock();
            let mut guard = self.loops.lock();
            let lp = guard.get_mut(&id)?;
            if matches!(lp.status, LoopStatus::Running | LoopStatus::Stopped) {
                return Some(lp.clone());
            }
            let rx = if matches!(lp.status, LoopStatus::Paused | LoopStatus::WaitingApproval)
                && let Some(tx) = controls.get(&id)
                && tx.send(ControlSignal::Run).is_ok()
            {
                None
            } else {
                let (tx, rx) = watch::channel(ControlSignal::Run);
                controls.insert(id, tx);
                lp.consecutive_failures = 0;
                Some(rx)
            };
            lp.status = LoopStatus::Running;
            lp.updated_at = Utc::now();
            (lp.clone(), rx)
        };
        let _ = self.store.upsert_loop(&updated);
        on_update(updated.clone());

        if let Some(rx) = rx {
            let engine = Arc::clone(self);
            tokio::spawn(async move {
                engine
                    .run_loop_task(id, rx, on_update, on_log, on_memory)
                    .await;
            });
        }
        Some(updated)
    }

    pub fn stop(&self, id: Uuid, on_update: &LoopEventCallback) -> Option<PerpetualLoop> {
        self.interrupt(id, LoopStatus::Stopped, on_update)
    }

    pub fn pause_all(&self, on_update: &LoopEventCallback) -> usize {
        let ids: Vec<Uuid> = self
            .loops
            .lock()
            .values()
            .filter(|l| l.status == LoopStatus::Running)
            .map(|l| l.id)
            .collect();
        let n = ids.len();
        for id in ids {
            self.pause(id, on_update);
        }
        n
    }

    pub fn stop_all(&self, on_update: &LoopEventCallback) -> usize {
        let ids: Vec<Uuid> = self
            .loops
            .lock()
            .values()
            .filter(|l| l.status == LoopStatus::Running || l.status == LoopStatus::Paused)
            .map(|l| l.id)
            .collect();
        let n = ids.len();
        for id in ids {
            self.stop(id, on_update);
        }
        n
    }

    fn interrupt(
        &self,
        id: Uuid,
        status: LoopStatus,
        on_update: &LoopEventCallback,
    ) -> Option<PerpetualLoop> {
        let controls = self.controls.lock();
        let mut guard = self.loops.lock();
        let lp = guard.get_mut(&id)?;
        if matches!(
            lp.status,
            LoopStatus::Completed | LoopStatus::Stopped | LoopStatus::TrippedBreaker
        ) {
            return Some(lp.clone());
        }
        if let Some(tx) = controls.get(&id) {
            let _ = tx.send(if status == LoopStatus::Paused {
                ControlSignal::Pause
            } else {
                ControlSignal::Stop
            });
        }
        lp.status = status;
        lp.updated_at = Utc::now();
        let cloned = lp.clone();
        drop(guard);
        drop(controls);
        let _ = self.store.upsert_loop(&cloned);
        on_update(cloned.clone());
        Some(cloned)
    }

    fn update_loop(
        &self,
        id: Uuid,
        f: impl FnOnce(&mut PerpetualLoop),
        on_update: &LoopEventCallback,
    ) -> Option<PerpetualLoop> {
        let mut guard = self.loops.lock();
        let lp = guard.get_mut(&id)?;
        f(lp);
        lp.updated_at = Utc::now();
        let cloned = lp.clone();
        drop(guard);
        let _ = self.store.upsert_loop(&cloned);
        on_update(cloned.clone());
        Some(cloned)
    }

    fn selection(
        &self,
        lp: &PerpetualLoop,
    ) -> anyhow::Result<(Option<Uuid>, ChatTarget, Option<Launcher>)> {
        let saved = &lp.config.target;
        let (chat, target) = match self.store.loop_context(lp.id)? {
            Some((id, target)) => {
                // Before unified loop settings only ACP stored the complete
                // selection, with just the provider in the public config.
                anyhow::ensure!(target.provider == saved.provider, "Loop provider changed");
                (Some(id), target)
            }
            None => (None, saved.clone()),
        };
        let launcher = if matches!(
            target.provider,
            AgentProviderKind::Conductor | AgentProviderKind::Shell
        ) {
            anyhow::ensure!(
                target.model.is_none() && target.options == Default::default(),
                "Invalid loop settings"
            );
            None
        } else {
            (self.resolve)(&target)?
        };
        Ok((chat, target, launcher))
    }

    async fn run_loop_task(
        self: Arc<Self>,
        loop_id: Uuid,
        mut ctrl_rx: watch::Receiver<ControlSignal>,
        on_update: LoopEventCallback,
        on_log: LoopLogCallback,
        on_memory: MemoryCallback,
    ) {
        loop {
            if ctrl_rx.has_changed().is_err() {
                break;
            }
            let sig = *ctrl_rx.borrow_and_update();
            match sig {
                ControlSignal::Stop => break,
                ControlSignal::Pause => {
                    if ctrl_rx.changed().await.is_err() {
                        break;
                    }
                    continue;
                }
                ControlSignal::Run => {}
            }

            let Some(snapshot) = self.loops.lock().get(&loop_id).cloned() else {
                break;
            };

            // Admission does not consume an iteration or its execution budget.
            // Recheck provider permissions after the wait.
            let permit = if snapshot.config.target.provider == AgentProviderKind::Conductor {
                None
            } else {
                tokio::select! {
                    biased;
                    _ = ctrl_rx.changed() => continue,
                    permit = Permit::acquire(Workload::Loop { loop_id }) => Some(permit),
                }
            };
            let (chat_id, target, launcher) = match self.selection(&snapshot) {
                Ok(selection) => selection,
                Err(error) => {
                    let reason =
                        format!("Could not restore loop permissions. {error}. Loop paused.");
                    on_log(loop_id, "error".into(), reason.clone());
                    self.update_loop(loop_id, |lp| lp.last_summary = Some(reason), &on_update);
                    self.pause(loop_id, &on_update);
                    continue;
                }
            };
            let next_iter = snapshot.iteration + 1;
            let iter_start = Instant::now();

            // Stage 1: PLAN + Fresh Context Hygiene (load compounding repo memory + previous handoff)
            self.update_loop(
                loop_id,
                |lp| {
                    lp.iteration = next_iter;
                    lp.stage = LoopStage::Plan;
                },
                &on_update,
            );

            let memories = self
                .store
                .list_memory(Some(&snapshot.config.workspace_path))
                .unwrap_or_default();
            let mut composed_prompt = compose_fresh_prompt(&snapshot, next_iter, &memories);
            if let Some(id) = chat_id {
                composed_prompt.push_str(&(self.intent)(&self.store, id));
            }
            on_log(
                loop_id,
                "info".into(),
                format!(
                    "[Loop '{}' #{}] Stage PLAN — injected {} repo memory lessons (fresh context)",
                    snapshot.config.name,
                    next_iter,
                    memories.len()
                ),
            );

            // Stage 2: EXECUTE
            self.update_loop(loop_id, |lp| lp.stage = LoopStage::Execute, &on_update);

            let limit =
                execution_minutes(&target.provider, snapshot.config.iteration_timeout_minutes);
            let pause = |stage, reason: String, control: &watch::Receiver<ControlSignal>| {
                let summary = format!("{reason} Loop paused.");
                let _ = self.store.record_iteration(
                    loop_id,
                    next_iter,
                    stage,
                    false,
                    &summary,
                    iter_start.elapsed().as_millis() as u64,
                );
                self.update_loop(loop_id, |lp| lp.last_summary = Some(summary), &on_update);
                if *control.borrow() == ControlSignal::Run {
                    self.pause(loop_id, &on_update);
                }
            };
            let exec_result = match permit {
                None => StepOutcome {
                    ok: true,
                    summary: "Conductor synthesized fresh-context plan for verification gate"
                        .into(),
                },
                Some(permit) if target.provider != AgentProviderKind::Shell => {
                    let review = Review {
                        permissions: self.permissions.clone(),
                        source: Source::Loop {
                            chat_id,
                            loop_id,
                            title: snapshot.config.name.clone(),
                            iteration: next_iter,
                        },
                    };
                    // Stop or Pause revokes an open review. A human denial or expiry
                    // should not run verification or start a new attempt on its own.
                    match ace_agents::chat::run_iteration(
                        permit,
                        Path::new(&snapshot.config.workspace_path),
                        &composed_prompt,
                        &target,
                        launcher.as_ref(),
                        review,
                        Default::default(),
                        iteration_stop(&mut ctrl_rx, limit),
                    )
                    .await
                    {
                        Ok(Some(answer)) => StepOutcome {
                            ok: true,
                            summary: if answer.trim().is_empty() {
                                format!("{} exited without a response", target.provider)
                            } else {
                                tail_line(answer.as_bytes())
                            },
                        },
                        Ok(None) => continue,
                        Err(error)
                            if error.is::<ace_agents::chat::ReviewClosed>()
                                || error.is::<memory::Exhausted>() =>
                        {
                            pause(LoopStage::Execute, error.to_string(), &ctrl_rx);
                            continue;
                        }
                        Err(error) => StepOutcome {
                            ok: false,
                            summary: format!("{} iteration failed: {error}", target.provider),
                        },
                    }
                }
                Some(permit) => tokio::select! {
                    biased;
                    stop = iteration_stop(&mut ctrl_rx, limit) => match stop {
                        Ok(()) => continue,
                        Err(error) => StepOutcome { ok: false, summary: error.to_string() },
                    },
                    result = execute_local_iteration(
                        permit,
                        &snapshot.config.workspace_path,
                        &composed_prompt,
                    ) => result,
                },
            };
            if *ctrl_rx.borrow() != ControlSignal::Run {
                continue;
            }

            on_log(
                loop_id,
                if exec_result.ok { "info" } else { "warn" }.into(),
                format!(
                    "[Loop '{}' #{}] Stage EXECUTE: {}",
                    snapshot.config.name, next_iter, exec_result.summary
                ),
            );

            if !exec_result.ok && memory::memory_error(&exec_result.summary) {
                pause(LoopStage::Execute, exec_result.summary, &ctrl_rx);
                continue;
            }

            // Stage 3: DETERMINISTIC VERIFY GATE
            self.update_loop(loop_id, |lp| lp.stage = LoopStage::Verify, &on_update);

            let verify_result = if let Some(cmd) = &snapshot.config.verify_command {
                tokio::select! {
                    biased;
                    _ = ctrl_rx.changed() => continue,
                    result = run_verify_command(loop_id, cmd, &snapshot.config.workspace_path) => result,
                }
            } else {
                StepOutcome {
                    ok: exec_result.ok,
                    summary: "No explicit verify command; relying on execution exit status".into(),
                }
            };
            if *ctrl_rx.borrow() != ControlSignal::Run {
                continue;
            }

            on_log(
                loop_id,
                if verify_result.ok { "info" } else { "warn" }.into(),
                format!(
                    "[Loop '{}' #{}] Stage VERIFY: {}",
                    snapshot.config.name, next_iter, verify_result.summary
                ),
            );

            if !verify_result.ok && memory::memory_error(&verify_result.summary) {
                pause(LoopStage::Verify, verify_result.summary, &ctrl_rx);
                continue;
            }

            // Stage 4: ADVERSARIAL REVIEW
            let cycle_passed = exec_result.ok && verify_result.ok;
            let mut review_note = String::new();
            if snapshot.config.adversarial_review && cycle_passed {
                self.update_loop(
                    loop_id,
                    |lp| lp.stage = LoopStage::AdversarialReview,
                    &on_update,
                );
                let stat = diff_stat(&snapshot.config.workspace_path);
                review_note = if stat.is_empty() {
                    "Review found no diff statistics.".into()
                } else {
                    format!("Review of unstaged changes: {}", stat.replace('\n', "; "))
                };
                on_log(
                    loop_id,
                    "info".into(),
                    format!(
                        "[Loop '{}' #{}] {}",
                        snapshot.config.name, next_iter, review_note
                    ),
                );
            }

            // Stage 5: CONTEXT HANDOFF + COMPOUNDING MEMORY DISTILLATION
            self.update_loop(
                loop_id,
                |lp| lp.stage = LoopStage::ContextHandoff,
                &on_update,
            );

            let limit_reached = !cycle_passed
                && !snapshot.config.infinite
                && snapshot
                    .config
                    .max_iterations
                    .is_some_and(|max| next_iter >= max);
            let mut summary = format!(
                "Iter #{}: {} | {} {}",
                next_iter, exec_result.summary, verify_result.summary, review_note
            );
            if limit_reached {
                summary.push_str("Iteration limit reached without a passing cycle.");
            }
            // Passing tests alone don't prove that the agent finished its work.
            let lesson = if exec_result.ok {
                verify_result.summary.clone()
            } else {
                format!("Agent execution failed. {}", verify_result.summary)
            };
            // Keep provider diagnostics in this loop's handoff, not in the
            // repository-wide Markdown memory available to unrelated tasks.
            let diagnostic = if exec_result.ok {
                String::new()
            } else {
                format!(" {}", exec_result.summary)
            };
            let outcome = if cycle_passed {
                "PASS"
            } else if limit_reached {
                "FAILED"
            } else {
                "RETRY"
            };
            let handoff = format!(
                "Last cycle #{next_iter} ({outcome}) -> {lesson}.{diagnostic} Keep changes minimal, verify early, avoid repeating failed paths."
            );

            let duration_ms = iter_start.elapsed().as_millis() as u64;
            let _ = self.store.record_iteration(
                loop_id,
                next_iter,
                LoopStage::Verify,
                cycle_passed,
                &summary,
                duration_ms,
            );

            // Stage 6: DISTILL MEMORY (every failure or every 3rd passing cycle,
            // skipping identical recent lessons to avoid duplicate memory churn).
            if !cycle_passed || next_iter == 1 || next_iter % 3 == 0 {
                let category = if cycle_passed {
                    "verified_pattern"
                } else {
                    "pitfall"
                };
                let normalized = lesson.trim();
                let duplicate = memories
                    .iter()
                    .take(5)
                    .any(|m| m.category == category && m.lesson.trim() == normalized);
                if !duplicate {
                    self.update_loop(
                        loop_id,
                        |lp| lp.stage = LoopStage::DistillMemory,
                        &on_update,
                    );
                    let entry = MemoryEntry {
                        id: Uuid::new_v4(),
                        workspace_path: snapshot.config.workspace_path.clone(),
                        category: category.into(),
                        title: format!("{} #{}", snapshot.config.name, next_iter),
                        lesson,
                        source_loop_id: Some(loop_id),
                        created_at: Utc::now(),
                    };
                    let _ = self.store.add_memory(&entry);
                    let _ = append_workspace_memory_md(&snapshot.config.workspace_path, &entry);
                    on_memory(entry);
                }
            }

            // Evaluate Circuit Breaker & Continuation Policy
            let mut should_stop = false;
            let mut next_status = LoopStatus::Running;
            let consecutive_failures = if cycle_passed {
                0
            } else {
                snapshot.consecutive_failures + 1
            };

            if limit_reached {
                next_status = LoopStatus::Stopped;
                should_stop = true;
            } else if consecutive_failures >= snapshot.config.breaker_threshold.max(1) {
                next_status = LoopStatus::TrippedBreaker;
                should_stop = true;
                on_log(
                    loop_id,
                    "error".into(),
                    format!(
                        "[Loop '{}'] Circuit breaker tripped after {} consecutive failures.",
                        snapshot.config.name, consecutive_failures
                    ),
                );
            } else if !snapshot.config.infinite && cycle_passed {
                next_status = LoopStatus::Completed;
                should_stop = true;
            }

            self.update_loop(
                loop_id,
                |lp| {
                    // A user may pause or stop while a step is in flight.
                    // Only a terminal result should change the current status.
                    if should_stop && lp.status != LoopStatus::Stopped {
                        lp.status = next_status;
                    }
                    lp.consecutive_failures = consecutive_failures;
                    lp.last_summary = Some(summary);
                    lp.handoff_digest = Some(handoff);
                },
                &on_update,
            );

            if should_stop {
                break;
            }

            // Cooldown before starting the next fresh-context iteration
            let cooldown = Duration::from_secs(snapshot.config.cooldown_secs.max(2));
            tokio::select! {
                _ = tokio::time::sleep(cooldown) => {}
                _ = ctrl_rx.changed() => {}
            }
        }

        // A breaker can be resumed from the terminal event before we unwind.
        let mut controls = self.controls.lock();
        if controls
            .get(&loop_id)
            .is_some_and(|tx| tx.subscribe().same_channel(&ctrl_rx))
        {
            controls.remove(&loop_id);
        }
    }
}

struct StepOutcome {
    ok: bool,
    summary: String,
}

fn compose_fresh_prompt(lp: &PerpetualLoop, iter: u32, memories: &[MemoryEntry]) -> String {
    let methodology_directive = match lp.config.methodology {
        MethodologyPreset::RalphPerpetual => {
            "METHODOLOGY: Ralph Perpetual Loop. Work from a clean slate, make one verifiable step toward the goal, run tests, leave the repo greener than you found it."
        }
        MethodologyPreset::PlanExecuteReview => {
            "METHODOLOGY: Plan -> Execute -> Verify -> Adversarial Review. State a tight plan, implement minimally, and scrutinize edge cases before finishing."
        }
        MethodologyPreset::CouncilSwarm => {
            "METHODOLOGY: Council Swarm. Compare competing designs critically before committing to the strongest architecture."
        }
        MethodologyPreset::OvernightCaretaker => {
            "METHODOLOGY: Overnight Caretaker. Find the highest-leverage defect, flaky test, or memory inefficiency, fix it safely, and verify."
        }
    };

    let handoff = lp
        .handoff_digest
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    // Skip lessons already shown in PRIOR HANDOFF and deduplicate repeated entries.
    let mut seen = std::collections::HashSet::new();
    let mem_lines: Vec<String> = memories
        .iter()
        .filter_map(|m| {
            let lesson = m.lesson.trim();
            if lesson.is_empty() {
                return None;
            }
            if handoff.is_some_and(|h| h.contains(lesson)) {
                return None;
            }
            if !seen.insert((m.category.as_str(), lesson)) {
                return None;
            }
            Some(format!("- [{}] {}: {}", m.category, m.title, lesson))
        })
        .take(5)
        .collect();

    // Keep the static methodology + goal first for provider prefix caching across iterations.
    let mut out = format!(
        "{methodology_directive}\nGOAL: {}\nITERATION: #{iter}",
        lp.config.goal
    );
    if let Some(h) = handoff {
        out.push_str("\nPRIOR HANDOFF: ");
        out.push_str(h);
    }
    if !mem_lines.is_empty() {
        out.push_str("\nCOMPOUNDING REPO MEMORY:\n");
        out.push_str(&mem_lines.join("\n"));
    }
    out
}

// Drain both pipes concurrently. A large build log must not exhaust the
// daemon's memory outside the worker's cgroup.
async fn output_tail(mut reader: impl tokio::io::AsyncRead + Unpin) -> std::io::Result<Vec<u8>> {
    use tokio::io::AsyncReadExt;
    const LIMIT: usize = 64 * 1024;
    let mut tail = Vec::new();
    let mut chunk = [0; 8192];
    loop {
        let n = reader.read(&mut chunk).await?;
        if n == 0 {
            return Ok(tail);
        }
        tail.extend_from_slice(&chunk[..n]);
        if tail.len() > LIMIT {
            tail.drain(..tail.len() - LIMIT);
        }
    }
}

async fn shell_output(
    permit: Permit,
    script: &str,
    workspace: &str,
) -> anyhow::Result<std::process::Output> {
    let mut command = Command::new("sh");
    command
        .args(["-lc", script])
        .current_dir(workspace)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    permit.configure(&mut command)?;
    let mut child = command.spawn()?;
    let out = output_tail(child.stdout.take().unwrap());
    let err = output_tail(child.stderr.take().unwrap());
    let (status, stdout, stderr) = tokio::try_join!(child.wait(), out, err)?;
    permit.finish(status.success()).await?;
    Ok(std::process::Output {
        status,
        stdout,
        stderr,
    })
}

async fn execute_local_iteration(permit: Permit, workspace: &str, prompt: &str) -> StepOutcome {
    let binary = "sh";
    let out = shell_output(permit, prompt, workspace).await;
    match out {
        Ok(o) if o.status.success() => {
            let tail = tail_line(&o.stdout);
            StepOutcome {
                ok: true,
                summary: if tail.is_empty() {
                    format!("{} exited 0", binary)
                } else {
                    tail
                },
            }
        }
        Ok(o) => {
            let err_tail = tail_line(&o.stderr);
            StepOutcome {
                ok: false,
                summary: format!(
                    "{} failed ({}): {}",
                    binary,
                    o.status,
                    if err_tail.is_empty() {
                        "non-zero exit".into()
                    } else {
                        err_tail
                    }
                ),
            }
        }
        Err(e) => StepOutcome {
            ok: false,
            summary: format!("Shell execution failed: {e}"),
        },
    }
}

async fn run_verify_command(loop_id: Uuid, cmd_str: &str, workspace: &str) -> StepOutcome {
    let permit = Permit::acquire(Workload::Loop { loop_id }).await;
    let out = tokio::time::timeout(
        Duration::from_secs(180),
        shell_output(permit, cmd_str, workspace),
    )
    .await;

    let out = match out {
        Ok(res) => res,
        Err(_) => {
            return StepOutcome {
                ok: false,
                summary: format!(
                    "Active Watchdog terminated hung verify `{}` after 180s",
                    cmd_str
                ),
            };
        }
    };

    match out {
        Ok(o) if o.status.success() => StepOutcome {
            ok: true,
            summary: format!("Verify `{}` passed", cmd_str),
        },
        Ok(o) => {
            let mut detail = verify_failure(&o.stderr, &o.stdout);
            if detail.is_empty() {
                detail = o.status.to_string();
            }
            StepOutcome {
                ok: false,
                summary: format!("Verify `{}` failed: {}", cmd_str, detail),
            }
        }
        Err(e) => StepOutcome {
            ok: false,
            summary: format!("Verify command error: {}", e),
        },
    }
}

fn verify_failure(stderr: &[u8], stdout: &[u8]) -> String {
    // Cargo's last line can be just an OS error or a rerun hint. Keep
    // the cause and failing test name without copying the entire build log.
    let mut detail = tail_line(stderr);
    if detail.is_empty() {
        return tail_line(stdout);
    }
    if let Some(process) = String::from_utf8_lossy(stderr)
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| line.starts_with("could not execute process "))
        && !detail.starts_with("could not execute process ")
    {
        detail = format!(
            "{} | {detail}",
            process.chars().take(240).collect::<String>()
        );
    }
    if detail.contains("test failed")
        && let Some(test) = String::from_utf8_lossy(stdout)
            .lines()
            .find(|line| line.starts_with("test ") && line.ends_with(" ... FAILED"))
    {
        detail.push_str(" | ");
        detail.extend(test.chars().take(240));
    }
    detail
}

fn tail_line(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .map(|l| l.trim().chars().take(180).collect())
        .unwrap_or_default()
}

fn append_workspace_memory_md(workspace: &str, entry: &MemoryEntry) -> std::io::Result<()> {
    let dir = Path::new(workspace).join(".ace");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("MEMORY.md");
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    writeln!(
        file,
        "- **{}** [{}] ({}): {}",
        entry.title,
        entry.category,
        entry.created_at.format("%Y-%m-%d %H:%M UTC"),
        entry.lesson
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn large_output_retains_only_the_tail() {
        let mut bytes = vec![b'x'; 1024 * 1024];
        bytes.extend_from_slice(b"\nfailure details\n");
        let tail = output_tail(&bytes[..]).await.unwrap();
        assert_eq!(tail.len(), 65536);
        assert_eq!(tail_line(&tail), "failure details");
    }

    #[cfg(unix)]
    async fn run_once(check: &str, stop_at_verify: bool) -> Arc<LoopEngine> {
        let engine = Arc::new(LoopEngine::new(
            Arc::new(AceStore::open_in_memory().unwrap()),
            Vec::new(),
            |_, _| String::new(),
            Permissions::deny_all(),
            Box::new(|_| unreachable!()),
        ));
        let id = Uuid::new_v4();
        let dir = std::env::temp_dir().join(format!("ace-verify-{id}"));
        std::fs::create_dir(&dir).unwrap();
        let state = engine.clone();
        let (events, mut updates) = tokio::sync::mpsc::unbounded_channel();
        engine.start_loop(
            id,
            PerpetualLoopConfig {
                name: "Verification".into(),
                goal: "Check the workspace".into(),
                workspace_path: dir.display().to_string(),
                target: ChatTarget::from_mode(AgentProviderKind::Conductor, None),
                methodology: MethodologyPreset::PlanExecuteReview,
                verify_command: Some(check.into()),
                infinite: false,
                max_iterations: Some(1),
                iteration_timeout_minutes: None,
                breaker_threshold: 3,
                cooldown_secs: 2,
                context_hygiene_pct: 65,
                adversarial_review: false,
                isolate_worktree: false,
            },
            Arc::new(move |lp| {
                if stop_at_verify && lp.stage == LoopStage::Verify {
                    let noop: LoopEventCallback = Arc::new(|_| {});
                    state.stop(id, &noop).unwrap();
                }
                events.send(lp).unwrap();
            }),
            Arc::new(|_, _, _| {}),
            Arc::new(|_| {}),
        );
        tokio::time::timeout(Duration::from_secs(10), async {
            while updates.recv().await.is_some() {}
        })
        .await
        .unwrap();
        let ran = dir.join("ran").exists();
        std::fs::remove_dir_all(dir).unwrap();
        assert!(!ran, "Stop must prevent starting verification");
        engine
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn failed_final_verification_keeps_the_cause_and_cannot_be_replayed() {
        let engine = run_once(
            r#"echo "error: test failed" >&2
               echo "Caused by:" >&2
               echo "  could not execute process $PWD/missing-runner" >&2
               echo "Caused by:" >&2
               echo "  No such file or directory (os error 2)" >&2
               exit 101"#,
            false,
        )
        .await;
        let lp = engine.store.list_loops().unwrap().pop().unwrap();
        assert_eq!(lp.status, LoopStatus::Stopped);
        let digest = lp.handoff_digest.unwrap();
        assert!(digest.contains("could not execute process /"));
        assert!(digest.contains("No such file or directory"));
        assert!(!digest.contains("RETRY"));
        let retried = engine
            .resume(
                lp.id,
                Arc::new(|_| {}),
                Arc::new(|_, _, _| {}),
                Arc::new(|_| {}),
            )
            .unwrap();
        assert_eq!(retried.status, LoopStatus::Stopped);
        assert!(engine.controls.lock().is_empty());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stop_before_verify_skips_command_and_success_memory() {
        let engine = run_once("touch ran", true).await;
        let lp = engine.store.list_loops().unwrap().pop().unwrap();
        assert_eq!(lp.status, LoopStatus::Stopped);
        assert!(engine.store.list_iterations(lp.id).unwrap().is_empty());
        assert!(engine.store.list_memory(None).unwrap().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn execution_deadline_preserves_defaults_and_honours_overrides() {
        use AgentProviderKind::{Antigravity, Codex, Shell};
        for (provider, configured, expected) in [
            (Codex, None, 5),
            (Antigravity, None, 30),
            (Shell, None, 5),
            (Codex, Some(30), 30),
            (Antigravity, Some(1), 1),
            (Shell, Some(120), 120),
        ] {
            let (_tx, mut rx) = watch::channel(ControlSignal::Run);
            let start = tokio::time::Instant::now();
            let minutes = execution_minutes(&provider, configured);
            let error = iteration_stop(&mut rx, minutes).await.unwrap_err();
            assert_eq!(start.elapsed(), Duration::from_secs(expected * 60));
            assert!(error.to_string().contains(&format!("{expected}-minute")));
        }
        assert_eq!(
            ace_agents::chat::Watchdog::default().limit,
            Duration::from_secs(300)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn pause_and_stop_interrupt_an_extended_iteration_without_failure() {
        for signal in [ControlSignal::Pause, ControlSignal::Stop] {
            let (tx, mut rx) = watch::channel(ControlSignal::Run);
            let start = tokio::time::Instant::now();
            let elapsed = Duration::from_secs(301);
            let (result, ()) = tokio::join!(iteration_stop(&mut rx, 30), async {
                tokio::time::sleep(elapsed).await;
                tx.send(signal).unwrap();
            });
            result.unwrap();
            assert_eq!(start.elapsed(), elapsed);
        }
    }

    #[test]
    fn compose_fresh_prompt_caches_prefix_omits_empty_sections_and_deduplicates_handoff_memory() {
        let mut lp = PerpetualLoop {
            id: Uuid::new_v4(),
            config: PerpetualLoopConfig {
                name: "Nightly".into(),
                goal: "Keep parser tests green".into(),
                workspace_path: ".".into(),
                target: ChatTarget::from_mode(AgentProviderKind::Codex, None),
                methodology: MethodologyPreset::RalphPerpetual,
                verify_command: Some("cargo test".into()),
                infinite: true,
                max_iterations: None,
                iteration_timeout_minutes: None,
                breaker_threshold: 3,
                context_hygiene_pct: 68,
                adversarial_review: false,
                cooldown_secs: 2,
                isolate_worktree: false,
            },
            status: LoopStatus::Running,
            stage: LoopStage::Plan,
            iteration: 0,
            consecutive_failures: 0,
            last_summary: None,
            handoff_digest: None,
            active_agent_id: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };

        let iter1 = compose_fresh_prompt(&lp, 1, &[]);
        assert!(!iter1.contains("First iteration"));
        assert!(!iter1.contains("(none yet)"));
        assert!(
            iter1.find("GOAL: Keep parser tests green").unwrap()
                < iter1.find("ITERATION: #1").unwrap()
        );

        lp.handoff_digest = Some(
            "Last cycle #1 (RETRY) -> Verify `cargo test` failed: timeout. Keep changes minimal."
                .into(),
        );
        let mk = |title: &str, category: &str, lesson: &str| MemoryEntry {
            id: Uuid::new_v4(),
            workspace_path: ".".into(),
            category: category.into(),
            title: title.into(),
            lesson: lesson.into(),
            source_loop_id: Some(lp.id),
            created_at: Utc::now(),
        };
        let memories = vec![
            mk(
                "Nightly #1",
                "pitfall",
                "Verify `cargo test` failed: timeout",
            ),
            mk("Old #2", "pitfall", "Avoid blocking stdout"),
            mk("Old #1", "pitfall", "Avoid blocking stdout"),
        ];
        let iter2 = compose_fresh_prompt(&lp, 2, &memories);
        // Methodology + GOAL remain identical prefix across iterations for provider caching.
        let prefix_end = iter1.find("\nITERATION:").unwrap();
        assert_eq!(&iter1[..prefix_end], &iter2[..prefix_end]);
        // Handoff lesson is NOT duplicated in COMPOUNDING REPO MEMORY.
        assert_eq!(
            iter2.matches("Verify `cargo test` failed: timeout").count(),
            1
        );
        // Duplicate repo memory entries appear only once.
        assert_eq!(iter2.matches("Avoid blocking stdout").count(), 1);
    }
}
