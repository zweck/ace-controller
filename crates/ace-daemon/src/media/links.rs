//! On-demand file links. Keep documents out of /api/media and never serve a
//! linked file as active content on the ACE origin.
use super::{SENSITIVE_DIRS, detect_media_mime, encode_base64, home_dir, percent_decode};
use crate::chats::{App, Error, bad, err, internal};
use ace_core::ace_home;
use axum::{Json, extract::Path as RoutePath, http::StatusCode};
use rustix::fs::{Mode, OFlags, open, openat};
use serde::Deserialize;
use serde_json::{Value, json};
use std::ffi::OsStr;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use uuid::Uuid;

const LIMIT: u64 = 2 * 1024 * 1024 * 1024;
const PREVIEW: u64 = 256 * 1024;
const PDF_PREVIEW_LIMIT: u64 = 64 * 1024 * 1024;
const PDF_RENDER_MAX_BYTES: usize = 2 * 1024 * 1024;
const PDF_TEXT_MAX_BYTES: usize = 128 * 1024;
const PDF_INFO_MAX_BYTES: usize = 64 * 1024;
const PDF_TOOL_TIMEOUT: Duration = Duration::from_secs(12);
const HTML_ASSET_MAX_BYTES: u64 = 4 * 1024 * 1024;
const HTML_ASSET_SNIFF_BYTES: usize = 2048;
const SANDBOX_ROOT: &str = "/mnt/data/";
// Non-final chunks must encode without base64 padding for the Android picker.
const CHUNK: u64 = 384 * 1024;
const DOCUMENT_TYPES: &[&str] = &[
    // Documents, notes & e-books
    "txt",
    "text",
    "md",
    "markdown",
    "mdown",
    "mdx",
    "rst",
    "adoc",
    "org",
    "tex",
    "bib",
    "rtf",
    "pdf",
    "docx",
    "xlsx",
    "pptx",
    "odt",
    "ods",
    "odp",
    "epub",
    // Web, markup & vector graphics
    "html",
    "htm",
    "xhtml",
    "css",
    "scss",
    "sass",
    "less",
    "svg",
    "xml",
    "xsl",
    "xsd",
    "rss",
    "atom",
    "plist",
    "kml",
    "gpx",
    "mml",
    "mathml",
    // Structured data, tables, notebooks & non-secret config formats
    "json",
    "jsonc",
    "jsonl",
    "ndjson",
    "geojson",
    "yaml",
    "yml",
    "toml",
    "ini",
    "cfg",
    "conf",
    "csv",
    "tsv",
    "psv",
    "ics",
    "vcf",
    "ipynb",
    // Code, scripts, queries, diffs, logs & captions
    "rs",
    "py",
    "pyi",
    "js",
    "mjs",
    "cjs",
    "ts",
    "mts",
    "cts",
    "tsx",
    "jsx",
    "java",
    "kt",
    "kts",
    "scala",
    "groovy",
    "gradle",
    "swift",
    "m",
    "mm",
    "c",
    "h",
    "cc",
    "cpp",
    "cxx",
    "hpp",
    "hh",
    "cs",
    "fs",
    "go",
    "rb",
    "php",
    "pl",
    "pm",
    "lua",
    "r",
    "jl",
    "zig",
    "nim",
    "dart",
    "ex",
    "exs",
    "erl",
    "hs",
    "ml",
    "mli",
    "clj",
    "cljs",
    "lisp",
    "scm",
    "elm",
    "v",
    "sv",
    "vhd",
    "asm",
    "s",
    "wat",
    "vue",
    "svelte",
    "astro",
    "sql",
    "graphql",
    "gql",
    "proto",
    "thrift",
    "avsc",
    "sh",
    "bash",
    "zsh",
    "fish",
    "ps1",
    "bat",
    "cmd",
    "awk",
    "sed",
    "nix",
    "tf",
    "hcl",
    "cmake",
    "mk",
    "dockerfile",
    "makefile",
    "diff",
    "patch",
    "log",
    "out",
    "err",
    "srt",
    "vtt",
    "lrc",
    "sha256",
    "sha512",
    "md5",
    "sum",
    "lock",
    "mmd",
    "mermaid",
    "dot",
    "gv",
    // Archives & packages
    "zip",
    "jar",
    "war",
    "whl",
    "xpi",
    "crx",
    "apk",
    "aab",
    "ipa",
    "gz",
    "gzip",
    "tgz",
    "tar",
    "bz2",
    "xz",
    "zst",
    // Fonts & 3D geometry
    "ttf",
    "otf",
    "woff",
    "woff2",
    "stl",
    "obj",
    "ply",
];

const NAMED_DOCUMENT_FILES: &[&str] = &[
    "readme",
    "license",
    "copying",
    "changelog",
    "changes",
    "history",
    "authors",
    "contributors",
    "notice",
    "version",
    "makefile",
    "gnumakefile",
    "dockerfile",
    "containerfile",
    "justfile",
    "procfile",
    "vagrantfile",
    "gemfile",
    "rakefile",
    "brewfile",
    "podfile",
    "cartfile",
    "fastfile",
    "appfile",
    "codeowners",
    "owners",
    "sha256sums",
    "sha512sums",
    "md5sums",
    "b2sums",
    "checksums",
];

const EXTRA_BLOCKED_DIRS: &[&str] = &["Keychains"];

#[derive(Clone, Copy, Debug)]
struct RootPolicy {
    allow_dot_dirs: &'static [&'static str],
    blocked_top_dirs: &'static [&'static str],
    blocked_extensions: &'static [&'static str],
    require_same_uid: bool,
    is_workspace: bool,
    is_ace_safe_subdir: bool,
}

const UPLOADS_POLICY: RootPolicy = RootPolicy {
    allow_dot_dirs: &[],
    blocked_top_dirs: &[],
    blocked_extensions: &[],
    require_same_uid: false,
    is_workspace: false,
    is_ace_safe_subdir: true,
};

const WORKSPACE_POLICY: RootPolicy = RootPolicy {
    allow_dot_dirs: &[".github"],
    blocked_top_dirs: &[],
    blocked_extensions: &[],
    require_same_uid: false,
    is_workspace: true,
    is_ace_safe_subdir: false,
};

const ACE_SAFE_SUBDIR_POLICY: RootPolicy = RootPolicy {
    allow_dot_dirs: &[".github"],
    blocked_top_dirs: &[],
    blocked_extensions: &[],
    require_same_uid: false,
    is_workspace: false,
    is_ace_safe_subdir: true,
};

const ACE_DATA_POLICY: RootPolicy = RootPolicy {
    allow_dot_dirs: &[],
    blocked_top_dirs: &[],
    blocked_extensions: &["lock"],
    require_same_uid: false,
    is_workspace: false,
    is_ace_safe_subdir: false,
};

const BRAIN_POLICY: RootPolicy = RootPolicy {
    allow_dot_dirs: &[".system_generated"],
    blocked_top_dirs: &[],
    blocked_extensions: &["lock"],
    require_same_uid: false,
    is_workspace: false,
    is_ace_safe_subdir: false,
};

const TEMP_POLICY: RootPolicy = RootPolicy {
    allow_dot_dirs: &[],
    blocked_top_dirs: &[],
    blocked_extensions: &["lock"],
    require_same_uid: true,
    is_workspace: false,
    is_ace_safe_subdir: false,
};

const HOME_POLICY: RootPolicy = RootPolicy {
    allow_dot_dirs: &[],
    blocked_top_dirs: &["Library"],
    blocked_extensions: &[],
    require_same_uid: false,
    is_workspace: false,
    is_ace_safe_subdir: false,
};

#[derive(Clone, Debug)]
struct AllowedRoot {
    raw: PathBuf,
    canonical: PathBuf,
    policy: RootPolicy,
}

impl AllowedRoot {
    fn new(path: &Path, policy: RootPolicy) -> Self {
        let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        Self {
            raw: path.to_path_buf(),
            canonical,
            policy,
        }
    }
}

