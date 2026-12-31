//! Content-addressed blob store: SQLite metadata + bytes on disk.
//!
//! Bytes are keyed by their sha256 (lowercase hex). Identical bytes dedupe to one row.
//! Optional TTLs expire blobs (checked on read + periodic sweep); a byte quota bounds
//! the store. Serving always uses an attachment disposition and an inline-safe content
//! type allow-list so nothing (HTML, SVG, XML) renders from the store.

use agent_infra_kit::sqlite::Db;
use rusqlite::{params, params_from_iter, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

/// Maximum TTL a blob may be given (30 days).
pub const MAX_TTL_SECONDS: i64 = 2_592_000;
pub const MAX_LABELS: usize = 20;
pub const MAX_LABEL_LEN: usize = 64;
pub const MAX_FILENAME_LEN: usize = 200;
pub const MAX_CONTENT_TYPE_LEN: usize = 100;
pub const MAX_OWNER_LEN: usize = 100;
pub const DEFAULT_LIST_LIMIT: u64 = 100;
pub const MAX_LIST_LIMIT: u64 = 1000;
/// Largest blob the MCP `get_blob` tool will inline as base64 (1 MiB).
pub const MAX_INLINE_BYTES: u64 = 1024 * 1024;

/// Types served with their stored content type; everything else is `application/octet-stream`.
pub const INLINE_SAFE_TYPES: [&str; 7] = [
    "image/png",
    "image/jpeg",
    "image/gif",
    "image/webp",
    "text/plain",
    "application/json",
    "application/pdf",
];

pub const SCHEMA: &[&str] = &["CREATE TABLE IF NOT EXISTS blobs (
        sha256 TEXT PRIMARY KEY,
        size INTEGER NOT NULL,
        content_type TEXT NOT NULL,
        filename TEXT,
        labels TEXT NOT NULL DEFAULT '[]',
        owner TEXT,
        created_at INTEGER NOT NULL,
        expires_at INTEGER
    );
    CREATE INDEX IF NOT EXISTS idx_blobs_expires ON blobs(expires_at);"];

const SELECT_COLUMNS: &str =
    "sha256, size, content_type, filename, labels, owner, created_at, expires_at";

/// A structured error: an HTTP status, a machine error code and a JSON body.
#[derive(Debug, Clone)]
pub struct ApiError {
    pub status: u16,
    pub error: String,
    pub detail: String,
    pub payload: Value,
}

impl ApiError {
    pub fn invalid(message: impl Into<String>) -> Self {
        let message = message.into();
        Self {
            status: 400,
            error: message.clone(),
            detail: message.clone(),
            payload: json!({ "error": message }),
        }
    }

    pub fn not_found() -> Self {
        Self {
            status: 404,
            error: "not_found".into(),
            detail: "not_found: blob not found".into(),
            payload: json!({ "error": "not_found" }),
        }
    }

    pub fn quota(used: u64, max: u64) -> Self {
        Self {
            status: 409,
            error: "quota_exceeded".into(),
            detail: format!("quota_exceeded (used_bytes={used}, max_total_bytes={max})"),
            payload: json!({
                "error": "quota_exceeded",
                "used_bytes": used,
                "max_total_bytes": max
            }),
        }
    }

    pub fn too_large(size: u64, max: u64) -> Self {
        Self {
            status: 413,
            error: "payload_too_large".into(),
            detail: format!("payload_too_large (size_bytes={size}, max_blob_bytes={max})"),
            payload: json!({
                "error": "payload_too_large",
                "size_bytes": size,
                "max_blob_bytes": max
            }),
        }
    }

    pub fn simple(status: u16, error: &str, detail: impl Into<String>) -> Self {
        let detail = detail.into();
        Self {
            status,
            error: error.to_string(),
            payload: json!({ "error": error, "message": detail }),
            detail,
        }
    }

    pub fn internal(detail: impl std::fmt::Display) -> Self {
        tracing::error!(%detail, "internal error");
        Self {
            status: 500,
            error: "internal_error".into(),
            detail: detail.to_string(),
            payload: json!({ "error": "internal_error" }),
        }
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.detail)
    }
}

impl std::error::Error for ApiError {}

type SResult<T> = Result<T, ApiError>;

#[derive(Debug, Clone)]
pub struct Blob {
    pub sha256: String,
    pub size: i64,
    pub content_type: String,
    pub filename: Option<String>,
    pub labels: Vec<String>,
    pub owner: Option<String>,
    pub created_at: i64,
    pub expires_at: Option<i64>,
}

