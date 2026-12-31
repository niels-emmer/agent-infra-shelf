//! HTTP + MCP router for shelf: /healthz, /openapi.json, /mcp and the /v1 REST API.

use crate::server::ShelfServer;
use crate::store::{served_content_type, ApiError, Blob, Store};
use agent_infra_kit::args::{self, Args};
use agent_infra_kit::http;
use agent_infra_kit::mcp::RequestAuth;
use agent_infra_kit::openapi::build_openapi;
use axum::body::{Body, Bytes};
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Json, Response};
use axum::routing::{any, get};
use axum::{middleware, Router};
use base64::Engine as _;
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::StreamableHttpService;
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Instant;
use tower::Service;
use tower_http::limit::RequestBodyLimitLayer;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Maximum size of a JSON (`content_base64`) upload body (2 MiB).
pub const MAX_JSON_BODY_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Clone)]
pub struct AppState {
    pub store: Arc<Store>,
    pub token: Arc<String>,
    pub started: Instant,
    pub openapi: Arc<Value>,
    pub mcp: StreamableHttpService<ShelfServer, LocalSessionManager>,
}

/// Build the state (openapi document, MCP service) from the store and token.
pub fn build_state(store: Arc<Store>, token: String, public_base_url: &str) -> AppState {
    let server_store = store.clone();
    let mcp = StreamableHttpService::new(
        move || Ok(ShelfServer::new(server_store.clone())),
        Arc::new(LocalSessionManager::default()),
        http::streamable_config(&[]),
    );
    let openapi = build_openapi(
        "shelf",
        VERSION,
        "Content-addressed blob store for agent files. MCP (Streamable HTTP, JSON-RPC 2.0) at POST /mcp; everything except GET /healthz requires a bearer token. The x-mcp-tools extension lists the MCP tools and their JSON Schemas.",
        public_base_url,
        &ShelfServer::tool_defs(),
        api_paths(),
    );
    AppState {
        store,
        token: Arc::new(token),
        started: Instant::now(),
        openapi: Arc::new(openapi),
        mcp,
    }
}

/// Build the axum application.
pub fn build_router(state: AppState) -> Router {
    let upload_limit = (state.store.max_blob_bytes() + 4096) as usize;
    let core = Router::new()
        .route("/healthz", get(healthz))
        .route("/openapi.json", get(openapi_handler))
        .route("/", get(root))
        .route("/mcp", any(mcp_handler))
        .route(
            "/v1/blobs/{sha256}",
            get(download).head(head_download).delete(delete_blob),
        )
        .route("/v1/blobs/{sha256}/meta", get(get_meta))
        .route("/v1/stats", get(stats))
        .layer(RequestBodyLimitLayer::new(1024 * 1024));
    let uploads = Router::new()
        .route("/v1/blobs", get(list_blobs).put(put_raw).post(put_json))
        .layer(RequestBodyLimitLayer::new(upload_limit));
    core.merge(uploads)
        .layer(middleware::from_fn(http::security_headers))
        .with_state(state)
}

fn api_paths() -> Value {
    json!({
        "/v1/blobs": {
            "get": {
                "summary": "List blobs (query: label, owner, prefix, limit)",
                "responses": {"200": {"description": "Blob metadata list"}, "401": {"description": "Unauthorized"}}
            },
            "put": {
                "summary": "Upload raw bytes (headers: Content-Type, X-Shelf-Filename, X-Shelf-Labels, X-Shelf-TTL-Seconds, X-Shelf-Owner)",
                "requestBody": {"content": {"application/octet-stream": {"schema": {"type": "string", "format": "binary"}}}},
                "responses": {"201": {"description": "Created"}, "200": {"description": "Deduplicated (metadata refreshed)"}, "401": {"description": "Unauthorized"}, "409": {"description": "Quota exceeded"}, "413": {"description": "Payload too large"}}
            },
            "post": {
                "summary": "Upload JSON base64: {content_base64, filename?, content_type?, labels?, ttl_seconds?, owner?} (body cap 2 MiB)",
                "responses": {"201": {"description": "Created"}, "200": {"description": "Deduplicated"}, "400": {"description": "Invalid request"}, "409": {"description": "Quota exceeded"}, "413": {"description": "Payload too large"}}
            }
        },
        "/v1/blobs/{sha256}": {
            "get": {"summary": "Download a blob (attachment; safe content type only)", "responses": {"200": {"description": "Blob bytes"}, "404": {"description": "Not found"}}},
            "head": {"summary": "Blob headers only", "responses": {"200": {"description": "Headers"}, "404": {"description": "Not found"}}},
            "delete": {"summary": "Delete a blob (bytes + metadata)", "responses": {"200": {"description": "Deleted"}, "404": {"description": "Not found"}}}
        },
        "/v1/blobs/{sha256}/meta": {
            "get": {"summary": "Blob metadata JSON (no content)", "responses": {"200": {"description": "Metadata"}, "404": {"description": "Not found"}}}
        },
        "/v1/stats": {
            "get": {"summary": "Store usage: {blobs, total_bytes, max_total_bytes, max_blob_bytes}", "responses": {"200": {"description": "Stats"}}}
        }
    })
}

