use crate::{
    chats::{App, Error, bad, err, installed, internal},
    state::AppState,
};
use ace_agents::{chat as cli, worktree::create_isolated_worktree};
use ace_protocol::{AgentProfile, AgentProviderKind, ServerEvent, Workspace};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    routing::{delete, get, patch},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    cmp::Ordering,
    collections::{HashMap, HashSet, VecDeque},
    path::{Path as FsPath, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
use uuid::Uuid;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .merge(crate::loop_configs::routes())
        .route("/api/workspaces", get(workspaces).post(add))
        .route("/api/workspaces/{id}", patch(edit))
        .route("/api/folders", get(folders))
        .route("/api/catalog", get(catalog).patch(enable).post(rescan))
        .route("/api/profiles", axum::routing::post(save))
        .route("/api/profiles/{name}", delete(remove))
}
fn changed(s: &AppState) {
    let _ = s.events.send(ServerEvent::ChatCatalogChanged);
}
pub(crate) fn valid_name(name: &str) -> Result<(), Error> {
    if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
        return Err(bad("Use a name between 1 and 64 characters"));
    }
    Ok(())
}
pub fn provider_id(provider: &AgentProviderKind, launcher: Option<&str>) -> String {
    launcher
        .map(|l| format!("@{l}"))
        .unwrap_or_else(|| provider.to_string())
}
#[derive(Deserialize)]
struct Enable {
    provider: AgentProviderKind,
    launcher: Option<String>,
    enabled: bool,
}
async fn enable(State(s): App, Json(req): Json<Enable>) -> Result<StatusCode, Error> {
    if matches!(
        req.provider,
        AgentProviderKind::Conductor | AgentProviderKind::Shell
    ) || req.launcher.as_ref().is_some_and(|id| {
        !s.launchers
            .lock()
            .get(id)
            .is_some_and(|l| l.provider == req.provider)
    }) {
        return Err(bad("Unknown chat provider"));
    }
    let id = provider_id(&req.provider, req.launcher.as_deref());
    s.store
        .set_provider_enabled(&id, req.enabled)
        .map_err(internal)?;
    changed(&s);
    Ok(StatusCode::NO_CONTENT)
}
async fn rescan(State(s): App) -> Result<StatusCode, Error> {
    let items = tokio::task::spawn_blocking(ace_agents::providers::discover_providers_fast)
        .await
        .map_err(internal)?;
    let launchers = tokio::task::spawn_blocking(cli::launchers)
        .await
        .map_err(internal)?
        .map_err(|_| bad("Invalid providers.json on the host. Previous providers kept."))?;
    *s.launchers.lock() = launchers;
    *s.providers.lock() = items;
    s.model_cache.clear();
    changed(&s);
    Ok(StatusCode::NO_CONTENT)
}
async fn catalog(State(s): App) -> Result<Json<Value>, Error> {
    let mut items = vec![];
    let disabled = s.store.disabled_providers().map_err(internal)?;
    for p in s
        .providers
        .lock()
        .iter()
        .filter(|p| p.kind != AgentProviderKind::Shell)
    {
        let (modes, efforts) = cli::choices(&p.kind);
        items.push(json!({
            "provider":p.kind,"label":p.display_name,"binary":p.binary,
            "enabled":!disabled.contains(&provider_id(&p.kind,None)),
            "installed":p.installed,"modes":modes,"efforts":efforts,"suggested_mode":cli::suggested_mode(&p.kind),"swarm_support":cli::swarm(&p.kind,None)
        }));
    }
    for (id, l) in s.launchers.lock().iter() {
        let (modes, efforts) = cli::choices(&l.provider);
        let custom = l.provider == AgentProviderKind::Custom;
        let modes = if l.provider == AgentProviderKind::Antigravity {
            cli::ANTIGRAVITY_PRINT_MODES
        } else {
            modes
        };
        items.push(json!({
            "provider":l.provider,"label":l.label,"launcher":id,
            "enabled":!disabled.contains(&provider_id(&l.provider,Some(id))),
            "installed":ace_agents::providers::which_binary(&l.command[0]).is_some(),
            "modes":if custom {json!(l.modes)}else{json!(modes)},
            "efforts":if custom {json!(l.efforts)}else{json!(efforts)},
            "model_selection":!custom || l.model_flag.is_some(),
            "swarm_support":cli::swarm(&l.provider,Some(l)),
            "suggested_mode":cli::suggested_mode_for(&l.provider,true)
        }));
    }
    Ok(Json(
        json!({"loop_targets":true,"loop_iteration_timeout":true,"agents":items,"profiles":s.store.profiles().map_err(internal)?}),
    ))
}
async fn save(State(s): App, Json(mut p): Json<AgentProfile>) -> Result<StatusCode, Error> {
    p.name = p.name.trim().to_owned();
    valid_name(&p.name)?;
    if p.name.contains('/') || matches!(p.name.as_str(), "." | "..") {
        return Err(bad("Choose a profile name without path separators"));
    }
    installed(&s, &p.target)?;
    s.store.save_profile(&p).map_err(internal)?;
    changed(&s);
    Ok(StatusCode::NO_CONTENT)
}
async fn remove(State(s): App, Path(name): Path<String>) -> Result<StatusCode, Error> {
    s.store.remove_profile(&name).map_err(internal)?;
    changed(&s);
    Ok(StatusCode::NO_CONTENT)
}
#[derive(Deserialize, Default)]
pub struct Location {
    workspace_path: Option<String>,
    #[serde(default)]
    isolate_worktree: bool,
    #[serde(default)]
    name: String,
}
impl Location {
    pub(crate) fn isolated(path: String, name: String) -> Self {
        Self {
            workspace_path: Some(path),
            isolate_worktree: true,
            name,
        }
    }
}
pub async fn register(s: &AppState, loc: Location) -> Result<Workspace, Error> {
    let name = loc.name.trim();
    if !name.is_empty() {
        valid_name(name)?;
    }
    let path = directory(
        loc.workspace_path
            .as_deref()
            .filter(|p| !p.trim().is_empty())
            .unwrap_or(&s.default_workspace),
    )
    .await?;
    let root = path.display().to_string();
    if lookup(s, s.scratch_id)?.path == root {
        if loc.isolate_worktree || (!name.is_empty() && name != "Scratch") {
            return Err(bad(
                "Scratch is a permanent workspace. Choose another folder for a named workspace or worktree.",
            ));
        }
        return lookup(s, s.scratch_id);
    }
    let mut title = name.to_owned();
    let (path, branch) = if loc.isolate_worktree {
        let ws = root.clone();
        let slug = if name.is_empty() {
            "workspace".into()
        } else {
            name.to_string()
        };
        let handle = tokio::task::spawn_blocking(move || {
            create_isolated_worktree(&ws, &slug, Uuid::new_v4())
        })
        .await
        .map_err(internal)?
        .map_err(bad)?;
        if !handle.isolated {
            return Err(bad(match handle.branch.as_str() {
                "unborn" => {
                    "This repository needs a first commit. Commit your files or use the current folder."
                }
                "local" => {
                    "This folder needs a Git repository for isolation. Turn off isolation to use it directly."
                }
                _ => {
                    "Git could not create a worktree. Check the repository and folder permissions."
                }
            }));
        }
        if title.is_empty() {
            title = handle.branch.clone();
        }
        (handle.path.display().to_string(), Some(handle.branch))
    } else {
        (root.clone(), None)
    };
    let w = s
        .store
        .register_workspace(&path, &root, &title, branch.as_deref())
        .map_err(internal)?;
    if w.archived {
        return Err(bad(
            "This workspace is archived. Restore it from Workspaces.",
        ));
    }
    Ok(w)
}
pub fn lookup(s: &AppState, id: i64) -> Result<Workspace, Error> {
    s.store
        .workspace(id)
        .map_err(internal)?
        .ok_or_else(|| err(StatusCode::NOT_FOUND, "Workspace not found"))
}
async fn add(State(s): App, Json(loc): Json<Location>) -> Result<Json<Workspace>, Error> {
    let w = register(&s, loc).await?;
    changed(&s);
    Ok(Json(w))
}
#[derive(Deserialize)]
struct Edit {
    name: Option<String>,
    archived: Option<bool>,
    pinned: Option<bool>,
}
async fn edit(
    State(s): App,
    Path(id): Path<i64>,
    Json(req): Json<Edit>,
) -> Result<Json<Workspace>, Error> {
    let _guard = s.chat_runs.lock();
    if id == s.scratch_id {
        return Err(bad(
            "Scratch is permanent and cannot be renamed, unpinned or archived.",
        ));
    }
    let mut w = lookup(&s, id)?;
    if let Some(name) = req.name {
        w.name = name.trim().into();
        valid_name(&w.name)?;
    }
    if let Some(a) = req.archived {
        w.archived = a;
    }
    if let Some(p) = req.pinned {
        w.pinned = p;
    }
    s.store.update_workspace(&w).map_err(bad)?;
    changed(&s);
    Ok(Json(w))
}
#[derive(Deserialize)]
struct Folder {
    path: Option<String>,
    q: Option<String>,
}

