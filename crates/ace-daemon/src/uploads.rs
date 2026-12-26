//! Bounded chunked file uploads stored inside ACE_HOME/uploads (0700).
//! Uses small base64 JSON chunks (~192 KiB raw) so uploads work identically over
//! local HTTP, WebRTC P2P data channels, and Android Direct TLS (512 KiB frame cap)
//! without dirtying git repositories.

use crate::chats::{App, Error, bad, err, internal};
use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use uuid::Uuid;

const MAX_UPLOAD_BYTES: u64 = 25 * 1024 * 1024; // 25 MiB per file
const MAX_CHUNK_RAW_BYTES: usize = 300 * 1024; // 300 KiB raw per chunk
const DEFAULT_MAX_AGE_DAYS: u64 = 7;
const DEFAULT_MAX_TOTAL_MB: u64 = 500;
const DEFAULT_PART_MAX_AGE_SECS: u64 = 3600;

pub fn routes() -> Router<std::sync::Arc<crate::state::AppState>> {
    Router::new()
        .route("/api/uploads", post(upload_chunk))
        .route("/api/uploads/stats", get(get_upload_stats))
        .route("/api/uploads/cleanup", post(post_upload_cleanup))
}

#[derive(Debug, Clone, Copy)]
pub struct UploadRetentionPolicy {
    pub max_age_days: u64,
    pub max_total_mb: u64,
    pub part_max_age: Duration,
}

impl Default for UploadRetentionPolicy {
    fn default() -> Self {
        Self {
            max_age_days: DEFAULT_MAX_AGE_DAYS,
            max_total_mb: DEFAULT_MAX_TOTAL_MB,
            part_max_age: Duration::from_secs(DEFAULT_PART_MAX_AGE_SECS),
        }
    }
}

impl UploadRetentionPolicy {
    pub fn from_env() -> Self {
        let mut policy = Self::default();
        if let Some(days) = std::env::var("ACE_UPLOAD_MAX_AGE_DAYS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
        {
            policy.max_age_days = days;
        }
        if let Some(mb) = std::env::var("ACE_UPLOAD_MAX_TOTAL_MB")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
        {
            policy.max_total_mb = mb;
        }
        policy
    }

    fn max_age(&self) -> Option<Duration> {
        (self.max_age_days > 0)
            .then(|| Duration::from_secs(self.max_age_days.saturating_mul(86_400)))
    }

    fn max_total_bytes(&self) -> Option<u64> {
        (self.max_total_mb > 0).then(|| self.max_total_mb.saturating_mul(1024 * 1024))
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct UploadCleanupStats {
    pub removed_files: usize,
    pub removed_parts: usize,
    pub freed_bytes: u64,
    pub remaining_files: usize,
    pub remaining_parts: usize,
    pub remaining_bytes: u64,
    pub max_age_days: u64,
    pub max_total_mb: u64,
}

#[derive(Deserialize, Default)]
struct CleanupRequest {
    #[serde(default)]
    all: bool,
    max_age_days: Option<u64>,
    max_total_mb: Option<u64>,
}

async fn get_upload_stats(State(_state): App) -> Result<Json<UploadCleanupStats>, Error> {
    let dir = uploads_root();
    let policy = UploadRetentionPolicy::from_env();
    let stats = tokio::task::spawn_blocking(move || upload_stats(&dir, policy))
        .await
        .map_err(|_| {
            err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Stats worker interrupted",
            )
        })?;
    Ok(Json(stats))
}

async fn post_upload_cleanup(
    State(_state): App,
    body: Option<Json<CleanupRequest>>,
) -> Result<Json<UploadCleanupStats>, Error> {
    let req = body.map(|b| b.0).unwrap_or_default();
    let dir = uploads_root();
    let mut policy = UploadRetentionPolicy::from_env();
    if let Some(days) = req.max_age_days {
        policy.max_age_days = days;
    }
    if let Some(mb) = req.max_total_mb {
        policy.max_total_mb = mb;
    }
    let remove_all = req.all;
    let stats = tokio::task::spawn_blocking(move || cleanup_uploads(&dir, policy, remove_all))
        .await
        .map_err(|_| {
            err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Cleanup worker interrupted",
            )
        })?;
    Ok(Json(stats))
}

pub fn run_scheduled_cleanup() {
    let stats = cleanup_uploads(&uploads_root(), UploadRetentionPolicy::from_env(), false);
    if stats.removed_files > 0 || stats.removed_parts > 0 {
        tracing::info!(
            "Cleaned ACE uploads: removed {} file(s) and {} stale partial(s), freed {} bytes ({} file(s), {} bytes remaining)",
            stats.removed_files,
            stats.removed_parts,
            stats.freed_bytes,
            stats.remaining_files,
            stats.remaining_bytes,
        );
    }
}

pub fn upload_stats(uploads_dir: &Path, policy: UploadRetentionPolicy) -> UploadCleanupStats {
    let mut stats = UploadCleanupStats {
        max_age_days: policy.max_age_days,
        max_total_mb: policy.max_total_mb,
        ..Default::default()
    };
    let Ok(entries) = fs::read_dir(uploads_dir) else {
        return stats;
    };
    for entry in entries.flatten() {
        let Ok(meta) = fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let name = entry.file_name();
        let is_part = name.to_string_lossy().starts_with(".part-");
        if is_part {
            stats.remaining_parts += 1;
        } else {
            stats.remaining_files += 1;
        }
        stats.remaining_bytes = stats.remaining_bytes.saturating_add(meta.len());
    }
    stats
}

pub fn cleanup_uploads(
    uploads_dir: &Path,
    policy: UploadRetentionPolicy,
    remove_all: bool,
) -> UploadCleanupStats {
    cleanup_uploads_at(uploads_dir, policy, remove_all, SystemTime::now())
}

fn cleanup_uploads_at(
    uploads_dir: &Path,
    policy: UploadRetentionPolicy,
    remove_all: bool,
    now: SystemTime,
) -> UploadCleanupStats {
    let mut stats = UploadCleanupStats {
        max_age_days: policy.max_age_days,
        max_total_mb: policy.max_total_mb,
        ..Default::default()
    };
    let Ok(entries) = fs::read_dir(uploads_dir) else {
        return stats;
    };

    let max_age = policy.max_age();
    let mut surviving: Vec<(PathBuf, SystemTime, u64, String)> = Vec::new();
    let mut surviving_part_bytes: u64 = 0;

    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let len = meta.len();
        let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        let age = now.duration_since(mtime).unwrap_or_default();
        let name = entry.file_name().to_string_lossy().into_owned();
        let is_part = name.starts_with(".part-");

        if is_part {
            if (remove_all || age >= policy.part_max_age) && fs::remove_file(&path).is_ok() {
                stats.removed_parts += 1;
                stats.freed_bytes = stats.freed_bytes.saturating_add(len);
                continue;
            }
            stats.remaining_parts += 1;
            surviving_part_bytes = surviving_part_bytes.saturating_add(len);
            continue;
        }

        let expired = max_age.is_some_and(|limit| age >= limit);
        if (remove_all || expired) && fs::remove_file(&path).is_ok() {
            stats.removed_files += 1;
            stats.freed_bytes = stats.freed_bytes.saturating_add(len);
            continue;
        }
        surviving.push((path, mtime, len, name));
    }