impl Blob {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        let labels_json: String = row.get(4)?;
        Ok(Self {
            sha256: row.get(0)?,
            size: row.get(1)?,
            content_type: row.get(2)?,
            filename: row.get(3)?,
            labels: serde_json::from_str(&labels_json).unwrap_or_default(),
            owner: row.get(5)?,
            created_at: row.get(6)?,
            expires_at: row.get(7)?,
        })
    }

    pub fn to_json(&self, public_base_url: &str) -> Value {
        json!({
            "sha256": self.sha256,
            "size": self.size,
            "content_type": self.content_type,
            "filename": self.filename,
            "labels": self.labels,
            "owner": self.owner,
            "created_at": self.created_at,
            "expires_at": self.expires_at,
            "url": format!("{}/v1/blobs/{}", public_base_url, self.sha256),
        })
    }
}

/// Lowercase hex sha256 of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// True when `value` is exactly 64 lowercase hex characters.
pub fn is_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub fn validate_sha256(value: &str) -> SResult<String> {
    if is_sha256(value) {
        Ok(value.to_string())
    } else {
        Err(ApiError::invalid(
            "sha256 must be 64 lowercase hex characters",
        ))
    }
}

/// Normalise an optional content type to a lowercase `type/subtype`.
pub fn normalize_content_type(raw: Option<&str>) -> SResult<String> {
    let value = match raw {
        None => return Ok("application/octet-stream".to_string()),
        Some(v) => v.trim(),
    };
    if value.is_empty() {
        return Ok("application/octet-stream".to_string());
    }
    let essence = value.split(';').next().unwrap_or("").trim().to_lowercase();
    if essence.len() > MAX_CONTENT_TYPE_LEN {
        return Err(ApiError::invalid("content_type is too long"));
    }
    if essence.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(ApiError::invalid(
            "content_type contains invalid characters",
        ));
    }
    let Some((kind, subtype)) = essence.split_once('/') else {
        return Err(ApiError::invalid(
            "content_type must look like type/subtype",
        ));
    };
    let valid_token = |s: &str| {
        !s.is_empty()
            && s.bytes().all(|b| {
                b.is_ascii_alphanumeric()
                    || matches!(
                        b,
                        b'!' | b'#' | b'$' | b'&' | b'^' | b'_' | b'.' | b'+' | b'-'
                    )
            })
    };
    if !valid_token(kind) || !valid_token(subtype) {
        return Err(ApiError::invalid(
            "content_type must look like type/subtype",
        ));
    }
    Ok(essence)
}

/// The content type actually sent when serving a blob: only inline-safe types keep
/// their stored type; everything else (HTML, SVG, XML, …) becomes octet-stream.
pub fn served_content_type(stored: &str) -> &str {
    if INLINE_SAFE_TYPES.contains(&stored) {
        stored
    } else {
        "application/octet-stream"
    }
}

/// Sanitise a filename: basename only, safe printable ASCII, max 200 chars.
/// Falls back to `blob-<sha8>` when nothing usable remains.
pub fn sanitize_filename(raw: Option<&str>, sha256: &str) -> String {
    let fallback = format!("blob-{}", &sha256[..8.min(sha256.len())]);
    let Some(raw) = raw else {
        return fallback;
    };
    let base = raw.rsplit(['/', '\\']).next().unwrap_or("");
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric()
                || matches!(c, ' ' | '.' | '_' | '-' | '(' | ')' | '+' | ',')
            {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim().trim_start_matches('.').trim();
    if trimmed.is_empty() {
        fallback
    } else {
        trimmed.chars().take(MAX_FILENAME_LEN).collect()
    }
}

pub fn validate_labels(labels: Vec<String>) -> SResult<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for label in labels {
        let label = label.trim().to_string();
        if label.is_empty() {
            continue;
        }
        if label.len() > MAX_LABEL_LEN {
            return Err(ApiError::invalid(format!(
                "label too long (max {MAX_LABEL_LEN} chars)"
            )));
        }
        if label.chars().any(|c| c.is_control() || c == ',') {
            return Err(ApiError::invalid(
                "label must not contain control characters or commas",
            ));
        }
        if !out.contains(&label) {
            out.push(label);
        }
    }
    if out.len() > MAX_LABELS {
        return Err(ApiError::invalid(format!(
            "too many labels (max {MAX_LABELS})"
        )));
    }
    Ok(out)
}