const SEARCH_TIME_BUDGET: Duration = Duration::from_millis(120);
const SEARCH_MAX_VISITED: usize = 4_000;
const SEARCH_PRIORITY_DEPTH: usize = 4;
const SEARCH_HOME_DEPTH: usize = 3;
const SEARCH_GIT_CHECK_CAP: usize = 80;
const SEARCH_MAX_RESULTS: usize = 40;

const COMMON_CODE_DIRS: &[&str] = &[
    "Development",
    "Projects",
    "Code",
    "src",
    "dev",
    "work",
    "repos",
    "workspace",
    "Workspace",
];

const SKIP_DIRS: &[&str] = &[
    "node_modules",
    "target",
    "dist",
    "build",
    "out",
    "vendor",
    "__pycache__",
    "venv",
    "pkg",
    "Pods",
    "Library",
    "Trash",
    "Cache",
    "Caches",
];

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
struct FolderMatch {
    path: String,
    name: String,
    display: String,
    git: bool,
    workspace_id: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
struct FolderSearchResponse {
    query: String,
    paths: Vec<String>,
    matches: Vec<FolderMatch>,
    truncated: bool,
}

struct FolderSearchParams {
    query: String,
    start_path: Option<PathBuf>,
    default_workspace: Option<PathBuf>,
    workspaces: Vec<(i64, String)>,
    home: Option<PathBuf>,
}

struct HomeContext {
    raw: Option<PathBuf>,
    canon: Option<PathBuf>,
}

impl HomeContext {
    fn new(home: Option<PathBuf>) -> Self {
        let canon = home
            .as_deref()
            .and_then(|h| std::fs::canonicalize(h).ok())
            .filter(|c| home.as_ref() != Some(c));
        Self { raw: home, canon }
    }

    fn dir(&self) -> Option<&FsPath> {
        self.canon.as_deref().or(self.raw.as_deref())
    }