#[derive(Clone, Debug)]
struct LinkScope {
    workspace: PathBuf,
    ace_home_raw: Option<PathBuf>,
    ace_home_canon: Option<PathBuf>,
    home: Option<PathBuf>,
    upload_only: bool,
    roots: Vec<AllowedRoot>,
}

impl LinkScope {
    fn new(
        workspace: &Path,
        ace_dir: Option<&Path>,
        home: Option<&Path>,
        upload_only: bool,
    ) -> Self {
        Self {
            workspace: workspace.to_path_buf(),
            ace_home_raw: ace_dir.map(Path::to_path_buf),
            ace_home_canon: ace_dir.and_then(|p| p.canonicalize().ok()),
            home: home.map(Path::to_path_buf),
            upload_only,
            roots: Vec::new(),
        }
    }

    fn push_root(&mut self, root: AllowedRoot) {
        if !self
            .roots
            .iter()
            .any(|existing| existing.canonical == root.canonical && existing.raw == root.raw)
        {
            self.roots.push(root);
        }
    }

    fn push_existing_dir(&mut self, path: &Path, policy: RootPolicy) {
        if path.is_dir() {
            self.push_root(AllowedRoot::new(path, policy));
        }
    }

    fn for_message(
        state: &App,
        chat: Uuid,
        message_id: i64,
        href: String,
    ) -> Result<(Self, String), Error> {
        let (workspace, body, upload_only) = state
            .store
            .link_context(chat, message_id)
            .map_err(internal)?
            .ok_or_else(forbidden)?;
        // Authorize the original Markdown destination, including its scheme.
        if !linked(&body, &href) {
            return Err(forbidden());
        }
        let ace_dir = ace_home();
        if let Some((scheme, path)) = href.split_once(':')
            && scheme.eq_ignore_ascii_case("sandbox")
        {
            if upload_only || !path.starts_with(SANDBOX_ROOT) {
                return Err(forbidden());
            }
            return Ok((
                Self::sandbox(Path::new(SANDBOX_ROOT), &ace_dir),
                path.to_owned(),
            ));
        }
        let home = home_dir();
        let mut extra_workspaces = Vec::new();
        if !upload_only {
            for w in state.store.workspaces().map_err(internal)? {
                extra_workspaces.push(PathBuf::from(&w.path));
                if w.root != w.path {
                    extra_workspaces.push(PathBuf::from(&w.root));
                }
            }
            extra_workspaces.push(PathBuf::from(&state.default_workspace));
        }
        let xdg_data_home = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute());
        let mut temp_dirs = vec![PathBuf::from("/tmp")];
        let env_tmp = std::env::temp_dir();
        if !temp_dirs.contains(&env_tmp) {
            temp_dirs.push(env_tmp);
        }
        let scope = Self::build(
            Path::new(&workspace),
            &crate::uploads::uploads_root(),
            upload_only,
            Some(&ace_dir),
            home.as_deref(),
            xdg_data_home.as_deref(),
            &extra_workspaces,
            &temp_dirs,
        );
        Ok((scope, href))
    }

    // Keep generated files and their HTML assets in a separate scope.
    // Walk even the root with NOFOLLOW, just like the rest of the path.
    fn sandbox(root: &Path, ace_dir: &Path) -> Self {
        let mut scope = Self::new(root, Some(ace_dir), None, false);
        scope.push_root(AllowedRoot {
            raw: root.to_path_buf(),
            canonical: root.to_path_buf(),
            policy: TEMP_POLICY,
        });
        scope
    }

    #[allow(clippy::too_many_arguments)]
    fn build(
        workspace: &Path,
        uploads: &Path,
        upload_only: bool,
        ace_dir: Option<&Path>,
        home: Option<&Path>,
        xdg_data_home: Option<&Path>,
        extra_workspaces: &[PathBuf],
        temp_dirs: &[PathBuf],
    ) -> Self {
        let mut scope = Self::new(workspace, ace_dir, home, upload_only);
        scope.push_root(AllowedRoot::new(uploads, UPLOADS_POLICY));
        if upload_only {
            return scope;
        }
        scope.push_root(AllowedRoot::new(workspace, WORKSPACE_POLICY));
        for ws in extra_workspaces {
            scope.push_existing_dir(ws, WORKSPACE_POLICY);
        }
        if let Some(ace) = ace_dir {
            for safe_sub in ["scratch", "worktrees"] {
                scope.push_existing_dir(&ace.join(safe_sub), ACE_SAFE_SUBDIR_POLICY);
            }
        }
        if let Some(xdg) = xdg_data_home {
            scope.push_existing_dir(&xdg.join("ace-controller"), ACE_DATA_POLICY);
        }
        if let Some(h) = home {
            scope.push_existing_dir(&h.join(".local/share/ace-controller"), ACE_DATA_POLICY);
            scope.push_existing_dir(
                &h.join("Library/Application Support/ace-controller"),
                ACE_DATA_POLICY,
            );
            scope.push_existing_dir(&h.join(".gemini/antigravity-cli/brain"), BRAIN_POLICY);
            for safe_agent_dir in [
                ".gemini/antigravity-cli/builtin/skills",
                ".gemini/config/skills",
                ".agents/skills",
                ".claude/plans",
            ] {
                scope.push_existing_dir(&h.join(safe_agent_dir), ACE_DATA_POLICY);
            }
        }
        for tmp in temp_dirs {
            scope.push_existing_dir(tmp, TEMP_POLICY);
        }
        if let Some(h) = home {
            scope.push_existing_dir(h, HOME_POLICY);
        }
        scope
    }
}

fn is_allowed_document(name: &str, extension: &str) -> bool {
    if !extension.is_empty() {
        DOCUMENT_TYPES.contains(&extension)
    } else {
        NAMED_DOCUMENT_FILES.contains(&name.to_ascii_lowercase().as_str())
    }
}

fn default_pdf_page() -> u32 {
    1
}

#[derive(Deserialize)]
pub(super) struct PdfPageRequest {
    message_id: i64,
    href: String,
    #[serde(default = "default_pdf_page")]
    page: u32,
    #[serde(default)]
    text_only: bool,
}

#[derive(Deserialize)]
pub(super) struct HtmlAssetRequest {
    message_id: i64,
    href: String,
    asset: String,
}

#[derive(Deserialize)]
pub(super) struct Link {
    message_id: i64,
    href: String,
    #[serde(default)]
    offset: u64,
    #[serde(default)]
    inspect: bool,
}

pub(super) async fn read(
    state: App,
    RoutePath(chat): RoutePath<Uuid>,
    Json(link): Json<Link>,
) -> Result<Json<Value>, Error> {
    if link.href.is_empty() || link.href.len() > 2048 || link.offset > LIMIT {
        return Err(bad("Invalid file link"));
    }
    let (scope, href) = LinkScope::for_message(&state, chat, link.message_id, link.href)?;
    tokio::task::spawn_blocking(move || chunk_in_scope(&scope, &href, link.offset, link.inspect))
        .await
        .map_err(internal)?
}

pub(super) async fn pdf_page(
    state: App,
    RoutePath(chat): RoutePath<Uuid>,
    Json(req): Json<PdfPageRequest>,
) -> Result<Json<Value>, Error> {
    if req.href.is_empty() || req.href.len() > 2048 || req.page == 0 || req.page > 10_000 {
        return Err(bad("Invalid PDF preview request"));
    }
    let (scope, href) = LinkScope::for_message(&state, chat, req.message_id, req.href)?;
    tokio::task::spawn_blocking(move || {
        render_pdf_page_in_scope(&scope, &href, req.page, req.text_only)
    })
    .await
    .map_err(internal)?
}

pub(super) async fn html_asset(
    state: App,
    RoutePath(chat): RoutePath<Uuid>,
    Json(req): Json<HtmlAssetRequest>,
) -> Result<Json<Value>, Error> {
    if req.href.is_empty()
        || req.href.len() > 2048
        || req.asset.trim().is_empty()
        || req.asset.len() > 2048
        || req.asset.contains('\0')
    {
        return Err(bad("Invalid HTML asset request"));
    }
    let (scope, href) = LinkScope::for_message(&state, chat, req.message_id, req.href)?;
    tokio::task::spawn_blocking(move || load_html_asset_in_scope(&scope, &href, &req.asset))
        .await
        .map_err(internal)?
}

