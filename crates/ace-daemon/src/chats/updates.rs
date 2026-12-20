//! Standing consent for the agent's existing ACE release workflow. Only an
//! authenticated pairing can change it. Agent commands only recheck a snapshot.
use super::{App, Error, bad, err, find, internal};
use crate::{pairing::Access, state::AppState};
use ace_core::{auth::hash_token, store::UpdatePermissions};
use ace_protocol::Chat;
use axum::{
    Extension, Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use uuid::Uuid;

pub(super) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/chats/{id}/update-permissions", get(list).put(change))
        .route("/api/chats/{id}/update-permissions/check", post(check))
}

fn paired(s: &AppState, access: Access) -> Result<String, Error> {
    access
        .0
        .filter(|key| s.store.device_valid(key))
        .ok_or_else(|| {
            err(
                StatusCode::FORBIDDEN,
                "Manage update permissions on a paired device",
            )
        })
}

// Keep unrelated projects free of both the controls and the instruction.
fn applicable(chat: &Chat) -> bool {
    let dir = std::path::Path::new(chat.worktree_path.as_ref().unwrap_or(&chat.workspace_path));
    chat.assumed_intent.as_ref().is_some_and(|ai| ai.enabled)
        && dir.join("crates/ace-daemon/Cargo.toml").is_file()
        && dir
            .join("android/src/sh/ace/controller/AceActivity.java")
            .is_file()
}

fn view(p: &UpdatePermissions, available: bool) -> Json<Value> {
    Json(json!({"available":available, "revision":p.revision,
        "android":p.android_hash.is_some(), "computer":p.computer}))
}