    fn expand_direct(&self, q: &str) -> Option<PathBuf> {
        if q == "~" {
            return self.dir().map(PathBuf::from);
        }
        if let Some(rest) = q.strip_prefix("~/") {
            let base = self.dir()?;
            let trimmed = rest.trim_start_matches('/');
            return Some(if trimmed.is_empty() {
                base.to_path_buf()
            } else {
                base.join(trimmed)
            });
        }
        if q.starts_with('/') {
            return Some(PathBuf::from(q));
        }
        None
    }

    fn display_path(&self, path: &FsPath) -> String {
        for base in [self.canon.as_deref(), self.raw.as_deref()]
            .into_iter()
            .flatten()
        {
            if let Ok(rel) = path.strip_prefix(base) {
                return if rel.as_os_str().is_empty() {
                    "~".to_owned()
                } else {
                    format!("~/{}", rel.display())
                };
            }
        }
        path.display().to_string()
    }
}

struct QuerySpec {
    raw_lower: String,
    tokens: Vec<String>,
    joined_tokens: String,
    include_hidden: bool,
    allow_dot_git: bool,
}

impl QuerySpec {
    fn new(raw_query: &str, full_query_for_hidden: &str) -> Self {
        let raw_lower = raw_query.trim().to_lowercase();
        let tokens: Vec<String> = raw_lower
            .split(|c: char| c.is_whitespace() || c == '/')
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        let joined_tokens = if tokens.len() > 1 {
            tokens.concat()
        } else {
            String::new()
        };
        let full_lower = full_query_for_hidden.trim().to_lowercase();
        let include_hidden = full_lower
            .split(|c: char| c.is_whitespace() || c == '/')
            .any(|seg| seg.starts_with('.'));
        let allow_dot_git = full_lower
            .split(|c: char| c.is_whitespace() || c == '/')
            .any(|seg| seg == ".git");
        Self {
            raw_lower,
            tokens,
            joined_tokens,
            include_hidden,
            allow_dot_git,
        }
    }
}

struct MatchScratch {
    name_lower: String,
    path_lower: String,
}

impl MatchScratch {
    fn new() -> Self {
        Self {
            name_lower: String::with_capacity(64),
            path_lower: String::with_capacity(128),
        }
    }
}

struct Candidate {
    path: PathBuf,
    name: String,
    display: String,
    score: i32,
    workspace_id: Option<i64>,
    git: bool,
}

struct QueueItem {
    path: PathBuf,
    depth: usize,
    max_depth: usize,
}

fn lowercase_into(src: &str, dst: &mut String) {
    dst.clear();
    if src.is_ascii() {
        dst.push_str(src);
        dst.make_ascii_lowercase();
    } else {
        for ch in src.chars() {
            for lc in ch.to_lowercase() {
                dst.push(lc);
            }
        }
    }
}

fn is_word_boundary_match(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let mut prev_sep = false;
    for (idx, ch) in haystack.char_indices() {
        if prev_sep && haystack[idx..].starts_with(needle) {
            return true;
        }
        prev_sep = matches!(ch, '-' | '_' | ' ' | '.');
    }
    false
}

fn tokens_in_order(haystack: &str, tokens: &[String]) -> bool {
    let mut rest = haystack;
    for tok in tokens {
        let Some(pos) = rest.find(tok.as_str()) else {
            return false;
        };
        rest = &rest[pos + tok.len()..];
    }
    true
}

fn fuzzy_subsequence_bonus(haystack: &str, needle: &str) -> Option<i32> {
    let mut needle_chars = needle.chars();
    let mut target = needle_chars.next()?;
    let mut prev_matched_pos: Option<usize> = None;
    let mut prev_sep = true;
    let mut bonus: i32 = 0;

    for (pos, ch) in haystack.chars().enumerate() {
        if ch == target {
            if let Some(prev) = prev_matched_pos
                && pos == prev + 1
            {
                bonus += 12;
            } else if prev_sep {
                bonus += 4;
            }
            prev_matched_pos = Some(pos);
            match needle_chars.next() {
                Some(next) => target = next,
                None => return Some(bonus.min(60)),
            }
        }
        prev_sep = matches!(ch, '-' | '_' | ' ' | '.');
    }
    None
}

fn score_match(
    spec: &QuerySpec,
    name: &str,
    match_path: impl FnOnce() -> String,
    scratch: &mut MatchScratch,
) -> Option<i32> {
    if spec.raw_lower.is_empty() {
        return None;
    }
    lowercase_into(name, &mut scratch.name_lower);
    let name_lower = scratch.name_lower.as_str();
    let needle = if spec.tokens.len() == 1 {
        spec.tokens[0].as_str()
    } else {
        spec.raw_lower.as_str()
    };

    if name_lower == needle {
        return Some(1000);
    }
    if name_lower.starts_with(needle) {
        return Some(860);
    }
    if is_word_boundary_match(name_lower, needle) {
        return Some(740);
    }
    if name_lower.contains(needle) {
        return Some(640);
    }
    if spec.tokens.len() > 1 {
        let path_str = match_path();
        lowercase_into(&path_str, &mut scratch.path_lower);
        let path_lower = scratch.path_lower.as_str();
        if spec
            .tokens
            .iter()
            .all(|tok| path_lower.contains(tok.as_str()))
        {
            let mut bonus = 0;
            if tokens_in_order(path_lower, &spec.tokens) {
                bonus += 10;
            }
            if let Some(last) = spec.tokens.last() {
                if name_lower == *last {
                    bonus += 25;
                } else if name_lower.starts_with(last.as_str()) {
                    bonus += 20;
                } else if is_word_boundary_match(name_lower, last) {
                    bonus += 15;
                } else if name_lower.contains(last.as_str()) {
                    bonus += 10;
                }
            }
            return Some(540 + bonus);
        }
    }
    let fuzzy_needle = if spec.tokens.len() == 1 {
        spec.tokens[0].as_str()
    } else {
        spec.joined_tokens.as_str()
    };
    if !fuzzy_needle.is_empty()
        && let Some(bonus) = fuzzy_subsequence_bonus(name_lower, fuzzy_needle)
    {
        return Some(420 + bonus);
    }
    None
}

fn depth_bonus(depth: usize) -> i32 {
    30usize.saturating_sub(depth.saturating_mul(7)) as i32
}

fn folder_name(path: &FsPath) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

fn should_skip_dir(name: &str, spec: &QuerySpec) -> bool {
    if name.starts_with('.') {
        if !spec.include_hidden {
            return true;
        }
        if name == ".git" && !spec.allow_dot_git {
            return true;
        }
    }
    SKIP_DIRS.contains(&name)
}

fn is_virtual_root_dir(path: &FsPath, raw_query: &str) -> bool {
    let Some(s) = path.to_str() else {
        return false;
    };
    matches!(s, "/proc" | "/sys" | "/dev") && !raw_query.starts_with(s)
}

fn cmp_candidates(a: &Candidate, b: &Candidate) -> Ordering {
    b.score
        .cmp(&a.score)
        .then_with(|| a.name.len().cmp(&b.name.len()))
        .then_with(|| a.display.len().cmp(&b.display.len()))
        .then_with(|| a.display.cmp(&b.display))
}

enum SearchMode {
    DirectExisting,
    DirectPrefix { root: PathBuf },
    Global,
}

fn search_folders(params: FolderSearchParams) -> FolderSearchResponse {
    let start = Instant::now();
    let raw_q = params.query.trim();
    if raw_q.is_empty() {
        return FolderSearchResponse {
            query: String::new(),
            paths: Vec::new(),
            matches: Vec::new(),
            truncated: false,
        };
    }

    let home_ctx = HomeContext::new(params.home);
    let mut workspace_map: HashMap<PathBuf, i64> = HashMap::with_capacity(params.workspaces.len());
    for (id, raw) in &params.workspaces {
        let p = PathBuf::from(raw);
        workspace_map.entry(p.clone()).or_insert(*id);
        if let Ok(canon) = std::fs::canonicalize(&p) {
            workspace_map.entry(canon).or_insert(*id);
        }
    }

    let mut queue: VecDeque<QueueItem> = VecDeque::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut candidates: Vec<Candidate> = Vec::new();
    let mut scratch = MatchScratch::new();
    let mut truncated = false;

    let ws_lookup = |p: &FsPath| -> (Option<i64>, i32) {
        let id = workspace_map.get(p).copied();
        let bonus = if id.is_some() { 90 } else { 0 };
        (id, bonus)
    };

    let is_direct = raw_q == "~" || raw_q.starts_with("~/") || raw_q.starts_with('/');
    let (mode, spec) = if is_direct {
        let trailing_dot_parent = if raw_q == "/." {
            Some(PathBuf::from("/"))
        } else if raw_q == "~/." {
            home_ctx.dir().map(PathBuf::from)
        } else if let Some(stripped) = raw_q.strip_suffix("/.") {
            home_ctx.expand_direct(stripped)
        } else {
            None
        };

        if let Some(parent) = trailing_dot_parent {
            let mut prefix = parent;
            let mut trailing_parts = vec![".".to_owned()];
            while !prefix.is_dir() {
                match prefix.file_name() {
                    Some(part) => {
                        trailing_parts.push(part.to_string_lossy().into_owned());
                        if !prefix.pop() {
                            break;
                        }
                    }
                    None => break,
                }
            }
            if !prefix.is_dir() {
                return FolderSearchResponse {
                    query: raw_q.to_owned(),
                    paths: Vec::new(),
                    matches: Vec::new(),
                    truncated: false,
                };
            }
            trailing_parts.reverse();
            let trailing_query = trailing_parts.join("/");
            let root = std::fs::canonicalize(&prefix).unwrap_or(prefix);
            let max_depth = if root.parent().is_none() {
                2
            } else {
                SEARCH_PRIORITY_DEPTH
            };
            seen.insert(root.clone());
            queue.push_back(QueueItem {
                path: root.clone(),
                depth: 0,
                max_depth,
            });
            (
                SearchMode::DirectPrefix { root },
                QuerySpec::new(&trailing_query, raw_q),
            )
        } else {
            let Some(expanded) = home_ctx.expand_direct(raw_q) else {
                return FolderSearchResponse {
                    query: raw_q.to_owned(),
                    paths: Vec::new(),
                    matches: Vec::new(),
                    truncated: false,
                };
            };
            if expanded.is_dir() {
                let root = std::fs::canonicalize(&expanded).unwrap_or(expanded);
                let (workspace_id, ws_bonus) = ws_lookup(&root);
                candidates.push(Candidate {
                    display: home_ctx.display_path(&root),
                    name: folder_name(&root),
                    path: root.clone(),
                    score: 2000 + ws_bonus,
                    workspace_id,
                    git: false,
                });
                let max_depth = if root.parent().is_none() { 1 } else { 2 };
                seen.insert(root.clone());
                queue.push_back(QueueItem {
                    path: root,
                    depth: 0,
                    max_depth,
                });
                (SearchMode::DirectExisting, QuerySpec::new("", raw_q))
            } else {
                let mut prefix = expanded;
                let mut trailing_parts: Vec<String> = Vec::new();
                while !prefix.is_dir() {
                    match prefix.file_name() {
                        Some(part) => {
                            trailing_parts.push(part.to_string_lossy().into_owned());
                            if !prefix.pop() {
                                break;
                            }
                        }
                        None => break,
                    }
                }
                if !prefix.is_dir() {
                    return FolderSearchResponse {
                        query: raw_q.to_owned(),
                        paths: Vec::new(),
                        matches: Vec::new(),
                        truncated: false,
                    };
                }
                trailing_parts.reverse();
                let trailing_query = trailing_parts.join("/");
                let root = std::fs::canonicalize(&prefix).unwrap_or(prefix);
                let max_depth = if root.parent().is_none() {
                    2
                } else {
                    SEARCH_PRIORITY_DEPTH
                };
                seen.insert(root.clone());
                queue.push_back(QueueItem {
                    path: root.clone(),
                    depth: 0,
                    max_depth,
                });
                (
                    SearchMode::DirectPrefix { root },
                    QuerySpec::new(&trailing_query, raw_q),
                )
            }
        }
    } else {
        let spec = QuerySpec::new(raw_q, raw_q);
        let mut seed_root = |raw: &FsPath, max_depth: usize| {
            if seen.len() >= SEARCH_MAX_VISITED {
                return;
            }
            let Ok(canon) = std::fs::canonicalize(raw) else {
                return;
            };
            if !canon.is_dir() || !seen.insert(canon.clone()) {
                return;
            }
            let name = folder_name(&canon);
            if let Some(mscore) =
                score_match(&spec, &name, || home_ctx.display_path(&canon), &mut scratch)
            {
                let (workspace_id, ws_bonus) = ws_lookup(&canon);
                candidates.push(Candidate {
                    display: home_ctx.display_path(&canon),
                    name,
                    path: canon.clone(),
                    score: mscore + ws_bonus + depth_bonus(0),
                    workspace_id,
                    git: false,
                });
            }
            queue.push_back(QueueItem {
                path: canon,
                depth: 0,
                max_depth,
            });
        };

        // 0. Optional caller-supplied starting directory
        if let Some(sp) = params.start_path.as_deref() {
            let resolved = sp
                .to_str()
                .filter(|s| *s == "~" || s.starts_with("~/"))
                .and_then(|s| home_ctx.expand_direct(s));
            seed_root(resolved.as_deref().unwrap_or(sp), SEARCH_PRIORITY_DEPTH);
        }
        // 1. Existing workspace roots
        for (_, ws_path) in &params.workspaces {
            seed_root(FsPath::new(ws_path), SEARCH_PRIORITY_DEPTH);
        }
        // 2. default_workspace and default_workspace.parent()
        if let Some(dw) = params.default_workspace.as_deref() {
            seed_root(dw, SEARCH_PRIORITY_DEPTH);
            if let Some(parent) = dw.parent()
                && parent.parent().is_some()
            {
                seed_root(parent, SEARCH_PRIORITY_DEPTH);
            }
        }
        // 3. Common code directories under $HOME
        if let Some(home_dir) = home_ctx.dir() {
            for dir_name in COMMON_CODE_DIRS {
                seed_root(&home_dir.join(dir_name), SEARCH_PRIORITY_DEPTH);
            }
            // 4. $HOME itself (shallow depth <= 3)
            seed_root(home_dir, SEARCH_HOME_DEPTH);
        }

        (SearchMode::Global, spec)
    };

    while let Some(item) = queue.pop_front() {
        if start.elapsed() >= SEARCH_TIME_BUDGET || seen.len() >= SEARCH_MAX_VISITED {
            truncated = true;
            break;
        }
        if item.depth >= item.max_depth {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&item.path) else {
            continue;
        };
        let child_depth = item.depth + 1;
        let mut entry_counter: usize = 0;

        for entry in entries {
            entry_counter += 1;
            if entry_counter & 31 == 0 && start.elapsed() >= SEARCH_TIME_BUDGET {
                truncated = true;
                break;
            }
            let Ok(entry) = entry else {
                continue;
            };
            // Never follow directory symlinks (DirEntry::file_type does not follow symlinks on Unix)
            if !entry.file_type().is_ok_and(|ft| ft.is_dir()) {
                continue;
            }
            let file_name = entry.file_name();
            let name_cow = file_name.to_string_lossy();
            if should_skip_dir(&name_cow, &spec) {
                continue;
            }
            let child_path = entry.path();
            if is_virtual_root_dir(&child_path, raw_q) {
                continue;
            }
            if seen.contains(&child_path) {
                continue;
            }
            if seen.len() >= SEARCH_MAX_VISITED {
                truncated = true;
                break;
            }

            let matched_score = match &mode {
                SearchMode::DirectExisting => Some(if child_depth == 1 { 800 } else { 400 }),
                SearchMode::DirectPrefix { root } => score_match(
                    &spec,
                    &name_cow,
                    || {
                        child_path
                            .strip_prefix(root)
                            .unwrap_or(&child_path)
                            .display()
                            .to_string()
                    },
                    &mut scratch,
                ),
                SearchMode::Global => score_match(
                    &spec,
                    &name_cow,
                    || home_ctx.display_path(&child_path),
                    &mut scratch,
                ),
            };

            if let Some(mscore) = matched_score {
                let (workspace_id, ws_bonus) = ws_lookup(&child_path);
                candidates.push(Candidate {
                    display: home_ctx.display_path(&child_path),
                    name: name_cow.into_owned(),
                    path: child_path.clone(),
                    score: mscore + ws_bonus + depth_bonus(child_depth),
                    workspace_id,
                    git: false,
                });
            }

            if child_depth < item.max_depth {
                seen.insert(child_path.clone());
                queue.push_back(QueueItem {
                    path: child_path,
                    depth: child_depth,
                    max_depth: item.max_depth,
                });
            } else {
                seen.insert(child_path);
            }
        }
        if truncated {
            break;
        }
    }

    if candidates.len() > SEARCH_MAX_RESULTS {
        truncated = true;
    }

    // Evaluate `.git` only on the top 80 candidates so traversal stays blazing fast.
    if candidates.len() > SEARCH_GIT_CHECK_CAP {
        candidates.select_nth_unstable_by(SEARCH_GIT_CHECK_CAP, cmp_candidates);
        candidates.truncate(SEARCH_GIT_CHECK_CAP);
    }
    for cand in &mut candidates {
        if cand.path.join(".git").exists() {
            cand.git = true;
            cand.score += 70;
        }
    }

    candidates.sort_unstable_by(cmp_candidates);
    candidates.truncate(SEARCH_MAX_RESULTS);

    let matches: Vec<FolderMatch> = candidates
        .into_iter()
        .map(|c| FolderMatch {
            path: c.path.display().to_string(),
            name: c.name,
            display: c.display,
            git: c.git,
            workspace_id: c.workspace_id,
        })
        .collect();
    let paths: Vec<String> = matches.iter().map(|m| m.path.clone()).collect();

    FolderSearchResponse {
        query: raw_q.to_owned(),
        paths,
        matches,
        truncated,
    }
}

pub(crate) async fn directory(path: &str) -> Result<PathBuf, Error> {
    let dir = if path == "~" || path.starts_with("~/") {
        HomeContext::new(std::env::var_os("HOME").map(PathBuf::from))
            .expand_direct(path)
            .ok_or_else(|| bad("Cannot find the host home folder"))?
    } else {
        PathBuf::from(path)
    };
    tokio::fs::canonicalize(dir)
        .await
        .ok()
        .filter(|p| p.is_dir())
        .ok_or_else(|| bad("Choose an existing folder on the host"))
}
async fn children(dir: &std::path::Path) -> Result<Vec<String>, Error> {
    let mut iter = tokio::fs::read_dir(dir)
        .await
        .map_err(|_| bad("Cannot open folder"))?;
    let mut paths = vec![];
    while let Some(entry) = iter.next_entry().await.map_err(bad)? {
        if !entry.file_name().to_string_lossy().starts_with('.')
            && entry.file_type().await.is_ok_and(|t| t.is_dir())
        {
            paths.push(entry.path().display().to_string());
            if paths.len() == 300 {
                break;
            }
        }
    }
    paths.sort();
    Ok(paths)
}
async fn folders(State(s): App, Query(folder): Query<Folder>) -> Result<Json<Value>, Error> {
    if let Some(query) = folder.q.as_deref().map(str::trim).filter(|q| !q.is_empty()) {
        let active = s.store.workspaces().map_err(internal)?;
        let mut workspaces: Vec<(i64, String)> = Vec::with_capacity(active.len());
        for w in active.iter().filter(|w| !w.archived) {
            workspaces.push((w.id, w.path.clone()));
        }
        for w in active.iter().filter(|w| !w.archived && w.root != w.path) {
            workspaces.push((w.id, w.root.clone()));
        }
        let params = FolderSearchParams {
            query: query.to_owned(),
            start_path: folder
                .path
                .as_deref()
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(PathBuf::from),
            default_workspace: Some(PathBuf::from(s.default_workspace.clone())),
            workspaces,
            home: std::env::var_os("HOME").map(PathBuf::from),
        };
        let result = tokio::task::spawn_blocking(move || search_folders(params))
            .await
            .map_err(internal)?;
        return Ok(Json(serde_json::to_value(result).map_err(internal)?));
    }
    let dir = directory(folder.path.as_deref().unwrap_or(&s.default_workspace)).await?;
    Ok(Json(
        json!({"path":dir,"parent":dir.parent(),"paths":children(&dir).await?}),
    ))
}
async fn workspaces(State(s): App) -> Result<Json<Value>, Error> {
    let cwd = PathBuf::from(&s.default_workspace);
    let paths = children(cwd.parent().unwrap_or(&cwd))
        .await
        .unwrap_or_default();
    Ok(Json(
        json!({"default":s.default_workspace,"scratch_id":s.scratch_id,"paths":paths,"items":s.store.workspaces().map_err(internal)?}),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("ace-catalog-{label}-{}", Uuid::new_v4()));
            std::fs::create_dir_all(&dir).expect("create temp test dir");
            Self(std::fs::canonicalize(&dir).unwrap_or(dir))
        }

        fn mkdir(&self, rel: &str) -> PathBuf {
            let p = self.0.join(rel);
            std::fs::create_dir_all(&p).expect("create nested test dir");
            p
        }

        fn path(&self) -> &FsPath {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn search(
        query: &str,
        home: Option<&FsPath>,
        start_path: Option<&FsPath>,
        default_workspace: Option<&FsPath>,
        workspaces: Vec<(i64, String)>,
    ) -> FolderSearchResponse {
        search_folders(FolderSearchParams {
            query: query.to_owned(),
            start_path: start_path.map(PathBuf::from),
            default_workspace: default_workspace.map(PathBuf::from),
            workspaces,
            home: home.map(PathBuf::from),
        })
    }

    #[test]
    fn ranking_order_exact_prefix_boundary_contains_fuzzy() {
        let tmp = TempDir::new("ranking");
        tmp.mkdir("Development/alpha");
        tmp.mkdir("Development/alpha-service");
        tmp.mkdir("Development/my-alpha");
        tmp.mkdir("Development/prealpha");
        tmp.mkdir("Development/al-ph-a");
        tmp.mkdir("Development/a1l2p3h4a");
        tmp.mkdir("Development/unrelated");

        let resp = search("alpha", Some(tmp.path()), None, None, vec![]);
        let names: Vec<&str> = resp.matches.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "alpha",
                "alpha-service",
                "my-alpha",
                "prealpha",
                "al-ph-a",
                "a1l2p3h4a",
            ]
        );
        assert_eq!(resp.query, "alpha");
        assert!(!resp.truncated);
        assert_eq!(
            resp.paths,
            resp.matches
                .iter()
                .map(|m| m.path.clone())
                .collect::<Vec<_>>()
        );
        assert_eq!(resp.matches[0].display, "~/Development/alpha");
    }

