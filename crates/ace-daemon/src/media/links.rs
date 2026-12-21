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
use uuid::Uuid;

const LIMIT: u64 = 2 * 1024 * 1024 * 1024;
const PREVIEW: u64 = 256 * 1024;
// Non-final chunks must encode without base64 padding for the Android picker.
const CHUNK: u64 = 384 * 1024;
const DOCUMENT_TYPES: &[&str] = &[
    "txt", "md", "markdown", "csv", "tsv", "log", "diff", "patch", "sha256", "rs", "py", "js",
    "ts", "tsx", "jsx", "java", "swift", "html", "css", "sh", "pdf", "docx", "xlsx", "pptx", "zip",
    "gz", "tgz", "tar", "apk",
];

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

fn chunk(
    workspace: &Path,
    uploads: &Path,
    upload_only: bool,
    href: &str,
    offset: u64,
    inspect: bool,
) -> Result<Json<Value>, Error> {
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
    } else if !upload_only
        && let Ok(rel) = path.strip_prefix(workspace)
    {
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
        .ok_or_else(forbidden)?;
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
    if offset > size {
        return Err(bad("File changed. Reopen the link."));
    }
    // Media can exceed the inline preview limit. Still require the same
    // extension and file signature, inside the narrower chat link scope.
    if !DOCUMENT_TYPES.contains(&extension.as_str()) {
        let mut head = [0; 512];
        let n = file.read(&mut head).map_err(internal)?;
        if detect_media_mime(relative, &head[..n]).is_none() {
            return Err(err(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "ACE can’t open this file type. You can copy its path.",
            ));
        }
    }
    // A tap on a large link should only fetch its size and revision.
    let len = if inspect && size > PREVIEW {
        0
    } else {
        (size - offset).min(CHUNK)
    };
    let mut bytes = vec![0; len as usize];
    file.seek(SeekFrom::Start(offset)).map_err(internal)?;
    let revision = |m: &std::fs::Metadata| {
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
    };
    let before = revision(&meta);
    if file.read_exact(&mut bytes).is_err()
        || revision(&file.metadata().map_err(internal)?) != before
    {
        return Err(bad("File changed or could not be read. Reopen the link."));
    }
    Ok(Json(json!({
        "name": name, "size": size, "offset": offset, "data": encode_base64(&bytes),
        "revision": before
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
}
