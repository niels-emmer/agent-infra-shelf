//! MCP server implementation for shelf (rmcp `ServerHandler` + tool dispatch).

use crate::store::{Store, MAX_INLINE_BYTES};
use agent_infra_kit::args::{self, Args};
use agent_infra_kit::mcp::{err_json, ok_json, schema, tool};
use base64::Engine as _;
use rmcp::model::*;
use rmcp::service::{RequestContext, RoleServer};
use rmcp::{ErrorData, ServerHandler};
use serde_json::{json, Value};
use std::sync::Arc;

pub const HELP: &str = r#"# shelf — content-addressed blob store for agent files

Store bytes under their sha256 and hand the hash (or URL) to another agent or session.

## When to use
- WHEN a file must outlive the tool response or be shared between agents/sessions (screenshots, diagrams, PDFs, test reports, tarballs): `put_blob` and pass the `sha256` or `url`.
- WHEN you need an earlier artefact again: `get_blob` for metadata (add `include_content: true` for small files), `list_blobs` to search, `stats` for quota.
- NEVER store secrets or credential material: every token holder can read the store, and labels/filenames are not private.

## Tool flow
1. `put_blob(content_base64, filename?, content_type?, labels?, ttl_seconds?, owner?)` → blob metadata plus `created`. The same bytes always get the same sha256 (`created: false` on a repeat put; metadata is refreshed).
2. `get_blob(sha256, include_content?)` → metadata; with `include_content: true` also `content_base64` (only up to 1 MiB inline — use the HTTP `GET /v1/blobs/<sha>` for larger files).
3. `list_blobs(label?, owner?, limit?)` → metadata list, newest first.
4. `delete_blob(sha256)` → remove bytes + metadata.
5. `stats` → `{blobs, total_bytes, max_total_bytes, max_blob_bytes}`.
6. `help` — this guide.

## Rules
- Content-addressed: the sha256 is the identity; identical bytes dedupe to one blob.
- Optional `ttl_seconds` 1..=2592000; omitted = never expires.
- A byte quota rejects new bytes with `quota_exceeded`; `payload_too_large` above the per-blob cap.
- Downloads are always `Content-Disposition: attachment` + `CSP: sandbox`; HTML/SVG/XML are served as `application/octet-stream` — the store never renders.
- Large uploads use the HTTP API: `PUT /v1/blobs` (raw bytes, up to the per-blob cap).

## REST (same bearer token)
- `PUT /v1/blobs` (raw bytes) · `POST /v1/blobs` (JSON base64) · `GET /v1/blobs` (list)
- `GET|HEAD /v1/blobs/{sha256}` · `GET /v1/blobs/{sha256}/meta` · `DELETE /v1/blobs/{sha256}`
- `GET /v1/stats` · `GET /healthz` (open) · `GET /openapi.json`
"#;

#[derive(Clone)]
pub struct ShelfServer {
    pub store: Arc<Store>,
}

impl ShelfServer {
    pub fn new(store: Arc<Store>) -> Self {
        Self { store }
    }

    /// Tool definitions — shared by `tools/list` and `/openapi.json`.
    pub fn tool_defs() -> Vec<Tool> {
        vec![
            tool(
                "help",
                "Return the onboarding and usage guide for shelf.",
                schema(json!({}), &[]),
            ),
            tool(
                "put_blob",
                "Use WHEN a file must outlive the tool response or be shared between agents/sessions. Stores bytes (base64) under their sha256 and returns metadata + url; identical bytes dedupe (created:false). Never store secrets: every token holder can read the store.",
                schema(
                    json!({
                        "content_base64": {"type": "string", "description": "File bytes, standard base64"},
                        "filename": {"type": "string", "description": "Original filename (sanitised, optional)"},
                        "content_type": {"type": "string", "description": "MIME type, e.g. image/png (default application/octet-stream)"},
                        "labels": {"type": "array", "items": {"type": "string"}, "description": "Up to 20 short labels (<=64 chars each)"},
                        "ttl_seconds": {"type": "integer", "description": "Expire after N seconds (1..=2592000); omit for no expiry"},
                        "owner": {"type": "string", "description": "Who stored it (optional, <=100 chars)"}
                    }),
                    &["content_base64"],
                ),
            ),
            tool(
                "get_blob",
                "Use WHEN you need an earlier artefact again: returns metadata for a sha256; add include_content:true for small files (<=1 MiB inline, base64).",
                schema(
                    json!({
                        "sha256": {"type": "string", "description": "64 lowercase hex characters"},
                        "include_content": {"type": "boolean", "description": "Also return content_base64 (only for blobs <= 1 MiB); default false"}
                    }),
                    &["sha256"],
                ),
            ),
            tool(
                "list_blobs",
                "Use WHEN you need to find an earlier file: lists blob metadata, newest first, optionally filtered by label or owner.",
                schema(
                    json!({
                        "label": {"type": "string", "description": "Only blobs carrying this label"},
                        "owner": {"type": "string", "description": "Only blobs stored by this owner"},
                        "limit": {"type": "integer", "description": "Max rows, default 100 (cap 1000)"}
                    }),
                    &[],
                ),
            ),
            tool(
                "delete_blob",
                "Use WHEN a file is no longer needed: deletes its bytes and metadata by sha256.",
                schema(
                    json!({"sha256": {"type": "string", "description": "64 lowercase hex characters"}}),
                    &["sha256"],
                ),
            ),
            tool(
                "stats",
                "Use WHEN you need to know how full the store is: returns blob count, total bytes, quota and per-blob cap.",
                schema(json!({}), &[]),
            ),
        ]
    }