    #[test]
    fn multi_token_path_matching() {
        let tmp = TempDir::new("multitoken");
        let expected = tmp.mkdir("dev/alpha-app");
        tmp.mkdir("dev/beta-app");
        tmp.mkdir("other/alpha-app");

        let resp = search("dev alpha", Some(tmp.path()), None, None, vec![]);
        assert_eq!(resp.matches.len(), 1);
        assert_eq!(resp.matches[0].path, expected.display().to_string());
        assert_eq!(resp.matches[0].display, "~/dev/alpha-app");
        assert_eq!(resp.matches[0].name, "alpha-app");

        let slash_resp = search("dev/alpha", Some(tmp.path()), None, None, vec![]);
        assert_eq!(slash_resp.matches.len(), 1);
        assert_eq!(slash_resp.matches[0].path, expected.display().to_string());
    }

    #[test]
    fn skips_noise_and_hidden_dirs_unless_dot_queried() {
        let tmp = TempDir::new("skips");
        tmp.mkdir("Development/app/node_modules/alpha-dep");
        tmp.mkdir("Development/app/target/alpha-build");
        tmp.mkdir("Development/app/dist/alpha-dist");
        tmp.mkdir("Development/app/build/alpha-out");
        tmp.mkdir("Development/app/vendor/alpha-v");
        tmp.mkdir("Development/app/__pycache__/alpha-py");
        tmp.mkdir("Development/app/.hidden/alpha-secret");
        let cfg = tmp.mkdir("Development/.config/alpha-cfg");
        let real = tmp.mkdir("Development/alpha-real");

        let resp = search("alpha", Some(tmp.path()), None, None, vec![]);
        let paths: Vec<&str> = resp.paths.iter().map(String::as_str).collect();
        assert_eq!(paths, vec![real.display().to_string()]);

        let target_resp = search("target", Some(tmp.path()), None, None, vec![]);
        assert!(target_resp.matches.is_empty());

        let nm_resp = search("node_modules", Some(tmp.path()), None, None, vec![]);
        assert!(nm_resp.matches.is_empty());

        let dot_resp = search(".config", Some(tmp.path()), None, None, vec![]);
        assert!(
            dot_resp
                .matches
                .iter()
                .any(|m| m.path == cfg.parent().unwrap().display().to_string()),
            "expected .config to be found when dot-queried, got: {:?}",
            dot_resp.matches
        );

        let dot_multi = search(".config alpha", Some(tmp.path()), None, None, vec![]);
        assert!(
            dot_multi
                .matches
                .iter()
                .any(|m| m.path == cfg.display().to_string()),
            "expected .config/alpha-cfg to be found when dot-queried, got: {:?}",
            dot_multi.matches
        );
    }