async fn healthz(State(st): State<AppState>) -> Json<Value> {
    Json(http::health_json(VERSION, st.started.elapsed()))
}

async fn openapi_handler(State(st): State<AppState>, headers: HeaderMap) -> Response {
    if !http::authorized(&headers, &st.token) {
        return http::unauthorized();
    }
    Json((*st.openapi).clone()).into_response()
}

async fn root(State(st): State<AppState>, headers: HeaderMap) -> Response {
    if !http::authorized(&headers, &st.token) {
        return http::unauthorized();
    }
    Json(json!({
        "service": "shelf",
        "version": VERSION,
        "description": "Content-addressed blob store for agent files",
        "docs": "https://github.com/niels-emmer/agent-infra-shelf/blob/main/API.md",
        "mcp": "/mcp",
        "openapi": "/openapi.json",
        "health": "/healthz"
    }))
    .into_response()
}

async fn mcp_handler(
    State(st): State<AppState>,
    headers: HeaderMap,
    mut req: axum::extract::Request,
) -> Response {
    if !http::authorized(&headers, &st.token) {
        return http::unauthorized();
    }
    req.extensions_mut()
        .insert(RequestAuth("default".to_string()));
    let mut service = st.mcp.clone();
    match service.call(req).await {
        Ok(resp) => resp.into_response(),
        Err(err) => {
            tracing::error!(%err, "mcp service error");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": "internal error"})),
            )
                .into_response()
        }
    }
}