fn forbidden() -> Error {
    err(
        StatusCode::FORBIDDEN,
        "This file link can’t be opened. Only safe local files linked in this message can be opened.",
    )
}

fn linked(body: &str, href: &str) -> bool {
    // Markdown-it escapes spaces and non-ASCII characters in destinations.
    [href, &percent_decode(href)].into_iter().any(|url| {
        fn destination<'a>(s: &'a str, url: &str) -> Option<&'a str> {
            let s = s.trim_start();
            if let Some(s) = s.strip_prefix('<') {
                s.strip_prefix(url).and_then(|s| s.strip_prefix('>'))
            } else {
                s.strip_prefix(url)
            }
        }
        let title = |s: &str| s.starts_with(" \"") || s.starts_with(" '");
        body.split("](")
            .skip(1)
            .any(|s| destination(s, url).is_some_and(|r| r.starts_with(')') || title(r)))
            || body.lines().any(|line| {
                line.trim_start()
                    .strip_prefix('[')
                    .and_then(|s| s.split_once("]:"))
                    .and_then(|(_, s)| destination(s, url))
                    .is_some_and(|r| r.trim().is_empty() || title(r))
            })
    })
}

struct VerifiedFile {
    file: File,
    name: String,
    extension: String,
    size: u64,
    revision: String,
    canonical_path: PathBuf,
    root_canonical: PathBuf,
    media_mime: Option<&'static str>,
}

fn file_revision(m: &std::fs::Metadata) -> String {
    format!(
        "{}:{}:{}:{}:{}:{}:{}",
        m.dev(),
        m.ino(),
        m.len(),
        m.mtime(),
        m.mtime_nsec(),
        m.ctime(),
        m.ctime_nsec()
    )
}

fn strip_file_scheme(raw: &str) -> &str {
    for scheme in ["file://localhost", "file://"] {
        if let Some((prefix, tail)) = raw.split_at_checked(scheme.len())
            && prefix.eq_ignore_ascii_case(scheme)
            && tail.starts_with('/')
        {
            return tail;
        }
    }
    raw
}

fn match_root<'a>(path: &'a Path, roots: &'a [AllowedRoot]) -> Option<(&'a AllowedRoot, &'a Path)> {
    let mut best: Option<(&AllowedRoot, &Path, usize)> = None;
    for root in roots {
        let rel = path
            .strip_prefix(&root.raw)
            .ok()
            .or_else(|| path.strip_prefix(&root.canonical).ok());
        if let Some(rel) = rel {
            let rel_len = rel.components().count();
            if rel_len > 0 && best.is_none_or(|(_, _, best_len)| rel_len < best_len) {
                best = Some((root, rel, rel_len));
            }
        }
    }
    best.map(|(root, rel, _)| (root, rel))
}

fn is_sensitive_dir(name: &str) -> bool {
    SENSITIVE_DIRS.contains(&name) || EXTRA_BLOCKED_DIRS.contains(&name)
}

fn open_verified_file(scope: &LinkScope, href: &str) -> Result<VerifiedFile, Error> {
    let raw = strip_file_scheme(href.split(['?', '#']).next().unwrap_or_default());
    let decoded = percent_decode(raw);
    if decoded.starts_with("//")
        || decoded.contains([':', '\\'])
        || decoded.chars().any(char::is_control)
    {
        return Err(forbidden());
    }
    let path = if let Some(tail) = decoded.strip_prefix("~/") {
        scope.home.as_deref().ok_or_else(forbidden)?.join(tail)
    } else {
        scope.workspace.join(&decoded)
    };
    open_verified_path(scope, &path, false)
}

fn open_verified_path(
    scope: &LinkScope,
    path: &Path,
    image_only: bool,
) -> Result<VerifiedFile, Error> {
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(forbidden());
    }
    let (matched, relative) = match_root(path, &scope.roots).ok_or_else(forbidden)?;
    if !matched.policy.is_ace_safe_subdir && !matched.policy.is_workspace {
        let in_ace_home = scope
            .ace_home_raw
            .as_deref()
            .is_some_and(|a| path.starts_with(a))
            || scope
                .ace_home_canon
                .as_deref()
                .is_some_and(|a| path.starts_with(a));
        if in_ace_home {
            return Err(forbidden());
        }
    }
    let mut parts: Vec<&OsStr> = Vec::new();
    for part in relative.components() {
        let Component::Normal(n) = part else {
            return Err(forbidden());
        };
        parts.push(n);
    }
    if parts.is_empty() {
        return Err(forbidden());
    }
    let name = relative
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(forbidden)?
        .to_string();
    let extension = relative
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if !extension.is_empty()
        && matched
            .policy
            .blocked_extensions
            .contains(&extension.as_str())
    {
        return Err(forbidden());
    }
    for (idx, part) in parts.iter().enumerate() {
        let is_last = idx + 1 == parts.len();
        let s = part.to_str().ok_or_else(forbidden)?;
        if is_sensitive_dir(s) {
            return Err(forbidden());
        }
        if idx == 0 && matched.policy.blocked_top_dirs.contains(&s) {
            return Err(forbidden());
        }
        if s.starts_with('.') && (is_last || !matched.policy.allow_dot_dirs.contains(&s)) {
            return Err(forbidden());
        }
    }
    // Walk from the canonicalized root one component at a time. A swapped symlink
    // must never redirect the read after checking the path.
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
    let missing = |_| {
        err(
            StatusCode::NOT_FOUND,
            "File missing or unavailable. Check the path on the computer.",
        )
    };
    let root = matched.canonical.as_path();
    if !root.is_absolute() {
        return Err(forbidden());
    }
    let directory = flags | OFlags::DIRECTORY;
    let mut fd = open("/", directory, Mode::empty()).map_err(missing)?;
    for part in root.components().skip(1) {
        let Component::Normal(n) = part else {
            return Err(forbidden());
        };
        if n.to_str().is_some_and(is_sensitive_dir) {
            return Err(forbidden());
        }
        fd = openat(&fd, n, directory, Mode::empty()).map_err(missing)?;
    }
    for (idx, part) in parts.iter().enumerate() {
        let step_flags = if idx + 1 == parts.len() {
            flags
        } else {
            directory
        };
        fd = openat(&fd, *part, step_flags, Mode::empty()).map_err(missing)?;
    }
    let mut file = File::from(fd);
    let meta = file.metadata().map_err(internal)?;
    if !meta.is_file() || meta.nlink() != 1 {
        return Err(forbidden());
    }
    if matched.policy.require_same_uid && meta.uid() != unsafe { libc::geteuid() } {
        return Err(forbidden());
    }
    let size = meta.len();
    if image_only {
        if size == 0 {
            return Err(bad("Image file is empty"));
        }
        if size > HTML_ASSET_MAX_BYTES {
            return Err(err(
                StatusCode::PAYLOAD_TOO_LARGE,
                "Image exceeds the 4 MiB HTML preview limit",
            ));
        }
    } else if size > LIMIT {
        return Err(err(
            StatusCode::PAYLOAD_TOO_LARGE,
            "File exceeds the 2 GiB download limit",
        ));
    }
    // Media can exceed the inline preview limit. Still require the same
    // extension and file signature, inside the narrower chat link scope.
    let media_mime = if image_only {
        let mut head = [0u8; HTML_ASSET_SNIFF_BYTES];
        let n = file.read(&mut head).map_err(internal)?;
        let Some(mime) =
            detect_media_mime(relative, &head[..n]).filter(|m| m.starts_with("image/"))
        else {
            return Err(err(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "Asset is not a supported image format",
            ));
        };
        Some(mime)
    } else if !is_allowed_document(&name, &extension) {
        let mut head = [0; 512];
        let n = file.read(&mut head).map_err(internal)?;
        let Some(mime) = detect_media_mime(relative, &head[..n]) else {
            return Err(err(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "ACE can’t open this file type. You can copy its path.",
            ));
        };
        Some(mime)
    } else {
        None
    };
    let revision = file_revision(&meta);
    Ok(VerifiedFile {
        file,
        name,
        extension,
        size,
        revision,
        canonical_path: root.join(relative),
        root_canonical: root.to_path_buf(),
        media_mime,
    })
}