    #[test]
    fn direct_path_prefix_and_existing_dir_completion() {
        let tmp = TempDir::new("direct");
        let proj = tmp.mkdir("proj");
        let alpha_svc = tmp.mkdir("proj/alpha-service");
        let alpha_web = tmp.mkdir("proj/alpha-web");
        tmp.mkdir("proj/beta-tool");
        tmp.mkdir("proj/alpha-service/nested");

        // Absolute path prefix completion: <tempdir>/proj/alp -> alpha-web, alpha-service
        let prefix_q = format!("{}/alp", proj.display());
        let resp = search(&prefix_q, Some(tmp.path()), None, None, vec![]);
        let names: Vec<&str> = resp.matches.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, vec!["alpha-web", "alpha-service"]);
        assert!(resp.paths.contains(&alpha_svc.display().to_string()));
        assert!(resp.paths.contains(&alpha_web.display().to_string()));

        // Tilde prefix completion: ~/proj/alp
        let tilde_resp = search("~/proj/alp", Some(tmp.path()), None, None, vec![]);
        let tilde_names: Vec<&str> = tilde_resp.matches.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(tilde_names, vec!["alpha-web", "alpha-service"]);
        assert_eq!(tilde_resp.matches[0].display, "~/proj/alpha-web");

        // Existing directory direct path: includes directory itself first + shallow children
        let existing_q = proj.display().to_string();
        let existing_resp = search(&existing_q, Some(tmp.path()), None, None, vec![]);
        assert_eq!(existing_resp.matches[0].path, proj.display().to_string());
        let child_names: Vec<&str> = existing_resp
            .matches
            .iter()
            .skip(1)
            .take(3)
            .map(|m| m.name.as_str())
            .collect();
        assert!(child_names.contains(&"alpha-service"));
        assert!(child_names.contains(&"alpha-web"));
        assert!(child_names.contains(&"beta-tool"));
    }

    #[test]
    fn git_repo_and_workspace_detection_and_bonuses() {
        let tmp = TempDir::new("git");
        let plain = tmp.mkdir("Development/omega-plain");
        let git_repo = tmp.mkdir("Development/omega-git");
        std::fs::create_dir(git_repo.join(".git")).expect("create .git dir");
        let worktree = tmp.mkdir("Development/omega-wt");
        std::fs::write(worktree.join(".git"), "gitdir: ../.git/worktrees/wt")
            .expect("create .git worktree file");
        let ws = tmp.mkdir("Development/omega-ws");

        let resp = search(
            "omega",
            Some(tmp.path()),
            None,
            None,
            vec![(7, ws.display().to_string())],
        );
        assert_eq!(resp.matches.len(), 4);

        let by_path: HashMap<&str, &FolderMatch> =
            resp.matches.iter().map(|m| (m.path.as_str(), m)).collect();
        let m_ws = by_path[ws.display().to_string().as_str()];
        let m_git = by_path[git_repo.display().to_string().as_str()];
        let m_wt = by_path[worktree.display().to_string().as_str()];
        let m_plain = by_path[plain.display().to_string().as_str()];

        assert_eq!(m_ws.workspace_id, Some(7));
        assert!(!m_ws.git);
        assert!(m_git.git);
        assert_eq!(m_git.workspace_id, None);
        assert!(m_wt.git);
        assert!(!m_plain.git);

        // Workspace (+90) + depth 0 (+30) beats git (+70) + depth 1 (+23), which beats plain (+0)
        assert_eq!(resp.matches[0].path, ws.display().to_string());
        assert_eq!(resp.matches[3].path, plain.display().to_string());
    }

    #[cfg(unix)]
    #[test]
    fn does_not_follow_directory_symlinks() {
        let tmp = TempDir::new("symlink");
        let dev = tmp.mkdir("Development");
        let real = tmp.mkdir("Development/real/alpha-real");
        let outside = tmp.mkdir("outside");
        tmp.mkdir("outside/alpha-linked");

        std::os::unix::fs::symlink(&dev, dev.join("loop-link")).expect("create symlink loop");
        std::os::unix::fs::symlink(&outside, dev.join("alias-link")).expect("create alias symlink");

        let resp = search("alpha", None, Some(&dev), None, vec![]);
        let paths: Vec<&str> = resp.paths.iter().map(String::as_str).collect();
        assert_eq!(paths, vec![real.display().to_string()]);
    }

    #[test]
    fn fast_completion_within_budget_and_caps_results_at_40() {
        let tmp = TempDir::new("perf");
        for i in 0..80 {
            tmp.mkdir(&format!("Development/proj-{i:03}/sub-a"));
            tmp.mkdir(&format!("Development/proj-{i:03}/sub-b"));
        }

        let t0 = Instant::now();
        let resp = search("proj", Some(tmp.path()), None, None, vec![]);
        let elapsed = t0.elapsed();

        assert_eq!(resp.matches.len(), SEARCH_MAX_RESULTS);
        assert_eq!(resp.paths.len(), SEARCH_MAX_RESULTS);
        assert!(resp.truncated);
        assert!(
            elapsed < SEARCH_TIME_BUDGET,
            "folder search took {:?}, exceeding {:?}",
            elapsed,
            SEARCH_TIME_BUDGET
        );
    }

    #[tokio::test]
    async fn existing_children_listing_remains_backwards_compatible() {
        let tmp = TempDir::new("compat");
        let b = tmp.mkdir("beta");
        let a = tmp.mkdir("alpha");
        tmp.mkdir(".hidden");

        let list = children(tmp.path()).await.expect("list children");
        assert_eq!(list, vec![a.display().to_string(), b.display().to_string()]);
    }

    #[test]
    fn depth_limits_priority_4_vs_home_3() {
        let tmp = TempDir::new("depths");
        let prio_d4 = tmp.mkdir("Development/d1/d2/d3/findme-p4");
        tmp.mkdir("Development/d1/d2/d3/d4/findme-p5");
        let home_d3 = tmp.mkdir("misc/d2/findme-h3");
        tmp.mkdir("misc/d2/d3/findme-h4");

        let resp = search("findme", Some(tmp.path()), None, None, vec![]);
        let names: Vec<&str> = resp.matches.iter().map(|m| m.name.as_str()).collect();
        assert!(
            names.contains(&"findme-p4"),
            "expected depth-4 under priority root, got {names:?}"
        );
        assert!(
            !names.contains(&"findme-p5"),
            "depth-5 under priority root should be skipped, got {names:?}"
        );
        assert!(
            names.contains(&"findme-h3"),
            "expected depth-3 under $HOME, got {names:?}"
        );
        assert!(
            !names.contains(&"findme-h4"),
            "depth-4 under $HOME should be skipped, got {names:?}"
        );
        assert!(resp.paths.contains(&prio_d4.display().to_string()));
        assert!(resp.paths.contains(&home_d3.display().to_string()));
    }

    #[test]
    fn direct_tilde_dot_and_response_json_schema() {
        let tmp = TempDir::new("dotschema");
        let cfg = tmp.mkdir(".config");
        std::fs::create_dir(cfg.join(".git")).expect("create .git");
        tmp.mkdir("Documents");

        let resp = search(
            "~/.",
            Some(tmp.path()),
            None,
            None,
            vec![(9, cfg.display().to_string())],
        );
        assert_eq!(resp.matches.len(), 1);
        assert_eq!(resp.matches[0].name, ".config");
        assert_eq!(resp.matches[0].display, "~/.config");
        assert!(resp.matches[0].git);
        assert_eq!(resp.matches[0].workspace_id, Some(9));

        let val = serde_json::to_value(&resp).expect("serialize response");
        assert_eq!(val["query"], "~/.");
        assert_eq!(val["truncated"], false);
        assert_eq!(val["paths"][0], cfg.display().to_string());
        assert_eq!(val["matches"][0]["name"], ".config");
        assert_eq!(val["matches"][0]["display"], "~/.config");
        assert_eq!(val["matches"][0]["git"], true);
        assert_eq!(val["matches"][0]["workspace_id"], 9);
    }
}