    fn arg_err(e: String) -> anyhow::Error {
        anyhow::anyhow!(e)
    }

    /// Dispatch a tool call. Public so integration tests can exercise it directly.
    pub async fn dispatch(&self, name: &str, args: &Args) -> CallToolResult {
        match self.dispatch_inner(name, args).await {
            Ok(value) => ok_json(value),
            Err(err) => err_json(err.to_string()),
        }
    }

    async fn dispatch_inner(&self, name: &str, args: &Args) -> anyhow::Result<Value> {
        match name {
            "help" => Ok(json!({ "help": HELP })),
            "put_blob" => {
                let encoded = args::require_str(args, "content_base64").map_err(Self::arg_err)?;
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(encoded.as_bytes())
                    .map_err(|_| Self::arg_err("content_base64 must be valid base64".into()))?;
                let filename = args::opt_str(args, "filename").map_err(Self::arg_err)?;
                let content_type = args::opt_str(args, "content_type").map_err(Self::arg_err)?;
                let labels = args::opt_string_list(args, "labels").map_err(Self::arg_err)?;
                let ttl = args::opt_u64(args, "ttl_seconds")
                    .map_err(Self::arg_err)?
                    .map(|v| v as i64);
                let owner = args::opt_str(args, "owner").map_err(Self::arg_err)?;
                self.store
                    .put(
                        &bytes,
                        content_type.as_deref(),
                        filename.as_deref(),
                        labels,
                        ttl,
                        owner.as_deref(),
                    )
                    .map_err(|e| anyhow::anyhow!(e.to_string()))
            }
            "get_blob" => {
                let sha256 = args::require_str(args, "sha256").map_err(Self::arg_err)?;
                let include = args::opt_bool(args, "include_content")
                    .map_err(Self::arg_err)?
                    .unwrap_or(false);
                if !include {
                    return self
                        .store
                        .get_meta(&sha256)
                        .map_err(|e| anyhow::anyhow!(e.to_string()));
                }
                let (blob, bytes) = self
                    .store
                    .read(&sha256)
                    .map_err(|e| anyhow::anyhow!(e.to_string()))?;
                if bytes.len() as u64 > MAX_INLINE_BYTES {
                    let url = self.store.blob_json(&blob)["url"]
                        .as_str()
                        .unwrap_or("")
                        .to_string();
                    return Err(anyhow::anyhow!(
                        "content_too_large ({} bytes > {} inline limit); fetch {} with curl and the bearer token",
                        bytes.len(),
                        MAX_INLINE_BYTES,
                        url
                    ));
                }
                let mut out = self.store.blob_json(&blob);
                if let Some(obj) = out.as_object_mut() {
                    obj.insert(
                        "content_base64".into(),
                        json!(base64::engine::general_purpose::STANDARD.encode(&bytes)),
                    );
                    obj.insert("encoding".into(), json!("base64"));
                }
                Ok(out)
            }
            "list_blobs" => {
                let label = args::opt_str(args, "label").map_err(Self::arg_err)?;
                let owner = args::opt_str(args, "owner").map_err(Self::arg_err)?;
                let limit = args::opt_u64(args, "limit").map_err(Self::arg_err)?;
                self.store
                    .list(label.as_deref(), owner.as_deref(), None, limit)
                    .map_err(|e| anyhow::anyhow!(e.to_string()))
            }
            "delete_blob" => {
                let sha256 = args::require_str(args, "sha256").map_err(Self::arg_err)?;
                self.store
                    .delete(&sha256)
                    .map_err(|e| anyhow::anyhow!(e.to_string()))
            }
            "stats" => self
                .store
                .stats()
                .map_err(|e| anyhow::anyhow!(e.to_string())),
            other => Err(anyhow::anyhow!("unknown tool: {other}")),
        }
    }
}

impl ServerHandler for ShelfServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("shelf", env!("CARGO_PKG_VERSION")))
            .with_instructions(
                "Content-addressed blob store for agent files. Call `help` first. Use WHEN a file must outlive a tool response or be shared between agents/sessions: `put_blob` returns a sha256 and url; `get_blob` fetches metadata (or content for small files); `list_blobs`/`stats` to browse; `delete_blob` to remove. Never store secrets — every token holder can read the store.",
            )
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(Self::tool_defs()))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let args = request.arguments.unwrap_or_default();
        let result = self.dispatch(&request.name, &args).await;
        Ok(result.into())
    }
}