    let mut files_bytes: u64 = surviving.iter().map(|(_, _, len, _)| *len).sum();
    if !remove_all
        && let Some(cap) = policy.max_total_bytes()
        && files_bytes > cap
    {
        surviving.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.3.cmp(&b.3)));
        let mut kept = Vec::with_capacity(surviving.len());
        for item in surviving {
            if files_bytes > cap && fs::remove_file(&item.0).is_ok() {
                stats.removed_files += 1;
                stats.freed_bytes = stats.freed_bytes.saturating_add(item.2);
                files_bytes = files_bytes.saturating_sub(item.2);
            } else {
                kept.push(item);
            }
        }
        surviving = kept;
    }

    stats.remaining_files = surviving.len();
    stats.remaining_bytes = files_bytes.saturating_add(surviving_part_bytes);
    stats
}

#[derive(Deserialize)]
struct UploadChunkRequest {
    upload_id: Uuid,
    name: String,
    #[serde(default)]
    offset: u64,
    #[serde(default)]
    total: u64,
    data_base64: String,
    #[serde(default)]
    r#final: bool,
}

async fn upload_chunk(
    State(_state): App,
    Json(req): Json<UploadChunkRequest>,
) -> Result<Json<Value>, Error> {
    if req.total > MAX_UPLOAD_BYTES || req.offset > MAX_UPLOAD_BYTES {
        return Err(err(
            StatusCode::PAYLOAD_TOO_LARGE,
            "File exceeds the 25 MB upload limit",
        ));
    }
    let chunk =
        decode_base64(&req.data_base64).ok_or_else(|| bad("Invalid base64 upload chunk"))?;
    if chunk.len() > MAX_CHUNK_RAW_BYTES {
        return Err(err(
            StatusCode::PAYLOAD_TOO_LARGE,
            "Upload chunk too large (max 300 KB per chunk)",
        ));
    }
    let uploads_dir = uploads_root();
    let upload_id = req.upload_id;
    let raw_name = req.name;
    let offset = req.offset;
    let is_final = req.r#final;

    let result = tokio::task::spawn_blocking(move || {
        write_chunk(&uploads_dir, upload_id, &raw_name, offset, &chunk, is_final)
    })
    .await
    .map_err(|_| {
        err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Upload worker interrupted",
        )
    })??;

    Ok(Json(result))
}

