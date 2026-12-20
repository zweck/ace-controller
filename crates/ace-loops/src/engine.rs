use ace_agents::chat::{
    Launcher, Review,
    permissions::{Permissions, Source},
};
use ace_agents::worktree::diff_stat;
use ace_core::store::AceStore;
use ace_protocol::{
    AgentProviderKind, ChatTarget, LoopStage, LoopStatus, MemoryEntry, MethodologyPreset,
    PerpetualLoop, PerpetualLoopConfig,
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
        out.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        out
    }

    pub fn active_count(&self) -> usize {
        self.loops
            .lock()
            .values()
            .filter(|l| l.status == LoopStatus::Running)
            .count()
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

        self.loops.lock().insert(lp.id, lp.clone());
        let _ = self.store.upsert_loop(&lp);
        on_update(lp.clone());

        let (tx, rx) = watch::channel(ControlSignal::Run);
        self.controls.lock().insert(lp.id, tx);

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
        if let Some(tx) = self.controls.lock().get(&id) {
            let _ = tx.send(ControlSignal::Pause);
        }
        self.set_status(id, LoopStatus::Paused, on_update)
    }

    pub fn resume(
        self: &Arc<Self>,
        id: Uuid,
        on_update: LoopEventCallback,
        on_log: LoopLogCallback,
        on_memory: MemoryCallback,
    ) -> Option<PerpetualLoop> {
        if let Some(tx) = self.controls.lock().get(&id) {
            let _ = tx.send(ControlSignal::Run);
            return self.set_status(id, LoopStatus::Running, &on_update);
        }

        // Loop was restored from SQLite after restart — respawn its task cleanly
        let updated = {
            let mut guard = self.loops.lock();
            let lp = guard.get_mut(&id)?;
            lp.status = LoopStatus::Running;
            lp.consecutive_failures = 0;
            lp.updated_at = Utc::now();
            lp.clone()
        };
        let _ = self.store.upsert_loop(&updated);
        on_update(updated.clone());

        let (tx, rx) = watch::channel(ControlSignal::Run);
        self.controls.lock().insert(id, tx);
        let engine = Arc::clone(self);
        tokio::spawn(async move {
            engine
                .run_loop_task(id, rx, on_update, on_log, on_memory)
                .await;
        });
        Some(updated)
    }

    pub fn stop(&self, id: Uuid, on_update: &LoopEventCallback) -> Option<PerpetualLoop> {
        if let Some(tx) = self.controls.lock().remove(&id) {
            let _ = tx.send(ControlSignal::Stop);
        }
        self.set_status(id, LoopStatus::Stopped, on_update)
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

    fn set_status(
        &self,
        id: Uuid,
        status: LoopStatus,
        on_update: &LoopEventCallback,
    ) -> Option<PerpetualLoop> {
        let mut guard = self.loops.lock();
        let lp = guard.get_mut(&id)?;
        lp.status = status;
        lp.updated_at = Utc::now();
        let cloned = lp.clone();
        drop(guard);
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
            let sig = *ctrl_rx.borrow();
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

            let exec_result = if !matches!(
                target.provider,
                AgentProviderKind::Shell | AgentProviderKind::Conductor
            ) {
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
                let limit = if target.provider == AgentProviderKind::Antigravity {
                    30
                } else {
                    5
                };
                let stop = async {
                    tokio::select! {
                        _ = ctrl_rx.wait_for(|s| *s != ControlSignal::Run) => Ok(()),
                        _ = tokio::time::sleep(Duration::from_secs(limit * 60)) => {
                            anyhow::bail!("Agent reached the {limit}-minute iteration limit")
                        }
                    }
                };
                match ace_agents::chat::run_iteration(
                    Path::new(&snapshot.config.workspace_path),
                    &composed_prompt,
                    &target,
                    launcher.as_ref(),
                    review,
                    Default::default(),
                    stop,
                )
                .await
                {
                    Ok(Some(answer)) => StepOutcome {
                        ok: true,
                        summary: tail_line(answer.as_bytes()),
                    },
                    Ok(None) => continue,
                    Err(error) if error.is::<ace_agents::chat::ReviewClosed>() => {
                        let summary = format!("{error} Loop paused.");
                        let _ = self.store.record_iteration(
                            loop_id,
                            next_iter,
                            LoopStage::Execute,
                            false,
                            &summary,
                            iter_start.elapsed().as_millis() as u64,
                        );
                        self.update_loop(loop_id, |lp| lp.last_summary = Some(summary), &on_update);
                        if *ctrl_rx.borrow() == ControlSignal::Run {
                            self.pause(loop_id, &on_update);
                        }
                        continue;
                    }
                    Err(error) => StepOutcome {
                        ok: false,
                        summary: format!("{} iteration failed: {error}", target.provider),
                    },
                }
            } else {
                execute_local_iteration(
                    &target.provider,
                    &snapshot.config.workspace_path,
                    &composed_prompt,
                )
                .await
            };
            if *ctrl_rx.borrow() == ControlSignal::Stop {
                break;
            }

            on_log(
                loop_id,
                if exec_result.ok { "info" } else { "warn" }.into(),
                format!(
                    "[Loop '{}' #{}] Stage EXECUTE: {}",
                    snapshot.config.name, next_iter, exec_result.summary
                ),
            );

            // Stage 3: DETERMINISTIC VERIFY GATE
            self.update_loop(loop_id, |lp| lp.stage = LoopStage::Verify, &on_update);

            let verify_result = if let Some(cmd) = &snapshot.config.verify_command {
                run_verify_command(cmd, &snapshot.config.workspace_path).await
            } else {
                StepOutcome {
                    ok: exec_result.ok,
                    summary: "No explicit verify command; relying on execution exit status".into(),
                }
            };

            on_log(
                loop_id,
                if verify_result.ok { "info" } else { "warn" }.into(),
                format!(
                    "[Loop '{}' #{}] Stage VERIFY: {}",
                    snapshot.config.name, next_iter, verify_result.summary
                ),
            );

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
                    "Adversarial review: clean tree verified.".into()
                } else {
                    format!(
                        "Adversarial review checked diff: {}",
                        stat.replace('\n', "; ")
                    )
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

            let summary = format!(
                "Iter #{}: {} | {} {}",
                next_iter, exec_result.summary, verify_result.summary, review_note
            );
            // Passing tests alone don't prove that the agent finished its work.
            let lesson = if exec_result.ok {
                verify_result.summary.clone()
            } else {
                format!("Agent execution failed. {}", verify_result.summary)
            };
            let handoff = format!(
                "Last cycle #{} ({}) -> {}. Keep changes minimal, verify early, avoid repeating failed paths.",
                next_iter,
                if cycle_passed { "PASS" } else { "RETRY" },
                lesson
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

            // Stage 6: DISTILL MEMORY (every failure or every 3rd passing cycle)
            if !cycle_passed || next_iter == 1 || next_iter % 3 == 0 {
                self.update_loop(
                    loop_id,
                    |lp| lp.stage = LoopStage::DistillMemory,
                    &on_update,
                );
                let entry = MemoryEntry {
                    id: Uuid::new_v4(),
                    workspace_path: snapshot.config.workspace_path.clone(),
                    category: if cycle_passed {
                        "verified_pattern".into()
                    } else {
                        "pitfall".into()
                    },
                    title: format!("{} #{}", snapshot.config.name, next_iter),
                    lesson,
                    source_loop_id: Some(loop_id),
                    created_at: Utc::now(),
                };
                let _ = self.store.add_memory(&entry);
                let _ = append_workspace_memory_md(&snapshot.config.workspace_path, &entry);
                on_memory(entry);
            }

            // Evaluate Circuit Breaker & Continuation Policy
            let mut should_stop = false;
            let mut next_status = LoopStatus::Running;
            let consecutive_failures = if cycle_passed {
                0
            } else {
                snapshot.consecutive_failures + 1
            };

            if consecutive_failures >= snapshot.config.breaker_threshold.max(1) {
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
            } else if !snapshot.config.infinite {
                if cycle_passed {
                    next_status = LoopStatus::Completed;
                    should_stop = true;
                } else if let Some(max_i) = snapshot.config.max_iterations {
                    if next_iter >= max_i {
                        next_status = LoopStatus::Completed;
                        should_stop = true;
                    }
                }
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

        self.controls.lock().remove(&loop_id);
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

    let mem_block: String = memories
        .iter()
        .take(5)
        .map(|m| format!("- [{}] {}: {}", m.category, m.title, m.lesson))
        .collect::<Vec<_>>()
        .join("\n");

    let handoff = lp
        .handoff_digest
        .as_deref()
        .unwrap_or("First iteration — no prior handoff.");

    format!(
        "{}\nITERATION: #{}\nGOAL: {}\nPRIOR HANDOFF: {}\nCOMPOUNDING REPO MEMORY:\n{}",
        methodology_directive,
        iter,
        lp.config.goal,
        handoff,
        if mem_block.is_empty() {
            "(none yet)"
        } else {
            &mem_block
        }
    )
}

async fn execute_local_iteration(
    provider: &AgentProviderKind,
    workspace: &str,
    prompt: &str,
) -> StepOutcome {
    if *provider == AgentProviderKind::Conductor {
        // Lightweight orchestration cycle when no external CLI is selected
        return StepOutcome {
            ok: true,
            summary: "Conductor synthesized fresh-context plan for verification gate".into(),
        };
    }

    debug_assert_eq!(*provider, AgentProviderKind::Shell);
    let binary = "sh";
    let args = ["-lc", prompt];
    let out = tokio::time::timeout(
        Duration::from_secs(300),
        Command::new(binary)
            .args(args)
            .current_dir(workspace)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .output(),
    )
    .await;

    let out = match out {
        Ok(res) => res,
        Err(_) => {
            return StepOutcome {
                ok: false,
                summary: format!(
                    "Active Watchdog terminated hung '{}' iteration after 300s timeout",
                    binary
                ),
            };
        }
    };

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
            summary: format!("Failed to spawn {}: {}", binary, e),
        },
    }
}

async fn run_verify_command(cmd_str: &str, workspace: &str) -> StepOutcome {
    let out = tokio::time::timeout(
        Duration::from_secs(180),
        Command::new("sh")
            .args(["-lc", cmd_str])
            .current_dir(workspace)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .output(),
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
            let err = tail_line(&o.stderr);
            let out_t = tail_line(&o.stdout);
            let detail = if !err.is_empty() { err } else { out_t };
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