fn normalize_lexical(path: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    let mut depth: usize = 0;
    for comp in path.components() {
        match comp {
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::Normal(part) => {
                out.push(part);
                depth += 1;
            }
            Component::ParentDir => {
                if depth == 0 {
                    return None;
                }
                out.pop();
                depth -= 1;
            }
            Component::Prefix(_) => return None,
        }
    }
    Some(out)
}

fn extract_api_media_path(raw: &str) -> Option<String> {
    let query = raw.strip_prefix("/api/media?")?;
    let query = query.split('#').next().unwrap_or(query);
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && k == "path"
            && !v.is_empty()
        {
            return Some(percent_decode(v));
        }
    }
    None
}

fn html_asset_candidates(
    scope: &LinkScope,
    parent_dir: &Path,
    parent_root: &Path,
    raw_asset: &str,
) -> Result<Vec<PathBuf>, Error> {
    let trimmed = raw_asset.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return Err(forbidden());
    }
    let unwrapped = extract_api_media_path(trimmed);
    let candidate_raw = unwrapped.as_deref().unwrap_or(trimmed);
    let without_query = candidate_raw.split(['?', '#']).next().unwrap_or_default();
    let stripped = strip_file_scheme(without_query);
    let decoded = percent_decode(stripped);
    if decoded.is_empty()
        || decoded.starts_with("//")
        || decoded.contains([':', '\\'])
        || decoded.chars().any(char::is_control)
    {
        return Err(forbidden());
    }

    let mut out = Vec::new();
    if let Some(tail) = decoded.strip_prefix("~/") {
        if scope.upload_only {
            return Err(forbidden());
        }
        let home = scope.home.as_deref().ok_or_else(forbidden)?;
        let norm = normalize_lexical(&home.join(tail)).ok_or_else(forbidden)?;
        out.push(norm);
        return Ok(out);
    }

    if decoded.starts_with('/') {
        let abs = normalize_lexical(Path::new(&decoded)).ok_or_else(forbidden)?;
        if scope.upload_only {
            let Some((matched, rel)) = match_root(&abs, &scope.roots) else {
                return Err(forbidden());
            };
            let canonical_abs = matched.canonical.join(rel);
            if canonical_abs.starts_with(parent_dir) {
                out.push(canonical_abs);
            } else {
                return Err(forbidden());
            }
        } else if match_root(&abs, &scope.roots).is_some() {
            out.push(abs);
        } else {
            // Site-root-relative web paths like "/images/logo.png" resolve inside
            // the HTML file's matched root (and optional "public/" subdir).
            let rel = decoded.trim_start_matches('/');
            if !rel.is_empty() {
                if let Some(direct) = normalize_lexical(&parent_root.join(rel))
                    && direct.starts_with(parent_root)
                {
                    out.push(direct);
                }
                if let Some(pub_path) = normalize_lexical(&parent_root.join("public").join(rel))
                    && pub_path.starts_with(parent_root)
                {
                    out.push(pub_path);
                }
            }
        }
        if out.is_empty() {
            return Err(forbidden());
        }
        return Ok(out);
    }

    let rel = normalize_lexical(&parent_dir.join(&decoded)).ok_or_else(forbidden)?;
    if scope.upload_only {
        if !rel.starts_with(parent_dir) {
            return Err(forbidden());
        }
    } else if !rel.starts_with(parent_root) {
        return Err(forbidden());
    }
    out.push(rel);
    Ok(out)
}

fn load_html_asset_in_scope(
    scope: &LinkScope,
    href: &str,
    asset: &str,
) -> Result<Json<Value>, Error> {
    let parent = open_verified_file(scope, href)?;
    if !matches!(parent.extension.as_str(), "html" | "htm" | "xhtml") {
        return Err(bad("Asset previews are only available for HTML files"));
    }
    let parent_dir = parent.canonical_path.parent().ok_or_else(forbidden)?;
    let candidates = html_asset_candidates(scope, parent_dir, &parent.root_canonical, asset)?;
    let mut last_err = None;
    for candidate in candidates {
        match open_verified_path(scope, &candidate, true) {
            Ok(VerifiedFile {
                mut file,
                name,
                size,
                revision: before,
                media_mime,
                ..
            }) => {
                let mime = media_mime.ok_or_else(|| {
                    err(
                        StatusCode::UNSUPPORTED_MEDIA_TYPE,
                        "Asset is not a supported image format",
                    )
                })?;
                let mut bytes = vec![0u8; size as usize];
                file.seek(SeekFrom::Start(0)).map_err(internal)?;
                if file.read_exact(&mut bytes).is_err()
                    || file_revision(&file.metadata().map_err(internal)?) != before
                {
                    return Err(bad("Image changed or could not be read. Reopen the link."));
                }
                return Ok(Json(json!({
                    "mime": mime,
                    "name": name,
                    "size": bytes.len(),
                    "data": encode_base64(&bytes),
                })));
            }
            Err(e) if e.0 == StatusCode::NOT_FOUND => {
                last_err = Some(e);
            }
            Err(e) => return Err(e),
        }
    }
    Err(last_err.unwrap_or_else(|| err(StatusCode::NOT_FOUND, "Image asset not found")))
}

fn chunk_in_scope(
    scope: &LinkScope,
    href: &str,
    offset: u64,
    inspect: bool,
) -> Result<Json<Value>, Error> {
    let VerifiedFile {
        mut file,
        name,
        size,
        revision: before,
        ..
    } = open_verified_file(scope, href)?;
    if offset > size {
        return Err(bad("File changed. Reopen the link."));
    }
    // A tap on a large link should only fetch its size and revision.
    let len = if inspect && size > PREVIEW {
        0
    } else {
        (size - offset).min(CHUNK)
    };
    let mut bytes = vec![0; len as usize];
    file.seek(SeekFrom::Start(offset)).map_err(internal)?;
    if file.read_exact(&mut bytes).is_err()
        || file_revision(&file.metadata().map_err(internal)?) != before
    {
        return Err(bad("File changed or could not be read. Reopen the link."));
    }
    Ok(Json(json!({
        "name": name, "size": size, "offset": offset, "data": encode_base64(&bytes),
        "revision": before
    })))
}

enum CmdOutcome {
    Missing,
    Ok(Vec<u8>),
    Failed(String),
}

fn run_stdin_tool(
    program: &str,
    args: &[&str],
    file: &mut File,
    max_stdout: usize,
) -> Result<CmdOutcome, Error> {
    file.seek(SeekFrom::Start(0)).map_err(internal)?;
    let stdin_fd = file.try_clone().map_err(internal)?;
    let mut child = match Command::new(program)
        .args(args)
        .stdin(Stdio::from(stdin_fd))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(CmdOutcome::Missing),
        Err(e) => return Ok(CmdOutcome::Failed(e.to_string())),
    };

    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| internal("missing stdout"))?;
    let mut stderr = child
        .stderr
        .take()
        .ok_or_else(|| internal("missing stderr"))?;
    let out_reader = std::thread::spawn(move || -> std::io::Result<(Vec<u8>, bool)> {
        let mut buf = Vec::new();
        let mut limited = (&mut stdout).take((max_stdout as u64).saturating_add(1));
        limited.read_to_end(&mut buf)?;
        let truncated = buf.len() > max_stdout;
        if truncated {
            buf.truncate(max_stdout);
        }
        Ok((buf, truncated))
    });
    let err_reader = std::thread::spawn(move || -> String {
        let mut buf = Vec::new();
        let _ = (&mut stderr).take(4096).read_to_end(&mut buf);
        String::from_utf8_lossy(&buf).trim().to_string()
    });

    let deadline = Instant::now() + PDF_TOOL_TIMEOUT;
    let status = loop {
        match child.try_wait().map_err(internal)? {
            Some(status) => break status,
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = out_reader.join();
                let _ = err_reader.join();
                return Ok(CmdOutcome::Failed("PDF preview timed out".into()));
            }
            None => std::thread::sleep(Duration::from_millis(15)),
        }
    };

    let (out, truncated) = out_reader
        .join()
        .map_err(|_| internal("PDF output worker panicked"))?
        .map_err(internal)?;
    let err_text = err_reader.join().unwrap_or_default();
    if !status.success() {
        return Ok(CmdOutcome::Failed(if err_text.is_empty() {
            format!("{program} exited with status {status}")
        } else {
            err_text
        }));
    }
    if truncated {
        return Ok(CmdOutcome::Failed(
            "PDF preview output exceeded size limit".into(),
        ));
    }
    Ok(CmdOutcome::Ok(out))
}

