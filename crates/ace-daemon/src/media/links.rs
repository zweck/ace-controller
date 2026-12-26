//! On-demand file links. Keep documents out of /api/media (including its wider
//! search roots) and never serve a linked file as active content on the ACE origin.
use super::{SENSITIVE_DIRS, detect_media_mime, encode_base64, home_dir, percent_decode};
use crate::chats::{App, Error, bad, err, internal};
use axum::{Json, extract::Path as RoutePath, http::StatusCode};
use rustix::fs::{Mode, OFlags, open, openat};
use serde::Deserialize;
use serde_json::{Value, json};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path};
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
];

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
    let (workspace, body, upload_only) = state
        .store
        .link_context(chat, link.message_id)
        .map_err(internal)?
        .ok_or_else(forbidden)?;
    if !linked(&body, &link.href) {
        return Err(forbidden());
    }
    tokio::task::spawn_blocking(move || {
        chunk(
            Path::new(&workspace),
            &crate::uploads::uploads_root(),
            upload_only,
            &link.href,
            link.offset,
            link.inspect,
        )
    })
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
    let (workspace, body, upload_only) = state
        .store
        .link_context(chat, req.message_id)
        .map_err(internal)?
        .ok_or_else(forbidden)?;
    if !linked(&body, &req.href) {
        return Err(forbidden());
    }
    tokio::task::spawn_blocking(move || {
        render_pdf_page(
            Path::new(&workspace),
            &crate::uploads::uploads_root(),
            upload_only,
            &req.href,
            req.page,
            req.text_only,
        )
    })
    .await
    .map_err(internal)?
}

fn forbidden() -> Error {
    err(
        StatusCode::FORBIDDEN,
        "Only files linked in this chat’s workspace or uploads can be opened",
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

fn open_verified_file(
    workspace: &Path,
    uploads: &Path,
    upload_only: bool,
    href: &str,
) -> Result<VerifiedFile, Error> {
    let raw = href.split(['?', '#']).next().unwrap_or_default();
    let raw = raw
        .strip_prefix("file://localhost")
        .filter(|s| s.starts_with('/'))
        .or_else(|| raw.strip_prefix("file://").filter(|s| s.starts_with('/')))
        .unwrap_or(raw);
    let path = percent_decode(raw);
    if path.starts_with("//") || path.contains([':', '\\']) || path.chars().any(char::is_control) {
        return Err(forbidden());
    }
    let path = if let Some(tail) = path.strip_prefix("~/") {
        home_dir().ok_or_else(forbidden)?.join(tail)
    } else {
        workspace.join(path)
    };
    let canon_uploads = uploads.canonicalize().ok();
    let canon_workspace = workspace.canonicalize().ok();
    let (root, relative) = if let Ok(rel) = path.strip_prefix(uploads) {
        (canon_uploads.as_deref().unwrap_or(uploads), rel)
    } else if let Some(cu) = canon_uploads.as_deref()
        && let Ok(rel) = path.strip_prefix(cu)
    {
        (cu, rel)
    } else if !upload_only && let Ok(rel) = path.strip_prefix(workspace) {
        (canon_workspace.as_deref().unwrap_or(workspace), rel)
    } else if !upload_only
        && let Some(cw) = canon_workspace.as_deref()
        && let Ok(rel) = path.strip_prefix(cw)
    {
        (cw, rel)
    } else {
        return Err(forbidden());
    };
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
    // Walk from the saved checkout one component at a time. A swapped symlink
    // must never redirect the read after checking the path.
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
    let missing = |_| {
        err(
            StatusCode::NOT_FOUND,
            "File missing or unavailable. Check the path on the computer.",
        )
    };
    if !root.is_absolute() {
        return Err(forbidden());
    }
    let directory = flags | OFlags::DIRECTORY;
    let mut fd = open("/", directory, Mode::empty()).map_err(missing)?;
    for part in root.components().skip(1) {
        let Component::Normal(n) = part else {
            return Err(forbidden());
        };
        if n.to_str().is_some_and(|s| SENSITIVE_DIRS.contains(&s)) {
            return Err(forbidden());
        }
        fd = openat(&fd, n, directory, Mode::empty()).map_err(missing)?;
    }
    for part in relative.components() {
        let Component::Normal(n) = part else {
            return Err(forbidden());
        };
        let s = n.to_str().ok_or_else(forbidden)?;
        if s.starts_with('.') || SENSITIVE_DIRS.contains(&s) {
            return Err(forbidden());
        }
        fd = openat(&fd, n, flags, Mode::empty()).map_err(missing)?;
    }
    let mut file = File::from(fd);
    let meta = file.metadata().map_err(internal)?;
    if !meta.is_file() || meta.nlink() != 1 {
        return Err(forbidden());
    }
    let size = meta.len();
    if size > LIMIT {
        return Err(err(
            StatusCode::PAYLOAD_TOO_LARGE,
            "File exceeds the 2 GiB download limit",
        ));
    }
    // Media can exceed the inline preview limit. Still require the same
    // extension and file signature, inside the narrower chat link scope.
    if !is_allowed_document(&name, &extension) {
        let mut head = [0; 512];
        let n = file.read(&mut head).map_err(internal)?;
        if detect_media_mime(relative, &head[..n]).is_none() {
            return Err(err(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "ACE can’t open this file type. You can copy its path.",
            ));
        }
    }
    let revision = file_revision(&meta);
    Ok(VerifiedFile {
        file,
        name,
        extension,
        size,
        revision,
    })
}

fn chunk(
    workspace: &Path,
    uploads: &Path,
    upload_only: bool,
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
    } = open_verified_file(workspace, uploads, upload_only, href)?;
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

fn render_pdf_page(
    workspace: &Path,
    uploads: &Path,
    upload_only: bool,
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
    } = open_verified_file(workspace, uploads, upload_only, href)?;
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

    #[test]
    fn requires_a_matching_destination() {
        let body = "[Report](<status report.md>) and [Notes](notes.md \"Yesterday\")";
        assert!(linked(body, "status%20report.md"));
        assert!(linked(body, "notes.md"));
        assert!(!linked(body, "report.md"));
        assert!(!linked(body, "notes"));
        assert!(!linked("just notes.md", "notes.md"));
        assert!(linked("[Read][n]\n\n[n]: notes.md", "notes.md"));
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
}