fn validate_owner(owner: Option<&str>) -> SResult<Option<String>> {
    match owner {
        None => Ok(None),
        Some(o) => {
            let o = o.trim();
            if o.is_empty() || o.len() > MAX_OWNER_LEN || o.chars().any(char::is_control) {
                return Err(ApiError::invalid(format!(
                    "owner must be 1..={MAX_OWNER_LEN} characters without control characters"
                )));
            }
            Ok(Some(o.to_string()))
        }
    }
}

/// Configuration that shapes a store's limits and advertised URLs.
#[derive(Debug, Clone)]
pub struct StoreConfig {
    pub blob_dir: PathBuf,
    pub max_blob_bytes: u64,
    pub max_total_bytes: u64,
    pub public_base_url: String,
}

#[derive(Clone)]
pub struct Store {
    db: Db,
    cfg: StoreConfig,
}

impl Store {
    pub fn new(db: Db, cfg: StoreConfig) -> anyhow::Result<Self> {
        std::fs::create_dir_all(&cfg.blob_dir)
            .map_err(|e| anyhow::anyhow!("creating blob dir {}: {e}", cfg.blob_dir.display()))?;
        db.migrate(SCHEMA)?;
        Ok(Self { db, cfg })
    }

    pub fn max_blob_bytes(&self) -> u64 {
        self.cfg.max_blob_bytes
    }

    pub fn blob_path(&self, sha256: &str) -> PathBuf {
        self.cfg.blob_dir.join(sha256)
    }

    /// Public JSON view of a blob (includes the URL built from `PUBLIC_BASE_URL`).
    pub fn blob_json(&self, blob: &Blob) -> Value {
        blob.to_json(&self.cfg.public_base_url)
    }

    /// Delete expired rows and their files. Returns the number of rows removed.
    pub fn sweep(&self) -> anyhow::Result<u64> {
        let now = agent_infra_kit::cli::now_epoch();
        let removed = self.purge(now)?;
        Ok(removed.len() as u64)
    }

    /// Delete expired rows; returns the removed sha256 values (files removed afterwards).
    fn purge(&self, now: i64) -> SResult<Vec<String>> {
        let shas = self
            .db
            .with(|conn| {
                let mut shas: Vec<String> = Vec::new();
                {
                    let mut stmt = conn.prepare(
                        "SELECT sha256 FROM blobs WHERE expires_at IS NOT NULL AND expires_at <= ?1",
                    )?;
                    let rows = stmt.query_map(params![now], |row| row.get::<_, String>(0))?;
                    for row in rows {
                        shas.push(row?);
                    }
                }
                if !shas.is_empty() {
                    conn.execute(
                        "DELETE FROM blobs WHERE expires_at IS NOT NULL AND expires_at <= ?1",
                        params![now],
                    )?;
                }
                Ok(shas)
            })
            .map_err(ApiError::internal)?;
        for sha in &shas {
            let _ = std::fs::remove_file(self.blob_path(sha));
        }
        Ok(shas)
    }

    fn select_one(&self, sha256: &str) -> SResult<Option<Blob>> {
        self.db
            .with(|conn| {
                Ok(conn
                    .query_row(
                        &format!("SELECT {SELECT_COLUMNS} FROM blobs WHERE sha256 = ?1"),
                        params![sha256],
                        Blob::from_row,
                    )
                    .optional()?)
            })
            .map_err(ApiError::internal)
    }