fn parse_pdfinfo(raw: &str) -> (Option<u32>, Option<String>, Option<String>) {
    let mut pages = None;
    let mut title = None;
    let mut author = None;
    for line in raw.lines() {
        if let Some((key, val)) = line.split_once(':') {
            let val = val.trim();
            if val.is_empty() {
                continue;
            }
            match key.trim() {
                "Pages" => {
                    if let Ok(n) = val.parse::<u32>()
                        && n > 0
                    {
                        pages = Some(n);
                    }
                }
                "Title" => title = Some(val.chars().take(200).collect()),
                "Author" => author = Some(val.chars().take(120).collect()),
                _ => {}
            }
        }
    }
    (pages, title, author)
}

fn render_pdf_page_in_scope(
    scope: &LinkScope,
    href: &str,
    requested_page: u32,
    text_only: bool,
) -> Result<Json<Value>, Error> {
    let VerifiedFile {
        mut file,
        name,
        extension,
        size,
        revision: before,
        ..
    } = open_verified_file(scope, href)?;
    if extension != "pdf" {
        return Err(bad("File is not a PDF"));
    }
    if size == 0 {
        return Err(bad("PDF file is empty"));
    }
    if size > PDF_PREVIEW_LIMIT {
        return Err(err(
            StatusCode::PAYLOAD_TOO_LARGE,
            "PDF exceeds the 64 MiB preview limit. You can still save the file.",
        ));
    }
    let mut head = [0u8; 1024];
    file.seek(SeekFrom::Start(0)).map_err(internal)?;
    let n = file.read(&mut head).map_err(internal)?;
    if !head[..n].windows(5).any(|w| w == b"%PDF-") {
        return Err(err(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "File does not appear to be a valid PDF",
        ));
    }

    let (pages, title, author) =
        match run_stdin_tool("pdfinfo", &["-"], &mut file, PDF_INFO_MAX_BYTES)? {
            CmdOutcome::Ok(bytes) => parse_pdfinfo(&String::from_utf8_lossy(&bytes)),
            CmdOutcome::Missing => (None, None, None),
            CmdOutcome::Failed(_) => (None, None, None),
        };
    let page = pages.map_or(requested_page, |total| requested_page.min(total).max(1));
    let page_str = page.to_string();

    if text_only {
        let text = match run_stdin_tool(
            "pdftotext",
            &["-f", &page_str, "-l", &page_str, "-", "-"],
            &mut file,
            PDF_TEXT_MAX_BYTES,
        )? {
            CmdOutcome::Missing => {
                return Ok(Json(json!({
                    "supported": false,
                    "name": name,
                    "size": size,
                    "revision": before,
                    "page": page,
                    "pages": pages,
                    "title": title,
                    "author": author,
                })));
            }
            CmdOutcome::Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            CmdOutcome::Failed(msg) => {
                return Err(err(StatusCode::UNPROCESSABLE_ENTITY, msg));
            }
        };
        if file_revision(&file.metadata().map_err(internal)?) != before {
            return Err(bad("File changed. Reopen the link."));
        }
        return Ok(Json(json!({
            "supported": true,
            "name": name,
            "size": size,
            "revision": before,
            "page": page,
            "pages": pages.unwrap_or(page),
            "title": title,
            "author": author,
            "text": text,
        })));
    }

    let image = match run_stdin_tool(
        "pdftoppm",
        &[
            "-r",
            "140",
            "-scale-to",
            "1440",
            "-jpeg",
            "-jpegopt",
            "quality=85",
            "-f",
            &page_str,
            "-l",
            &page_str,
            "-singlefile",
            "-",
        ],
        &mut file,
        PDF_RENDER_MAX_BYTES,
    )? {
        CmdOutcome::Missing => {
            return Ok(Json(json!({
                "supported": false,
                "name": name,
                "size": size,
                "revision": before,
                "page": page,
                "pages": pages,
                "title": title,
                "author": author,
            })));
        }
        CmdOutcome::Ok(bytes) if bytes.len() >= 3 && bytes.starts_with(b"\xff\xd8\xff") => bytes,
        CmdOutcome::Ok(_) => {
            return Err(err(
                StatusCode::UNPROCESSABLE_ENTITY,
                "Could not render PDF page.",
            ));
        }
        CmdOutcome::Failed(msg) => {
            return Err(err(StatusCode::UNPROCESSABLE_ENTITY, msg));
        }
    };
    if file_revision(&file.metadata().map_err(internal)?) != before {
        return Err(bad("File changed. Reopen the link."));
    }
    Ok(Json(json!({
        "supported": true,
        "name": name,
        "size": size,
        "revision": before,
        "page": page,
        "pages": pages.unwrap_or(page),
        "title": title,
        "author": author,
        "mime": "image/jpeg",
        "data": encode_base64(&image),
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    fn chunk(
        workspace: &Path,
        uploads: &Path,
        upload_only: bool,
        href: &str,
        offset: u64,
        inspect: bool,
    ) -> Result<Json<Value>, Error> {
        let scope = LinkScope::build(workspace, uploads, upload_only, None, None, None, &[], &[]);
        chunk_in_scope(&scope, href, offset, inspect)
    }

    fn render_pdf_page(
        workspace: &Path,
        uploads: &Path,
        upload_only: bool,
        href: &str,
        requested_page: u32,
        text_only: bool,
    ) -> Result<Json<Value>, Error> {
        let scope = LinkScope::build(workspace, uploads, upload_only, None, None, None, &[], &[]);
        render_pdf_page_in_scope(&scope, href, requested_page, text_only)
    }

    #[test]
    fn requires_a_matching_destination() {
        let body = "[Report](<status report.md>) and [Notes](notes.md \"Yesterday\")";
        assert!(linked(body, "status%20report.md"));
        assert!(linked(body, "notes.md"));
        assert!(!linked(body, "report.md"));
        assert!(!linked(body, "notes"));
        assert!(!linked("just notes.md", "notes.md"));
        assert!(linked("[Read][n]\n\n[n]: notes.md", "notes.md"));
        let body = "[Preview](<sandbox:/mnt/data/3D preview.html>)";
        assert!(linked(body, "sandbox:/mnt/data/3D%20preview.html"));
        assert!(!linked(body, "/mnt/data/3D%20preview.html"));
    }

    #[test]
    fn sandbox_files_and_images_stay_inside_the_output_directory() {
        let base = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("ace-outputs-{}", Uuid::new_v4()));
        let root = base.join("outputs");
        let dir = root.join("model");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("3D preview.html"), b"<img src='photo.png'>").unwrap();
        fs::write(dir.join("photo.png"), b"\x89PNG\r\n\x1a\nabcdefgh").unwrap();
        fs::write(dir.join(".hidden.md"), b"hidden").unwrap();
        fs::write(base.join("other.md"), b"outside").unwrap();
        symlink(base.join("other.md"), dir.join("alias.md")).unwrap();
        symlink(&root, base.join("shortcut")).unwrap();
        let ace_dir = base.join("ace");
        let scope = LinkScope::sandbox(&root, &ace_dir);
        let href = format!("{}/3D%20preview.html#view", dir.display());
        let info = chunk_in_scope(&scope, &href, 0, true).unwrap().0;
        assert_eq!(info["name"], "3D preview.html");
        assert_eq!(info["data"], encode_base64(b"<img src='photo.png'>"));
        let image = load_html_asset_in_scope(&scope, &href, "photo.png")
            .unwrap()
            .0;
        assert_eq!(image["mime"], "image/png");
        assert!(load_html_asset_in_scope(&scope, &href, "../../outside.png").is_err());
        for name in ["alias.md", ".hidden.md", "%2e%2e/%2e%2e/other.md"] {
            let path = format!("{}/{name}", dir.display());
            assert!(chunk_in_scope(&scope, &path, 0, false).is_err(), "{name}");
        }
        let alias = LinkScope::sandbox(&base.join("shortcut"), &ace_dir);
        assert!(chunk_in_scope(&alias, "model/3D%20preview.html", 0, false).is_err());
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn only_regular_visible_files_in_the_right_checkout_or_uploads() {
        let tmp = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("ace-links-{}", Uuid::new_v4()));
        let dir = tmp.join("checkout");
        let uploads = tmp.join("uploads");
        fs::create_dir_all(&dir).unwrap();
        fs::create_dir(&uploads).unwrap();
        fs::write(tmp.join("private.md"), b"outside").unwrap();
        fs::write(dir.join(".secret.md"), b"hidden").unwrap();
        fs::write(dir.join("key.pem"), b"private").unwrap();
        fs::write(uploads.join("file.txt"), b"upload").unwrap();
        fs::write(dir.join("log.md"), b"test").unwrap();
        symlink(&tmp, dir.join("alias")).unwrap();
        symlink(tmp.join("private.md"), dir.join("redirect.md")).unwrap();
        let read = |href| chunk(&dir, &uploads, false, href, 0, false);
        for path in [
            "../private.md",
            "%2e%2e/private.md",
            "alias/private.md",
            "redirect.md",
            ".secret.md",
            "key.pem",
            "file://remote/log.md",
            "https://example.invalid/log.md",
            "/etc/issue.txt",
        ] {
            assert!(read(path).is_err(), "{path}");
        }
        assert_eq!(read("./log.md#L1").unwrap().0["data"], "dGVzdA==");
        assert!(chunk(&dir, &uploads, true, "log.md", 0, false).is_err());
        let url = format!("file://{}/file.txt", uploads.display());
        assert_eq!(
            chunk(&dir, &uploads, true, &url, 0, false).unwrap().0["size"],
            6
        );
        // Uploads root behind a symlinked parent (e.g., macOS /var -> /private/var)
        // must still resolve while rejecting symlinks inside the uploads root.
        let alias_home = tmp.join("alias-home");
        symlink(&tmp, &alias_home).unwrap();
        let aliased_uploads = alias_home.join("uploads");
        let aliased_url = format!("file://{}/file.txt", aliased_uploads.display());
        assert_eq!(
            chunk(&dir, &aliased_uploads, true, &aliased_url, 0, false)
                .unwrap()
                .0["size"],
            6
        );
        symlink(tmp.join("private.md"), uploads.join("escape.txt")).unwrap();
        let escape_url = format!("file://{}/escape.txt", aliased_uploads.display());
        assert!(chunk(&dir, &aliased_uploads, true, &escape_url, 0, false).is_err());
        let file = File::create(dir.join("build.apk")).unwrap();
        file.set_len(CHUNK + 1).unwrap();
        assert_eq!(
            chunk(&dir, &uploads, false, "build.apk", CHUNK, false)
                .unwrap()
                .0["data"],
            "AA=="
        );
        assert!(chunk(&dir, &uploads, false, "build.apk", CHUNK + 2, false).is_err());
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn large_links_are_bounded_and_media_still_requires_a_matching_signature() {
        let dir = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("ace-download-{}", Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        let uploads = dir.join("uploads");
        let read = |name, offset, inspect| chunk(&dir, &uploads, false, name, offset, inspect);
        let file = File::create(dir.join("build.apk")).unwrap();
        file.set_len(LIMIT).unwrap();
        let info = read("build.apk", 0, true).unwrap().0;
        assert_eq!(info["size"], LIMIT);
        assert_eq!(info["data"], "");
        let first = read("build.apk", 0, false).unwrap().0;
        assert_eq!(first["data"].as_str().unwrap().len() as u64, CHUNK / 3 * 4);
        let last = read("build.apk", LIMIT - 1, false).unwrap().0;
        assert_eq!(last["offset"], LIMIT - 1);
        assert_eq!(last["data"], "AA==");
        assert_eq!(first["revision"], last["revision"]);
        file.set_len(LIMIT + 1).unwrap();
        assert_eq!(
            read("build.apk", 0, true).unwrap_err().0,
            StatusCode::PAYLOAD_TOO_LARGE
        );
        fs::write(dir.join("clip.mp4"), b"invalid").unwrap();
        assert_eq!(
            read("clip.mp4", 0, true).unwrap_err().0,
            StatusCode::UNSUPPORTED_MEDIA_TYPE
        );
        fs::write(dir.join("clip.mp4"), b"1234ftypisom").unwrap();
        assert_eq!(read("clip.mp4", 1, false).unwrap().0["size"], 12);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn expanded_document_types_and_named_files_keep_secrets_blocked() {
        let dir = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("ace-types-{}", Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        let uploads = dir.join("uploads");
        for allowed in [
            "config.json",
            "events.jsonl",
            "ci.yaml",
            "Cargo.toml",
            "notebook.ipynb",
            "feed.xml",
            "route.gpx",
            "diagram.svg",
            "book.epub",
            "notes.rtf",
            "model.stl",
            "captions.srt",
            "invite.ics",
            "Makefile",
            "Dockerfile",
            "README",
            "LICENSE",
        ] {
            fs::write(dir.join(allowed), b"sample").unwrap();
            assert!(
                chunk(&dir, &uploads, false, allowed, 0, false).is_ok(),
                "expected {allowed} to be allowed"
            );
        }
        for blocked in [
            "private.pem",
            "tls.key",
            "secrets.env",
            "store.p12",
            "vault.kdbx",
            "id_rsa",
            ".env",
            ".gitignore",
        ] {
            fs::write(dir.join(blocked), b"secret").unwrap();
            assert!(
                chunk(&dir, &uploads, false, blocked, 0, false).is_err(),
                "expected {blocked} to be rejected"
            );
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn pdf_page_endpoint_validates_signature_and_renders() {
        let dir = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("ace-pdf-{}", Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        let uploads = dir.join("uploads");

        fs::write(dir.join("notes.txt"), b"%PDF-1.4 fake").unwrap();
        assert_eq!(
            render_pdf_page(&dir, &uploads, false, "notes.txt", 1, false)
                .unwrap_err()
                .0,
            StatusCode::BAD_REQUEST
        );

        fs::write(dir.join("spoof.pdf"), b"not actually a pdf").unwrap();
        assert_eq!(
            render_pdf_page(&dir, &uploads, false, "spoof.pdf", 1, false)
                .unwrap_err()
                .0,
            StatusCode::UNSUPPORTED_MEDIA_TYPE
        );

        let pdf = b"%PDF-1.4\n\
1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n\
2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj\n\
3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 300 144] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >> endobj\n\
4 0 obj << /Length 44 >> stream\n\
BT /F1 18 Tf 24 72 Td (Hello ACE PDF!) Tj ET\n\
endstream endobj\n\
5 0 obj << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> endobj\n\
xref\n\
0 6\n\
0000000000 65535 f \n\
0000000009 00000 n \n\
0000000058 00000 n \n\
0000000115 00000 n \n\
0000000241 00000 n \n\
0000000335 00000 n \n\
trailer << /Size 6 /Root 1 0 R >>\n\
startxref\n\
405\n\
%%EOF\n";
        fs::write(dir.join("sample.pdf"), pdf).unwrap();

        let rendered = render_pdf_page(&dir, &uploads, false, "sample.pdf", 9, false)
            .unwrap()
            .0;
        assert_eq!(rendered["name"], "sample.pdf");
        if rendered["supported"] == true {
            assert_eq!(rendered["page"], 1);
            assert_eq!(rendered["pages"], 1);
            assert_eq!(rendered["mime"], "image/jpeg");
            assert!(
                rendered["data"]
                    .as_str()
                    .is_some_and(|d| d.starts_with("/9j/"))
            );
            let text_res = render_pdf_page(&dir, &uploads, false, "sample.pdf", 1, true)
                .unwrap()
                .0;
            assert!(
                text_res["text"]
                    .as_str()
                    .unwrap_or("")
                    .contains("Hello ACE PDF!")
            );
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn allows_safe_local_and_agent_roots_while_blocking_secrets() {
        let base = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("ace-scope-{}", Uuid::new_v4()));
        let home = base.join("home");
        let workspace = home.join("Development/ace-controller");
        let other_ws = home.join("Development/other-repo");
        let ace_dir = home.join(".ace");
        let uploads = ace_dir.join("uploads");
        let scratch = ace_dir.join("scratch");
        let worktrees = ace_dir.join("worktrees/app");
        let activate = home.join(".local/share/ace-controller/activate-demo");
        let brain = home.join(".gemini/antigravity-cli/brain/conv-1");
        let brain_steps = brain.join(".system_generated/steps/23");
        let brain_scratch = brain.join("scratch/verify");
        let docs = home.join("Documents");
        let ssh = home.join(".ssh");
        let cfg = home.join(".config/app");
        let lib_keychains = home.join("Library/Keychains");
        let gh_wf = workspace.join(".github/workflows");
        let git_dir = workspace.join(".git");
        let temp_root = base.join("tmp");

        for d in [
            &workspace,
            &other_ws,
            &uploads,
            &scratch,
            &worktrees,
            &activate,
            &brain_steps,
            &brain_scratch,
            &docs,
            &ssh,
            &cfg,
            &lib_keychains,
            &gh_wf,
            &git_dir,
            &temp_root,
        ] {
            fs::create_dir_all(d).unwrap();
        }

        // Allowed files across safe local roots
        let computer_md = activate.join("computer.md");
        fs::write(&computer_md, b"# Host Update\nWaiting").unwrap();
        let computer_log = activate.join("computer.log");
        fs::write(&computer_log, b"INFO waiting").unwrap();
        let manifest = activate.join("manifest.json");
        fs::write(&manifest, b"{\"commit\":\"72eb5c2\"}").unwrap();
        let sums = activate.join("SHA256SUMS");
        fs::write(&sums, b"deadbeef  ace\n").unwrap();
        let brain_plan = brain.join("walkthrough.md");
        fs::write(&brain_plan, b"# Walkthrough").unwrap();
        let brain_out = brain_steps.join("output.txt");
        fs::write(&brain_out, b"225 passed").unwrap();
        let brain_log = brain_scratch.join("storage.log");
        fs::write(&brain_log, b"PASS storage").unwrap();
        let doc_md = docs.join("report.md");
        fs::write(&doc_md, b"# Quarterly Report").unwrap();
        let other_readme = other_ws.join("README.md");
        fs::write(&other_readme, b"# Other Repo").unwrap();
        let scratch_note = scratch.join("notes.md");
        fs::write(&scratch_note, b"# Scratch").unwrap();
        let wt_rs = worktrees.join("main.rs");
        fs::write(&wt_rs, b"fn main() {}").unwrap();
        let ci_yml = gh_wf.join("ci.yml");
        fs::write(&ci_yml, b"name: ci\n").unwrap();
        let tmp_csv = temp_root.join("metrics.csv");
        fs::write(&tmp_csv, b"a,b\n1,2\n").unwrap();
        let upload_txt = uploads.join("uploaded.txt");
        fs::write(&upload_txt, b"hello upload").unwrap();

        // Secrets, locks, dotfiles, and sensitive directories that MUST stay blocked
        let keystore = home.join(".local/share/ace-controller/ace-debug.keystore");
        fs::write(&keystore, b"keystore").unwrap();
        let sched_lock = home.join(".local/share/ace-controller/scheduled-update.lock");
        fs::write(&sched_lock, b"").unwrap();
        let oauth = home.join(".gemini/oauth_creds.json");
        fs::write(&oauth, b"{\"token\":\"secret\"}").unwrap();
        let agy_settings = home.join(".gemini/antigravity-cli/settings.json");
        fs::write(&agy_settings, b"{}").unwrap();
        let brain_hidden = brain.join(".secret.md");
        fs::write(&brain_hidden, b"hidden").unwrap();
        let ace_id = ace_dir.join("internet-identity.json");
        fs::write(&ace_id, b"{\"private\":\"key\"}").unwrap();
        let ace_db = ace_dir.join("ace.db");
        fs::write(&ace_db, b"sqlite").unwrap();
        let ssh_key = ssh.join("id_rsa.txt");
        fs::write(&ssh_key, b"ssh-secret").unwrap();
        let cfg_json = cfg.join("tokens.json");
        fs::write(&cfg_json, b"{}").unwrap();
        let keychain_txt = lib_keychains.join("dump.txt");
        fs::write(&keychain_txt, b"secret").unwrap();
        let git_cfg = git_dir.join("config.txt");
        fs::write(&git_cfg, b"git").unwrap();
        let tmp_lock = temp_root.join("daemon.lock");
        fs::write(&tmp_lock, b"").unwrap();
        let outside_file = base.join("outside.md");
        fs::write(&outside_file, b"outside").unwrap();
        let symlink_escape = activate.join("escape.md");
        symlink(&outside_file, &symlink_escape).unwrap();

        let scope = LinkScope::build(
            &workspace,
            &uploads,
            false,
            Some(&ace_dir),
            Some(&home),
            None,
            std::slice::from_ref(&other_ws),
            std::slice::from_ref(&temp_root),
        );

        let allowed_hrefs = [
            format!("file://{}", computer_md.display()),
            "~/.local/share/ace-controller/activate-demo/computer.md".to_string(),
            format!("FILE://localhost{}", computer_log.display()),
            manifest.display().to_string(),
            format!("file://{}", sums.display()),
            format!("file://{}", brain_plan.display()),
            format!("file://{}", brain_out.display()),
            format!("file://{}", brain_log.display()),
            "~/Documents/report.md".to_string(),
            format!("file://{}", other_readme.display()),
            format!("file://{}", scratch_note.display()),
            format!("file://{}", wt_rs.display()),
            ".github/workflows/ci.yml".to_string(),
            format!("file://{}", tmp_csv.display()),
            format!("file://{}", upload_txt.display()),
        ];
        for href in &allowed_hrefs {
            assert!(
                chunk_in_scope(&scope, href, 0, false).is_ok(),
                "expected {href} to be allowed"
            );
        }

        let blocked_hrefs = [
            format!("file://{}", keystore.display()),
            format!("file://{}", sched_lock.display()),
            format!("file://{}", oauth.display()),
            format!("file://{}", agy_settings.display()),
            format!("file://{}", brain_hidden.display()),
            format!("file://{}", ace_id.display()),
            format!("file://{}", ace_db.display()),
            format!("file://{}", ssh_key.display()),
            format!("file://{}", cfg_json.display()),
            format!("file://{}", keychain_txt.display()),
            ".git/config.txt".to_string(),
            format!("file://{}", tmp_lock.display()),
            format!("file://{}", outside_file.display()),
            format!("file://{}", symlink_escape.display()),
            format!("{}/../outside.md", docs.display()),
        ];
        for href in &blocked_hrefs {
            assert!(
                chunk_in_scope(&scope, href, 0, false).is_err(),
                "expected {href} to be blocked"
            );
        }

        // User-message links (upload_only = true) MUST remain strictly scoped to uploads.
        let upload_scope = LinkScope::build(
            &workspace,
            &uploads,
            true,
            Some(&ace_dir),
            Some(&home),
            None,
            std::slice::from_ref(&other_ws),
            std::slice::from_ref(&temp_root),
        );
        assert!(
            chunk_in_scope(
                &upload_scope,
                &format!("file://{}", upload_txt.display()),
                0,
                false
            )
            .is_ok()
        );
        for blocked in [
            format!("file://{}", computer_md.display()),
            "~/Documents/report.md".to_string(),
            format!("file://{}", tmp_csv.display()),
            ".github/workflows/ci.yml".to_string(),
        ] {
            assert!(
                chunk_in_scope(&upload_scope, &blocked, 0, false).is_err(),
                "upload_only must block {blocked}"
            );
        }

        // Even a non-hidden custom ACE_HOME inside $HOME keeps private state blocked.
        let custom_ace = home.join("custom-ace-state");
        let custom_uploads = custom_ace.join("uploads");
        fs::create_dir_all(&custom_uploads).unwrap();
        let custom_id = custom_ace.join("internet-identity.json");
        fs::write(&custom_id, b"{\"secret\":1}").unwrap();
        let custom_scope = LinkScope::build(
            &workspace,
            &custom_uploads,
            false,
            Some(&custom_ace),
            Some(&home),
            None,
            &[],
            &[],
        );
        assert!(
            chunk_in_scope(
                &custom_scope,
                &format!("file://{}", custom_id.display()),
                0,
                false
            )
            .is_err()
        );

        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn html_asset_inlines_scoped_local_images_and_blocks_escapes() {
        const TINY_PNG: &[u8] = &[
            0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, b'I', b'H',
            b'D', b'R',
        ];
        const TINY_JPG: &[u8] = &[0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10, b'J', b'F', b'I', b'F'];
        const TINY_SVG: &[u8] = b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"8\" height=\"8\"><rect width=\"8\" height=\"8\" fill=\"teal\"/></svg>";

        let base = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("ace-html-asset-{}", Uuid::new_v4()));
        let home = base.join("home");
        let workspace = home.join("project");
        let docs = workspace.join("docs");
        let docs_images = docs.join("images");
        let assets = workspace.join("assets");
        let public_dir = workspace.join("public");
        let pictures = home.join("Pictures");
        let ace_dir = home.join(".ace");
        let uploads = ace_dir.join("uploads");
        let u1 = uploads.join("u1");
        let u2 = uploads.join("u2");
        let ssh = home.join(".ssh");
        let git_dir = workspace.join(".git");

        for d in [
            &docs_images,
            &assets,
            &public_dir,
            &pictures,
            &u1,
            &u2,
            &ssh,
            &git_dir,
        ] {
            fs::create_dir_all(d).unwrap();
        }

        fs::write(docs.join("report.html"), b"<img src='chart.png'>").unwrap();
        fs::write(docs.join("notes.md"), b"# Notes").unwrap();
        fs::write(docs.join("chart.png"), TINY_PNG).unwrap();
        fs::write(docs_images.join("my logo.svg"), TINY_SVG).unwrap();
        fs::write(assets.join("hero.jpg"), TINY_JPG).unwrap();
        fs::write(public_dir.join("banner.png"), TINY_PNG).unwrap();
        fs::write(pictures.join("shot.png"), TINY_PNG).unwrap();
        fs::write(docs.join("spoof.png"), b"API_KEY=secret").unwrap();
        fs::write(docs.join("empty.png"), b"").unwrap();
        fs::write(docs.join("clip.mp4"), b"1234ftypisom").unwrap();
        fs::write(docs.join(".hidden.png"), TINY_PNG).unwrap();
        fs::write(git_dir.join("leak.png"), TINY_PNG).unwrap();
        fs::write(ssh.join("key.png"), TINY_PNG).unwrap();
        fs::write(ace_dir.join("secret.png"), TINY_PNG).unwrap();
        let big = File::create(docs.join("huge.png")).unwrap();
        big.set_len(HTML_ASSET_MAX_BYTES + 1).unwrap();
        let outside_img = base.join("outside.png");
        fs::write(&outside_img, TINY_PNG).unwrap();
        symlink(&outside_img, docs.join("escape.png")).unwrap();

        fs::write(u1.join("page.html"), b"<img src='pic.png'>").unwrap();
        fs::write(u1.join("pic.png"), TINY_PNG).unwrap();
        fs::write(u2.join("other.png"), TINY_PNG).unwrap();

        let scope = LinkScope::build(
            &workspace,
            &uploads,
            false,
            Some(&ace_dir),
            Some(&home),
            None,
            &[],
            &[],
        );

        for (asset, expected_mime) in [
            ("chart.png", "image/png"),
            ("./images/my%20logo.svg?v=2#icon", "image/svg+xml"),
            ("../assets/hero.jpg", "image/jpeg"),
            ("/assets/hero.jpg", "image/jpeg"),
            ("/banner.png", "image/png"),
            ("~/Pictures/shot.png", "image/png"),
            (
                &format!("file://{}", pictures.join("shot.png").display()),
                "image/png",
            ),
            ("/api/media?path=chart.png&workspace_id=1", "image/png"),
        ] {
            let res = load_html_asset_in_scope(&scope, "docs/report.html", asset)
                .unwrap_or_else(|e| panic!("expected {asset} to succeed, got {}: {}", e.0, e.1.0))
                .0;
            assert_eq!(res["mime"], expected_mime, "{asset}");
            assert!(
                res["data"].as_str().is_some_and(|d| !d.is_empty()),
                "{asset}"
            );
        }

        // Relative traversal out of the workspace root must be blocked.
        assert_eq!(
            load_html_asset_in_scope(&scope, "docs/report.html", "../../Pictures/shot.png")
                .unwrap_err()
                .0,
            StatusCode::FORBIDDEN
        );
        // Security, type, size, and non-HTML parent rejections.
        for (href, asset, expected) in [
            ("docs/notes.md", "chart.png", StatusCode::BAD_REQUEST),
            (
                "docs/report.html",
                "spoof.png",
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
            ),
            (
                "docs/report.html",
                "clip.mp4",
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
            ),
            (
                "docs/report.html",
                "notes.md",
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
            ),
            ("docs/report.html", "empty.png", StatusCode::BAD_REQUEST),
            (
                "docs/report.html",
                "huge.png",
                StatusCode::PAYLOAD_TOO_LARGE,
            ),
            ("docs/report.html", ".hidden.png", StatusCode::FORBIDDEN),
            (
                "docs/report.html",
                "../.git/leak.png",
                StatusCode::FORBIDDEN,
            ),
            ("docs/report.html", "escape.png", StatusCode::NOT_FOUND),
            (
                "docs/report.html",
                "https://example.invalid/a.png",
                StatusCode::FORBIDDEN,
            ),
            (
                "docs/report.html",
                "//example.invalid/a.png",
                StatusCode::FORBIDDEN,
            ),
            ("docs/report.html", "~/.ssh/key.png", StatusCode::FORBIDDEN),
            (
                "docs/report.html",
                "~/.ace/secret.png",
                StatusCode::FORBIDDEN,
            ),
        ] {
            let err = load_html_asset_in_scope(&scope, href, asset).unwrap_err();
            assert_eq!(err.0, expected, "href={href} asset={asset} msg={}", err.1.0);
        }

        // Uploaded HTML (upload_only = true) may only load images in its own upload dir.
        let upload_scope = LinkScope::build(
            &workspace,
            &uploads,
            true,
            Some(&ace_dir),
            Some(&home),
            None,
            &[],
            &[],
        );
        let page_href = format!("file://{}", u1.join("page.html").display());
        assert_eq!(
            load_html_asset_in_scope(&upload_scope, &page_href, "pic.png")
                .unwrap()
                .0["mime"],
            "image/png"
        );
        for blocked in [
            "../u2/other.png",
            "~/Pictures/shot.png",
            &format!("file://{}", assets.join("hero.jpg").display()),
            &format!("file://{}", u2.join("other.png").display()),
        ] {
            assert_eq!(
                load_html_asset_in_scope(&upload_scope, &page_href, blocked)
                    .unwrap_err()
                    .0,
                StatusCode::FORBIDDEN,
                "upload_only must block {blocked}"
            );
        }

        fs::remove_dir_all(base).unwrap();
    }
}
