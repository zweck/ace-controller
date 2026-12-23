use crate::{
    catalog,
    chats::{App, Error, bad, err, installed, internal},
    server,
    state::AppState,
};
use ace_protocol::{
    AgentProviderKind, ChatTarget, PerpetualLoopConfig, SavedLoopConfig, ServerEvent,
};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post, put},
};
use serde::Deserialize;
use std::sync::Arc;
use uuid::Uuid;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/loop-configs", get(list).post(create))
        .route("/api/loop-configs/{id}", put(edit).delete(remove))
        .route("/api/loop-configs/{id}/run", post(run))
}

async fn list(State(s): App) -> Result<Json<Vec<SavedLoopConfig>>, Error> {
    Ok(Json(s.store.loop_configs().map_err(internal)?))
}

fn validate(mut config: PerpetualLoopConfig) -> Result<PerpetualLoopConfig, Error> {
    config.name = config.name.trim().to_owned();
    catalog::valid_name(&config.name)?;
    config.goal = config.goal.trim().to_owned();
    config.workspace_path = config.workspace_path.trim().to_owned();
    config.verify_command = config
        .verify_command
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty());
    if config.infinite {
        config.max_iterations = None;
    } else if !matches!(config.max_iterations, Some(1..=200)) {
        return Err(bad("Choose between 1 and 200 iterations"));
    }
    if !(1..=20).contains(&config.breaker_threshold) {
        return Err(bad("Choose between 1 and 20 consecutive failures"));
    }
    if !(2..=300).contains(&config.cooldown_secs) {
        return Err(bad("Choose a delay between 2 and 300 seconds"));
    }
    Ok(config)
}

fn stale() -> Error {
    err(
        StatusCode::CONFLICT,
        "This configuration changed or was deleted. Reopen it to use the latest settings.",
    )
}

fn save(
    s: &AppState,
    previous: Option<(Uuid, u32)>,
    cfg: PerpetualLoopConfig,
) -> Result<Json<SavedLoopConfig>, Error> {
    validate_target(s, &cfg.target)?;
    let saved = s
        .store
        .save_loop_config(previous, validate(cfg)?)
        .map_err(internal)?;
    let Some(saved) = saved else {
        if let Some((id, revision)) = previous
            && s.store
                .loop_config(id, revision)
                .map_err(internal)?
                .is_none()
        {
            return Err(stale());
        }
        return Err(err(
            StatusCode::CONFLICT,
            "A configuration already has this name. Choose another name.",
        ));
    };
    let _ = s.events.send(ServerEvent::LoopConfigsChanged);
    Ok(Json(saved))
}

async fn create(
    State(s): App,
    Json(cfg): Json<PerpetualLoopConfig>,
) -> Result<impl IntoResponse, Error> {
    Ok((StatusCode::CREATED, save(&s, None, cfg)?))
}

#[derive(Deserialize)]
struct Version {
    revision: u32,
}

async fn edit(
    State(s): App,
    Path(id): Path<Uuid>,
    Query(v): Query<Version>,
    Json(cfg): Json<PerpetualLoopConfig>,
) -> Result<Json<SavedLoopConfig>, Error> {
    save(&s, Some((id, v.revision)), cfg)
}