async fn list(
    State(s): App,
    Extension(access): Extension<Access>,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, Error> {
    let key = paired(&s, access)?;
    let p = s.store.update_permissions(id, &key).map_err(internal)?;
    Ok(view(&p, applicable(&find(&s, id)?)))
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Target {
    Android,
    Computer,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    target: Target,
    allow: bool,
    revision: Uuid,
    installation_id: Option<Uuid>,
}

async fn change(
    State(s): App,
    Extension(access): Extension<Access>,
    Path(id): Path<Uuid>,
    Json(req): Json<Change>,
) -> Result<Json<Value>, Error> {
    let key = paired(&s, access)?;
    let _guard = s.chat_runs.lock();
    let available = applicable(&find(&s, id)?);
    if req.allow && !available {
        return Err(bad(
            "Enable Assumed Intent in an ACE Controller project chat first",
        ));
    }
    let mut p = s.store.update_permissions(id, &key).map_err(internal)?;
    let stale = || {
        err(
            StatusCode::CONFLICT,
            "Update permissions changed. Review the current settings.",
        )
    };
    if p.revision != req.revision {
        return Err(stale());
    }
    match (req.target, req.allow, req.installation_id) {
        (Target::Android, true, Some(marker)) if !marker.is_nil() => {
            p.android_hash = Some(hash_token(&marker.to_string()));
        }
        (Target::Android, false, None) => p.android_hash = None,
        (Target::Computer, allow, None) => p.computer = allow,
        _ => {
            return Err(bad(
                "Select the paired Android installation or this computer",
            ));
        }
    }
    if !s
        .store
        .save_update_permissions(id, &key, req.revision, &p)
        .map_err(internal)?
    {
        return Err(stale());
    }
    Ok(view(
        &s.store.update_permissions(id, &key).map_err(internal)?,
        available,
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Check {
    ticket: Uuid,
    target: Target,
    installation_id: Option<Uuid>,
}

async fn check(
    State(s): App,
    Extension(access): Extension<Access>,
    Path(id): Path<Uuid>,
    Json(req): Json<Check>,
) -> Result<Json<Value>, Error> {
    if access.0.is_some() {
        return Err(err(StatusCode::FORBIDDEN, "Recheck on the ACE host"));
    }
    let marker = match (req.target, req.installation_id) {
        (Target::Android, Some(id)) if !id.is_nil() => Some(hash_token(&id.to_string())),
        (Target::Computer, None) => None,
        _ => return Err(bad("Invalid update target")),
    };
    let chat = find(&s, id)?;
    let path = chat.worktree_path.as_ref().unwrap_or(&chat.workspace_path);
    let allowed = applicable(&chat)
        && chat.loop_config.is_none()
        && s.store.workspace_active(path).map_err(internal)?
        && s.store
            .allows_update(id, req.ticket, marker.as_deref())
            .map_err(internal)?;
    Ok(Json(json!({"allowed":allowed})))
}

#[derive(Clone)]
pub(super) struct Consent {
    pub ticket: Uuid,
    pub instructions: String,
}

pub(super) fn for_request(
    s: &AppState,
    chat: &Chat,
    device: &str,
    text: &str,
    message: i64,
) -> Option<Consent> {
    if !applicable(chat) || chat.loop_config.is_some() {
        return None;
    }
    let lower = text.trim().to_lowercase().replace('’', "'");
    // Withhold the ticket for common holds and status questions as well as
    // explicit installation requests (which have their own device scope).
    if [
        "[ace scheduled run]",
        "assumed intent (auto-proceeded",
        "install ",
        "activate ",
        "leave ",
        "is ",
        "did ",
        "has ",
        "have ",
        "what ",
        "when ",
        "why ",
        "check if ",
        "check whether ",
    ]
    .iter()
    .any(|prefix| lower.starts_with(prefix))
        || [
            "installed on ",
            "is it installed",
            "is this installed",
            "did you install",
            "status only",
            "status-only",
            "just check",
            "read only",
            "read-only",
            "diagnosis only",
            "plan only",
            "stage only",
            "stage-only",
            "without installing",
            "without activation",
            "only stage",
            "only build",
            "leave staged",
            "leave it staged",
            "leave both staged",
            "keep staged",
            "keep it staged",
            "don't install",
            "do not install",
            "no install",
            "don't activate",
            "do not activate",
            "don't update",
            "do not update",
            "don't deploy",
            "do not deploy",
            "without deploying",
            "computer only",
            "phone only",
            "fold only",
            "only on my",
            "only on the",
        ]
        .iter()
        .any(|phrase| lower.contains(phrase))
    {
        return None;
    }
    let p = s.store.update_permissions(chat.id, device).ok()?;
    if !p.computer && p.android_hash.is_none() {
        return None;
    }
    let ticket = s
        .store
        .register_update_request(message, p.revision)
        .ok()??;
    Some(Consent {
        ticket,
        instructions: instructions(&p),
    })
}

fn instructions(p: &UpdatePermissions) -> String {
    let mut hint = String::from(
        "\n\n[ACE saved update permissions]\n\
        The user explicitly opted in for the targets below in this chat. Only after you implement, test and stage an ACE Controller release for this user request, apply that release to the listed targets without asking again. Verify and report each outcome. \
        Current instructions take priority. Skip for status checks, information requests, plans, review, stage-only requests, unrelated work or any restriction on installation or devices. Never use this for an earlier build, another app, device, downgrade, first install, pairing, permission change or external transfer. Respect host and provider restrictions. \
        Require a fresh allowed=true response from the specified ACE command immediately before each action, including in any deferred job. A missing, false or failed check means leave staged. Never set or replace the permission environment.\n",
    );
    if p.android_hash.is_some() {
        hint.push_str("- This paired Android installation of sh.ace.controller only. Verify the existing package and matching signing certificate. Read /sdcard/Android/data/sh.ace.controller/files/ace-update-id via adb on the exact authorized transport. Run `$ACE_CLI update-permission android --installation-id <UUID-from-file>`. Only update in place on that same transport if matched. Verify installed APK checksum. Never guess from a model, name or address.\n");
    }
    if p.computer {
        hint.push_str("- This ACE host only. Run `$ACE_CLI update-permission computer` before queuing and again at activation. Back up, wait until ACE is idle, check for intervening updates, activate, verify the running binary and health, and roll back on failure.\n");
    }
    hint
}