    fn write_file(&self, sha256: &str, bytes: &[u8]) -> anyhow::Result<()> {
        use std::io::Write as _;
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let tmp = self
            .cfg
            .blob_dir
            .join(format!(".tmp-{}-{nanos}-{sha256}", std::process::id()));
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp, self.blob_path(sha256))?;
        Ok(())
    }

    /// Store bytes. Deduplicates by sha256: identical bytes refresh the existing row
    /// (`created: false`), otherwise a new row is created (`created: true`).
    ///
    /// Merge rules on an existing blob: `content_type` is always replaced; `filename`,
    /// `labels`, `owner` and `expires_at` are replaced only when supplied, otherwise the
    /// previous values are kept. `created_at` never changes.
    pub fn put(
        &self,
        bytes: &[u8],
        content_type: Option<&str>,
        filename: Option<&str>,
        labels: Option<Vec<String>>,
        ttl_seconds: Option<i64>,
        owner: Option<&str>,
    ) -> SResult<Value> {
        if bytes.is_empty() {
            return Err(ApiError::invalid("empty_body"));
        }
        let size = bytes.len() as u64;
        if size > self.cfg.max_blob_bytes {
            return Err(ApiError::too_large(size, self.cfg.max_blob_bytes));
        }
        if let Some(ttl) = ttl_seconds {
            if !(1..=MAX_TTL_SECONDS).contains(&ttl) {
                return Err(ApiError::invalid(format!(
                    "ttl_seconds must be between 1 and {MAX_TTL_SECONDS}"
                )));
            }
        }
        let content_type = normalize_content_type(content_type)?;
        let labels = match labels {
            Some(l) => Some(validate_labels(l)?),
            None => None,
        };
        let owner = validate_owner(owner)?;
        let sha = sha256_hex(bytes);
        let now = agent_infra_kit::cli::now_epoch();
        let expires_at = ttl_seconds.map(|t| now + t);
        let requested_filename = filename.map(|f| sanitize_filename(Some(f), &sha));

        let _ = self.purge(now)?;

        let existed = self.blob_path(&sha).exists();
        self.write_file(&sha, bytes)
            .map_err(|e| ApiError::internal(format!("writing blob: {e}")))?;

        let result = self.db.with(|conn| -> anyhow::Result<SResult<(bool, Blob)>> {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let previous: Option<Blob> = tx
                .query_row(
                    &format!("SELECT {SELECT_COLUMNS} FROM blobs WHERE sha256 = ?1"),
                    params![sha],
                    Blob::from_row,
                )
                .optional()?;
            let live_total: i64 =
                tx.query_row("SELECT COALESCE(SUM(size), 0) FROM blobs", [], |row| {
                    row.get(0)
                })?;
            let delta = if previous.is_some() { 0 } else { size };
            if live_total as u64 + delta > self.cfg.max_total_bytes {
                tx.rollback()?;
                return Ok(Err(ApiError::quota(live_total as u64, self.cfg.max_total_bytes)));
            }
            let created = previous.is_none();
            let blob = match previous {
                Some(prev) => Blob {
                    sha256: sha.clone(),
                    size: size as i64,
                    content_type,
                    filename: Some(
                        requested_filename
                            .clone()
                            .or(prev.filename)
                            .unwrap_or_else(|| sanitize_filename(None, &sha)),
                    ),
                    labels: labels.clone().unwrap_or(prev.labels),
                    owner: owner.clone().or(prev.owner),
                    created_at: prev.created_at,
                    expires_at: if ttl_seconds.is_some() {
                        expires_at
                    } else {
                        prev.expires_at
                    },
                },
                None => Blob {
                    sha256: sha.clone(),
                    size: size as i64,
                    content_type,
                    filename: Some(
                        requested_filename
                            .clone()
                            .unwrap_or_else(|| sanitize_filename(None, &sha)),
                    ),
                    labels: labels.clone().unwrap_or_default(),
                    owner: owner.clone(),
                    created_at: now,
                    expires_at,
                },
            };
            tx.execute(
                "INSERT INTO blobs (sha256, size, content_type, filename, labels, owner, created_at, expires_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(sha256) DO UPDATE SET
                   size = excluded.size,
                   content_type = excluded.content_type,
                   filename = excluded.filename,
                   labels = excluded.labels,
                   owner = excluded.owner,
                   expires_at = excluded.expires_at",
                params![
                    blob.sha256,
                    blob.size,
                    blob.content_type,
                    blob.filename,
                    serde_json::to_string(&blob.labels).unwrap_or_else(|_| "[]".into()),
                    blob.owner,
                    blob.created_at,
                    blob.expires_at
                ],
            )?;
            tx.commit()?;
            Ok(Ok((created, blob)))
        })
        .map_err(ApiError::internal)?;

        let (created, blob) = match result {
            Ok(v) => v,
            Err(err) => {
                if !existed {
                    let _ = std::fs::remove_file(self.blob_path(&sha));
                }
                return Err(err);
            }
        };

        let mut out = blob.to_json(&self.cfg.public_base_url);
        if let Some(obj) = out.as_object_mut() {
            obj.insert("created".into(), json!(created));
        }
        Ok(out)
    }

    /// One blob's metadata (404 when missing or expired).
    pub fn get_blob(&self, sha256: &str) -> SResult<Blob> {
        let sha = validate_sha256(sha256)?;
        let _ = self.purge(agent_infra_kit::cli::now_epoch())?;
        match self.select_one(&sha)? {
            Some(blob) => Ok(blob),
            None => Err(ApiError::not_found()),
        }
    }

    /// Metadata for one blob (404 when missing or expired).
    pub fn get_meta(&self, sha256: &str) -> SResult<Value> {
        let blob = self.get_blob(sha256)?;
        Ok(self.blob_json(&blob))
    }

    /// Metadata plus the stored bytes (404 when missing or expired).
    pub fn read(&self, sha256: &str) -> SResult<(Blob, Vec<u8>)> {
        let sha = validate_sha256(sha256)?;
        let _ = self.purge(agent_infra_kit::cli::now_epoch())?;
        let Some(blob) = self.select_one(&sha)? else {
            return Err(ApiError::not_found());
        };
        let bytes = std::fs::read(self.blob_path(&sha))
            .map_err(|e| ApiError::internal(format!("reading blob {sha}: {e}")))?;
        Ok((blob, bytes))
    }

    /// Delete a blob (bytes + row). 404 when there is nothing to delete.
    pub fn delete(&self, sha256: &str) -> SResult<Value> {
        let sha = validate_sha256(sha256)?;
        let _ = self.purge(agent_infra_kit::cli::now_epoch())?;
        let changed = self
            .db
            .with(|conn| Ok(conn.execute("DELETE FROM blobs WHERE sha256 = ?1", params![sha])?))
            .map_err(ApiError::internal)?;
        if changed == 0 {
            return Err(ApiError::not_found());
        }
        let _ = std::fs::remove_file(self.blob_path(&sha));
        Ok(json!({ "deleted": true, "sha256": sha }))
    }

    /// List blob metadata (newest first) with optional label / owner / sha-prefix filters.
    pub fn list(
        &self,
        label: Option<&str>,
        owner: Option<&str>,
        prefix: Option<&str>,
        limit: Option<u64>,
    ) -> SResult<Value> {
        let _ = self.purge(agent_infra_kit::cli::now_epoch())?;
        let limit = limit.unwrap_or(DEFAULT_LIST_LIMIT).clamp(1, MAX_LIST_LIMIT) as i64;
        let mut clauses: Vec<String> = Vec::new();
        let mut values: Vec<String> = Vec::new();
        if let Some(label) = label {
            let label = label.trim();
            if !label.is_empty() {
                clauses.push(
                    "EXISTS (SELECT 1 FROM json_each(blobs.labels) WHERE json_each.value = ?)"
                        .to_string(),
                );
                values.push(label.to_string());
            }
        }
        if let Some(owner) = owner {
            let owner = owner.trim();
            if !owner.is_empty() {
                clauses.push("owner = ?".to_string());
                values.push(owner.to_string());
            }
        }
        if let Some(prefix) = prefix {
            let prefix = prefix.trim();
            if !prefix.is_empty() {
                if prefix.len() > 64
                    || !prefix
                        .bytes()
                        .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
                {
                    return Err(ApiError::invalid(
                        "prefix must be 1-64 lowercase hex characters",
                    ));
                }
                clauses.push("sha256 LIKE ?".to_string());
                values.push(format!("{prefix}%"));
            }
        }
        let mut sql = format!("SELECT {SELECT_COLUMNS} FROM blobs");
        if !clauses.is_empty() {
            sql.push_str(" WHERE ");
            sql.push_str(&clauses.join(" AND "));
        }
        sql.push_str(" ORDER BY created_at DESC, sha256 ASC LIMIT ?");
        values.push(limit.to_string());

        let blobs = self
            .db
            .with(|conn| {
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map(params_from_iter(values.iter()), Blob::from_row)?;
                let mut out: Vec<Blob> = Vec::new();
                for row in rows {
                    out.push(row?);
                }
                Ok(out)
            })
            .map_err(ApiError::internal)?;
        let items: Vec<Value> = blobs
            .iter()
            .map(|b| b.to_json(&self.cfg.public_base_url))
            .collect();
        let count = items.len();
        Ok(json!({ "blobs": items, "count": count }))
    }

    /// Store-wide usage numbers (expired blobs are purged first).
    pub fn stats(&self) -> SResult<Value> {
        let _ = self.purge(agent_infra_kit::cli::now_epoch())?;
        let (count, total): (i64, i64) = self
            .db
            .with(|conn| {
                Ok(conn.query_row(
                    "SELECT COUNT(*), COALESCE(SUM(size), 0) FROM blobs",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?)
            })
            .map_err(ApiError::internal)?;
        Ok(json!({
            "blobs": count,
            "total_bytes": total,
            "max_total_bytes": self.cfg.max_total_bytes,
            "max_blob_bytes": self.cfg.max_blob_bytes,
        }))
    }
}

/// Convenience: the on-disk directory for a store (used by tests).
pub fn blob_dir_of(store: &Store) -> &Path {
    &store.cfg.blob_dir
}