fn api_error(err: ApiError) -> Response {
    let status = StatusCode::from_u16(err.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (status, Json(err.payload)).into_response()
}

fn header_value(headers: &HeaderMap, name: &str) -> Result<Option<String>, ApiError> {
    match headers.get(name) {
        None => Ok(None),
        Some(value) => match value.to_str() {
            Ok(text) => Ok(Some(text.to_string())),
            Err(_) => Err(ApiError::invalid(format!(
                "header {name} is not valid UTF-8"
            ))),
        },
    }
}

fn blob_response(blob: &Blob, body: Option<Vec<u8>>) -> Response {
    let filename = blob
        .filename
        .clone()
        .unwrap_or_else(|| format!("blob-{}", &blob.sha256[..8]));
    let served = served_content_type(&blob.content_type);
    let disposition = format!("attachment; filename=\"{filename}\"");
    let builder = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, served)
        .header(header::CONTENT_DISPOSITION, disposition)
        .header(header::CONTENT_LENGTH, blob.size.to_string())
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(
            header::CONTENT_SECURITY_POLICY,
            "default-src 'none'; sandbox",
        )
        .header(header::ETAG, format!("\"{}\"", blob.sha256));
    match builder.body(body.map(Body::from).unwrap_or_else(Body::empty)) {
        Ok(resp) => resp,
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn download(
    State(st): State<AppState>,
    Path(sha256): Path<String>,
    headers: HeaderMap,
) -> Response {
    if !http::authorized(&headers, &st.token) {
        return http::unauthorized();
    }
    match st.store.read(&sha256) {
        Ok((blob, bytes)) => blob_response(&blob, Some(bytes)),
        Err(err) => api_error(err),
    }
}

async fn head_download(
    State(st): State<AppState>,
    Path(sha256): Path<String>,
    headers: HeaderMap,
) -> Response {
    if !http::authorized(&headers, &st.token) {
        return http::unauthorized();
    }
    match st.store.get_blob(&sha256) {
        Ok(blob) => blob_response(&blob, None),
        Err(err) => api_error(err),
    }
}

async fn get_meta(
    State(st): State<AppState>,
    Path(sha256): Path<String>,
    headers: HeaderMap,
) -> Response {
    if !http::authorized(&headers, &st.token) {
        return http::unauthorized();
    }
    match st.store.get_meta(&sha256) {
        Ok(value) => Json(value).into_response(),
        Err(err) => api_error(err),
    }
}

async fn delete_blob(
    State(st): State<AppState>,
    Path(sha256): Path<String>,
    headers: HeaderMap,
) -> Response {
    if !http::authorized(&headers, &st.token) {
        return http::unauthorized();
    }
    match st.store.delete(&sha256) {
        Ok(value) => Json(value).into_response(),
        Err(err) => api_error(err),
    }
}

async fn stats(State(st): State<AppState>, headers: HeaderMap) -> Response {
    if !http::authorized(&headers, &st.token) {
        return http::unauthorized();
    }
    match st.store.stats() {
        Ok(value) => Json(value).into_response(),
        Err(err) => api_error(err),
    }
}

#[derive(Deserialize)]
struct ListQuery {
    label: Option<String>,
    owner: Option<String>,
    prefix: Option<String>,
    limit: Option<u64>,
}

async fn list_blobs(
    State(st): State<AppState>,
    Query(q): Query<ListQuery>,
    headers: HeaderMap,
) -> Response {
    if !http::authorized(&headers, &st.token) {
        return http::unauthorized();
    }
    match st.store.list(
        q.label.as_deref(),
        q.owner.as_deref(),
        q.prefix.as_deref(),
        q.limit,
    ) {
        Ok(value) => Json(value).into_response(),
        Err(err) => api_error(err),
    }
}

fn put_raw_inner(
    st: &AppState,
    headers: &HeaderMap,
    body: &[u8],
) -> Result<(StatusCode, Value), ApiError> {
    let content_type = header_value(headers, "content-type")?;
    let filename = header_value(headers, "x-shelf-filename")?;
    let labels = header_value(headers, "x-shelf-labels")?.map(|raw| {
        raw.split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
    });
    let ttl_seconds = match header_value(headers, "x-shelf-ttl-seconds")? {
        Some(raw) => Some(
            raw.trim()
                .parse::<i64>()
                .map_err(|_| ApiError::invalid("X-Shelf-TTL-Seconds must be an integer"))?,
        ),
        None => None,
    };
    let owner = header_value(headers, "x-shelf-owner")?;
    let value = st.store.put(
        body,
        content_type.as_deref(),
        filename.as_deref(),
        labels,
        ttl_seconds,
        owner.as_deref(),
    )?;
    let status = if value["created"] == Value::Bool(true) {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((status, value))
}

async fn put_raw(State(st): State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    if !http::authorized(&headers, &st.token) {
        return http::unauthorized();
    }
    match put_raw_inner(&st, &headers, &body) {
        Ok((status, value)) => (status, Json(value)).into_response(),
        Err(err) => api_error(err),
    }
}

fn put_json_inner(st: &AppState, body: &[u8]) -> Result<(StatusCode, Value), ApiError> {
    if body.len() as u64 > MAX_JSON_BODY_BYTES {
        return Err(ApiError::simple(
            413,
            "payload_too_large",
            format!("JSON upload body exceeds {MAX_JSON_BODY_BYTES} bytes; use PUT /v1/blobs"),
        ));
    }
    let value: Value =
        serde_json::from_slice(body).map_err(|_| ApiError::invalid("body must be valid JSON"))?;
    let obj = value
        .as_object()
        .ok_or_else(|| ApiError::invalid("body must be a JSON object"))?;
    let args: Args = obj.clone();
    let encoded = args::require_str(&args, "content_base64").map_err(ApiError::invalid)?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded.as_bytes())
        .map_err(|_| ApiError::invalid("content_base64 must be valid base64"))?;
    let filename = args::opt_str(&args, "filename").map_err(ApiError::invalid)?;
    let content_type = args::opt_str(&args, "content_type").map_err(ApiError::invalid)?;
    let labels = args::opt_string_list(&args, "labels").map_err(ApiError::invalid)?;
    let ttl_seconds = args::opt_u64(&args, "ttl_seconds")
        .map_err(ApiError::invalid)?
        .map(|v| v as i64);
    let owner = args::opt_str(&args, "owner").map_err(ApiError::invalid)?;
    let out = st.store.put(
        &bytes,
        content_type.as_deref(),
        filename.as_deref(),
        labels,
        ttl_seconds,
        owner.as_deref(),
    )?;
    let status = if out["created"] == Value::Bool(true) {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((status, out))
}

async fn put_json(State(st): State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    if !http::authorized(&headers, &st.token) {
        return http::unauthorized();
    }
    match put_json_inner(&st, &body) {
        Ok((status, value)) => (status, Json(value)).into_response(),
        Err(err) => api_error(err),
    }
}