pub fn uploads_root() -> PathBuf {
    ace_core::ace_home().join("uploads")
}

fn ensure_uploads_dir(dir: &Path) -> Result<(), Error> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.recursive(true).create(dir).map_err(internal)?;
    Ok(())
}

fn write_chunk(
    uploads_dir: &Path,
    upload_id: Uuid,
    raw_name: &str,
    offset: u64,
    chunk: &[u8],
    is_final: bool,
) -> Result<Value, Error> {
    ensure_uploads_dir(uploads_dir)?;
    let part = uploads_dir.join(format!(".part-{upload_id}"));

    if offset == 0 {
        let mut f = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&part)
            .map_err(internal)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = f.set_permissions(fs::Permissions::from_mode(0o600));
        }
        if !chunk.is_empty() {
            f.write_all(chunk).map_err(internal)?;
        }
    } else {
        let meta = fs::symlink_metadata(&part)
            .map_err(|_| bad("Upload session not found; restart the upload"))?;
        if !meta.is_file() {
            return Err(bad("Invalid upload session"));
        }
        let current_len = meta.len();
        if current_len != offset {
            return Err(bad(format!(
                "Upload offset mismatch (expected {current_len}, got {offset})"
            )));
        }
        if current_len.saturating_add(chunk.len() as u64) > MAX_UPLOAD_BYTES {
            let _ = fs::remove_file(&part);
            return Err(err(
                StatusCode::PAYLOAD_TOO_LARGE,
                "File exceeds the 25 MB upload limit",
            ));
        }
        let mut f = OpenOptions::new()
            .append(true)
            .open(&part)
            .map_err(internal)?;
        if !chunk.is_empty() {
            f.write_all(chunk).map_err(internal)?;
        }
    }

    let size = fs::metadata(&part).map_err(internal)?.len();
    if !is_final {
        return Ok(json!({ "complete": false, "received": size }));
    }

    let safe_name = sanitize_filename(raw_name);
    let short = &upload_id.simple().to_string()[..8];
    let final_path = uploads_dir.join(format!("{short}-{safe_name}"));
    fs::rename(&part, &final_path).map_err(internal)?;
    let canonical = fs::canonicalize(&final_path).unwrap_or(final_path);
    let kind = classify_kind(&safe_name);

    Ok(json!({
        "complete": true,
        "path": canonical.display().to_string(),
        "name": safe_name,
        "size": size,
        "kind": kind,
        "is_media": matches!(kind, "image" | "video" | "audio"),
    }))
}

fn sanitize_filename(raw: &str) -> String {
    let base = raw
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("upload.bin")
        .trim();
    let mut cleaned = String::with_capacity(base.len().min(100));
    for ch in base.chars() {
        if cleaned.len() >= 100 {
            break;
        }
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_') {
            cleaned.push(ch);
        } else if ch.is_whitespace() {
            cleaned.push('_');
        }
    }
    let trimmed = cleaned.trim_matches(['.', '_', '-']);
    if trimmed.is_empty() {
        "upload.bin".to_string()
    } else {
        trimmed.to_string()
    }
}

fn classify_kind(name: &str) -> &'static str {
    let ext = Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    match ext.as_deref() {
        Some("png" | "jpg" | "jpeg" | "webp" | "gif" | "avif" | "bmp" | "ico" | "svg") => "image",
        Some("mp4" | "m4v" | "webm" | "mov" | "ogv") => "video",
        Some("mp3" | "wav" | "ogg" | "opus" | "m4a" | "m4b" | "flac" | "aac" | "weba") => "audio",
        _ => "file",
    }
}