async fn remove(
    State(s): App,
    Path(id): Path<Uuid>,
    Query(v): Query<Version>,
) -> Result<StatusCode, Error> {
    if !s
        .store
        .delete_loop_config(id, v.revision)
        .map_err(internal)?
    {
        return Err(stale());
    }
    let _ = s.events.send(ServerEvent::LoopConfigsChanged);
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct Run {
    goal: String,
}

async fn run(
    State(s): App,
    Path(id): Path<Uuid>,
    Query(v): Query<Version>,
    Json(req): Json<Run>,
) -> Result<impl IntoResponse, Error> {
    // Launch exactly the revision the user reviewed, including the shell command.
    let mut cfg = s
        .store
        .loop_config(id, v.revision)
        .map_err(internal)?
        .ok_or_else(stale)?;
    cfg.goal = req.goal.trim().to_owned();
    if cfg.goal.is_empty() {
        return Err(bad("Enter a goal for this run"));
    }
    if !cfg.workspace_path.is_empty() {
        cfg.workspace_path = catalog::directory(&cfg.workspace_path)
            .await?
            .display()
            .to_string();
    }
    server::start_loop(State(s), Json(cfg)).await
}

pub(crate) fn validate_target(s: &AppState, target: &ChatTarget) -> Result<(), Error> {
    if matches!(
        target.provider,
        AgentProviderKind::Conductor | AgentProviderKind::Shell
    ) {
        if target.model.is_some() || target.options != Default::default() {
            return Err(bad("Shell and Conductor do not support agent settings"));
        }
    } else {
        installed(s, target)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ace_core::store::AceStore;
    use ace_protocol::{
        ChatLoopConfig, MAX_ITERATION_TIMEOUT_MINUTES, MethodologyPreset, SetLoopTimeoutRequest,
    };
    use serde_json::{from_value, json};

    fn sample() -> PerpetualLoopConfig {
        PerpetualLoopConfig {
            name: "  Checks  ".into(),
            goal: String::new(),
            target: ChatTarget::from_mode(AgentProviderKind::Conductor, None),
            workspace_path: String::new(),
            methodology: MethodologyPreset::PlanExecuteReview,
            verify_command: Some("  true  ".into()),
            infinite: false,
            max_iterations: Some(6),
            iteration_timeout_minutes: Some(30),
            breaker_threshold: 3,
            cooldown_secs: 2,
            context_hygiene_pct: 65,
            adversarial_review: true,
            isolate_worktree: false,
        }
    }

    #[test]
    fn chat_and_standalone_loop_timeouts_are_optional_and_bounded() {
        let mut chat = json!({"methodology": "plan_execute_review"});
        let mut saved = json!(PerpetualLoopConfig {
            iteration_timeout_minutes: None,
            ..sample()
        });
        let key = "iteration_timeout_minutes";
        assert!(saved.get(key).is_none());
        let check = |chat, saved, expected| {
            let chat = from_value::<ChatLoopConfig>(chat).unwrap();
            let saved = from_value::<PerpetualLoopConfig>(saved).unwrap();
            assert_eq!(chat.iteration_timeout_minutes, expected);
            assert_eq!(saved.iteration_timeout_minutes, expected);
        };
        check(chat.clone(), saved.clone(), None);
        assert!(from_value::<SetLoopTimeoutRequest>(json!({})).is_err());
        assert!(
            from_value::<SetLoopTimeoutRequest>(json!({
                "iteration_timeout_minutes": 30,
                "verify_command": "true"
            }))
            .is_err()
        );
        for minutes in [None, Some(1), Some(30), Some(MAX_ITERATION_TIMEOUT_MINUTES)] {
            chat[key] = json!(minutes);
            saved[key] = json!(minutes);
            check(chat.clone(), saved.clone(), minutes);
            let req = from_value::<SetLoopTimeoutRequest>(json!({(key): minutes})).unwrap();
            assert_eq!(req.iteration_timeout_minutes, minutes);
        }
        for invalid in [
            json!(-1),
            json!(0),
            json!(MAX_ITERATION_TIMEOUT_MINUTES + 1),
            json!(1.5),
            json!("30"),
        ] {
            assert!(from_value::<SetLoopTimeoutRequest>(json!({(key): invalid})).is_err());
            chat[key] = invalid.clone();
            saved[key] = invalid;
            assert!(from_value::<ChatLoopConfig>(chat.clone()).is_err());
            assert!(from_value::<PerpetualLoopConfig>(saved.clone()).is_err());
        }
    }

    #[test]
    fn configurations_are_independent_of_runs_and_guard_stale_writes() {
        let db = AceStore::open_in_memory().unwrap();
        let cfg = validate(sample()).unwrap();
        assert_eq!(cfg.name, "Checks");
        assert_eq!(cfg.verify_command.as_deref(), Some("true"));
        let first = db.save_loop_config(None, cfg.clone()).unwrap().unwrap();
        let mut copy = cfg.clone();
        copy.name = "CHECKS".into();
        assert!(db.save_loop_config(None, copy.clone()).unwrap().is_none());
        copy.name = "Second".into();
        let second = db.save_loop_config(None, copy.clone()).unwrap().unwrap();
        let old = Some((first.id, first.revision));
        assert!(db.save_loop_config(old, copy.clone()).unwrap().is_none());
        copy.name = "Renamed".into();
        let new = db.save_loop_config(old, copy).unwrap().unwrap();
        assert_eq!(new.id, first.id);
        assert_eq!(new.revision, 2);
        assert!(db.loop_config(first.id, first.revision).unwrap().is_none());
        assert!(!db.delete_loop_config(first.id, first.revision).unwrap());
        assert!(db.save_loop_config(old, cfg.clone()).unwrap().is_none());
        assert!(db.delete_loop_config(new.id, new.revision).unwrap());
        assert!(
            db.save_loop_config(Some((new.id, new.revision)), cfg)
                .unwrap()
                .is_none()
        );
        let remaining = db.loop_configs().unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].id, second.id);
        assert_eq!(remaining[0].config.iteration_timeout_minutes, Some(30));
        assert!(db.list_loops().unwrap().is_empty());
    }

    #[test]
    fn configs_accept_optional_goals_and_enforce_run_limits() {
        let mut cfg = sample();
        cfg.max_iterations = None;
        assert!(validate(cfg.clone()).is_err());
        cfg.infinite = true;
        cfg.max_iterations = Some(42);
        cfg.verify_command = Some("  ".into());
        let saved = validate(cfg.clone()).unwrap();
        assert_eq!(saved.max_iterations, None);
        assert_eq!(saved.iteration_timeout_minutes, Some(30));
        assert_eq!(saved.verify_command, None);
        assert!(
            validate(PerpetualLoopConfig {
                name: "   ".into(),
                ..cfg.clone()
            })
            .is_err()
        );
        assert!(
            validate(PerpetualLoopConfig {
                breaker_threshold: 0,
                ..cfg.clone()
            })
            .is_err()
        );
        assert!(
            validate(PerpetualLoopConfig {
                cooldown_secs: 301,
                ..cfg
            })
            .is_err()
        );
    }
}