fn decode_base64(input: &str) -> Option<Vec<u8>> {
    let clean: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if !clean.len().is_multiple_of(4) {
        return None;
    }
    let mut out = Vec::with_capacity(clean.len() / 4 * 3);
    for quad in clean.as_chunks::<4>().0 {
        let mut vals = [0u8; 4];
        let mut pad = 0usize;
        for (i, &b) in quad.iter().enumerate() {
            if b == b'=' {
                if i < 2 {
                    return None;
                }
                pad += 1;
                vals[i] = 0;
            } else {
                if pad > 0 {
                    return None;
                }
                vals[i] = match b {
                    b'A'..=b'Z' => b - b'A',
                    b'a'..=b'z' => b - b'a' + 26,
                    b'0'..=b'9' => b - b'0' + 52,
                    b'+' => 62,
                    b'/' => 63,
                    _ => return None,
                };
            }
        }
        out.push((vals[0] << 2) | (vals[1] >> 4));
        if pad < 2 {
            out.push((vals[1] << 4) | (vals[2] >> 2));
        }
        if pad < 1 {
            out.push((vals[2] << 6) | vals[3]);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_base64_and_sanitizes_filenames() {
        assert_eq!(decode_base64("").unwrap(), b"");
        assert_eq!(decode_base64("SGVsbG8=").unwrap(), b"Hello");
        assert_eq!(decode_base64("Zm9vYmFy").unwrap(), b"foobar");
        assert!(decode_base64("not!valid").is_none());
        assert_eq!(sanitize_filename("../../.ssh/id_rsa"), "id_rsa");
        assert_eq!(sanitize_filename("my shot (1).png"), "my_shot_1.png");
        assert_eq!(sanitize_filename("..."), "upload.bin");
    }

    #[test]
    fn writes_chunked_upload_and_finalizes_file() {
        let dir = std::env::temp_dir().join(format!("ace-upload-test-{}", Uuid::new_v4()));
        let id = Uuid::new_v4();
        let r1 = write_chunk(&dir, id, "notes.txt", 0, b"Hello ", false).unwrap();
        assert_eq!(r1["complete"], false);
        assert_eq!(r1["received"], 6);
        let r2 = write_chunk(&dir, id, "notes.txt", 6, b"ACE!", true).unwrap();
        assert_eq!(r2["complete"], true);
        assert_eq!(r2["size"], 10);
        assert_eq!(r2["kind"], "file");
        let saved = PathBuf::from(r2["path"].as_str().unwrap());
        assert_eq!(fs::read_to_string(&saved).unwrap(), "Hello ACE!");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cleans_stale_parts_expired_files_and_enforces_size_cap() {
        let dir = std::env::temp_dir().join(format!("ace-upload-cleanup-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();

        let now = SystemTime::now();
        let write_with_age = |name: &str, bytes: &[u8], age_secs: u64| {
            let p = dir.join(name);
            fs::write(&p, bytes).unwrap();
            let ts = now - Duration::from_secs(age_secs);
            let f = OpenOptions::new().write(true).open(&p).unwrap();
            f.set_modified(ts).unwrap();
        };

        // Stale part (2h old) vs active fresh part (60s old)
        write_with_age(".part-stale", b"12345", 7200);
        write_with_age(".part-fresh", b"678", 60);
        // Expired completed file (10d old)
        write_with_age("aaaa1111-old.txt", b"expired-payload", 10 * 86_400);
        // Two recent files (2d old and 1d old) exceeding a tiny 1 MB cap? Let's test age first, then cap!
        write_with_age("bbbb2222-older.bin", &vec![b'a'; 600_000], 2 * 86_400);
        write_with_age("cccc3333-newer.bin", &vec![b'b'; 700_000], 86_400);

        let policy = UploadRetentionPolicy {
            max_age_days: 7,
            max_total_mb: 1, // 1 MiB cap -> forces bbbb2222-older.bin eviction while keeping cccc3333-newer.bin
            part_max_age: Duration::from_secs(3600),
        };
        let stats = cleanup_uploads_at(&dir, policy, false, now);
        assert_eq!(stats.removed_parts, 1);
        assert_eq!(stats.remaining_parts, 1);
        assert_eq!(stats.removed_files, 2); // expired + oldest evicted by 1 MiB cap
        assert_eq!(stats.remaining_files, 1);
        assert!(!dir.join(".part-stale").exists());
        assert!(dir.join(".part-fresh").exists());
        assert!(!dir.join("aaaa1111-old.txt").exists());
        assert!(!dir.join("bbbb2222-older.bin").exists());
        assert!(dir.join("cccc3333-newer.bin").exists());

        // Full purge clears everything including fresh partials
        let purged = cleanup_uploads_at(&dir, policy, true, now);
        assert_eq!(purged.removed_files, 1);
        assert_eq!(purged.removed_parts, 1);
        assert_eq!(purged.remaining_files, 0);
        assert_eq!(purged.remaining_parts, 0);
        assert_eq!(purged.remaining_bytes, 0);

        let _ = fs::remove_dir_all(&dir);
    }
}
