//! MCP dispatch-layer integration tests (real SQLite + temp blob dir, no mocks).

use agent_infra_kit::sqlite::Db;
use base64::Engine as _;
use rmcp::model::CallToolResult;
use rmcp::ServerHandler;
use serde_json::{json, Map, Value};
use shelf::server::{ShelfServer, HELP};
use shelf::store::{Store, StoreConfig};
use std::collections::BTreeSet;
use std::sync::Arc;

fn server_with(max_blob: u64, max_total: u64) -> (ShelfServer, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = Db::open(dir.path().join("shelf.db")).expect("open db");
    let store = Store::new(
        db,
        StoreConfig {
            blob_dir: dir.path().join("blobs"),
            max_blob_bytes: max_blob,
            max_total_bytes: max_total,
            public_base_url: "http://192.0.2.10:8795".into(),
        },
    )
    .expect("store");
    (ShelfServer::new(Arc::new(store)), dir)
}

fn server() -> (ShelfServer, tempfile::TempDir) {
    server_with(2 * 1024 * 1024, 8 * 1024 * 1024)
}

fn as_args(v: Value) -> Map<String, Value> {
    v.as_object().cloned().unwrap_or_default()
}

fn structured(result: CallToolResult) -> Value {
    result
        .structured_content
        .unwrap_or_else(|| json!({"error": "no structured content"}))
}

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

#[test]
fn tool_defs_cover_the_public_surface() {
    let names: BTreeSet<String> = ShelfServer::tool_defs()
        .iter()
        .map(|t| t.name.to_string())
        .collect();
    let expected: BTreeSet<String> = [
        "help",
        "put_blob",
        "get_blob",
        "list_blobs",
        "delete_blob",
        "stats",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    assert_eq!(names, expected);
}

#[test]
fn usage_contract_triggers_are_present() {
    let (server, _dir) = server();
    let instructions = server
        .get_info()
        .instructions
        .expect("server instructions set");
    for phrase in [
        "WHEN a file must outlive",
        "put_blob",
        "get_blob",
        "Never store secrets",
    ] {
        assert!(
            instructions.contains(phrase),
            "instructions missing {phrase:?}: {instructions}"
        );
    }

    let defs = ShelfServer::tool_defs();
    let desc = |name: &str| {
        defs.iter()
            .find(|t| t.name == name)
            .and_then(|t| t.description.as_deref())
            .unwrap_or("")
            .to_string()
    };
    assert!(desc("put_blob").contains("WHEN a file must outlive"));
    assert!(desc("put_blob").contains("Never store secrets"));
    assert!(desc("get_blob").contains("include_content"));
    assert!(desc("list_blobs").contains("newest first"));
    assert!(desc("delete_blob").contains("sha256"));
    assert!(desc("stats").contains("quota"));

    assert!(HELP.contains("## When to use"));
    assert!(HELP.contains("NEVER store secrets"));
    assert!(HELP.contains("## Tool flow"));
    assert!(HELP.contains("## Rules"));
}

#[tokio::test]
async fn dispatch_put_get_list_delete_stats() {
    let (server, _dir) = server();

    let help = structured(server.dispatch("help", &as_args(json!({}))).await);
    assert!(help["help"].as_str().unwrap_or("").contains("shelf"));

    let content = b"a tiny shelf test file".to_vec();
    let put = structured(
        server
            .dispatch(
                "put_blob",
                &as_args(json!({
                    "content_base64": b64(&content),
                    "filename": "notes.txt",
                    "content_type": "text/plain",
                    "labels": ["test", "demo"],
                    "owner": "alice"
                })),
            )
            .await,
    );
    let sha = put["sha256"].as_str().expect("sha256").to_string();
    assert_eq!(put["created"], true);
    assert_eq!(put["labels"][0], "test");
    assert_eq!(put["content_type"], "text/plain");

    let duplicate = structured(
        server
            .dispatch(
                "put_blob",
                &as_args(json!({"content_base64": b64(&content)})),
            )
            .await,
    );
    assert_eq!(duplicate["sha256"], sha);
    assert_eq!(duplicate["created"], false);

    let meta = structured(
        server
            .dispatch("get_blob", &as_args(json!({"sha256": sha})))
            .await,
    );
    assert_eq!(meta["size"], content.len() as u64);
    assert!(meta.get("content_base64").is_none());

    let with_content = structured(
        server
            .dispatch(
                "get_blob",
                &as_args(json!({"sha256": sha, "include_content": true})),
            )
            .await,
    );
    assert_eq!(with_content["content_base64"], b64(&content));
    assert_eq!(with_content["encoding"], "base64");

    let listed = structured(
        server
            .dispatch("list_blobs", &as_args(json!({"label": "test"})))
            .await,
    );
    assert_eq!(listed["count"], 1);
    assert_eq!(listed["blobs"][0]["sha256"], sha);

    let stats = structured(server.dispatch("stats", &as_args(json!({}))).await);
    assert_eq!(stats["blobs"], 1);
    assert_eq!(stats["total_bytes"], content.len() as u64);

    let deleted = structured(
        server
            .dispatch("delete_blob", &as_args(json!({"sha256": sha})))
            .await,
    );
    assert_eq!(deleted["deleted"], true);

    let stats_after = structured(server.dispatch("stats", &as_args(json!({}))).await);
    assert_eq!(stats_after["blobs"], 0);
}

#[tokio::test]
async fn dispatch_errors_are_structured() {
    let (server, _dir) = server();

    let unknown = server.dispatch("nope", &as_args(json!({}))).await;
    assert_eq!(unknown.is_error, Some(true));
    assert!(structured(unknown)["error"]
        .as_str()
        .unwrap_or("")
        .contains("unknown tool"));

    let missing = structured(server.dispatch("put_blob", &as_args(json!({}))).await);
    assert!(missing["error"]
        .as_str()
        .unwrap_or("")
        .contains("content_base64"));

    let bad_b64 = structured(
        server
            .dispatch(
                "put_blob",
                &as_args(json!({"content_base64": "not base64!!"})),
            )
            .await,
    );
    assert!(bad_b64["error"]
        .as_str()
        .unwrap_or("")
        .contains("valid base64"));

    let bad_sha = structured(
        server
            .dispatch("get_blob", &as_args(json!({"sha256": "nope"})))
            .await,
    );
    assert!(bad_sha["error"].as_str().unwrap_or("").contains("sha256"));

    let not_found = structured(
        server
            .dispatch("get_blob", &as_args(json!({"sha256": "0".repeat(64)})))
            .await,
    );
    assert!(not_found["error"]
        .as_str()
        .unwrap_or("")
        .contains("not_found"));

    let bad_ttl = structured(
        server
            .dispatch(
                "put_blob",
                &as_args(json!({"content_base64": b64(b"x"), "ttl_seconds": 0})),
            )
            .await,
    );
    assert!(bad_ttl["error"]
        .as_str()
        .unwrap_or("")
        .contains("ttl_seconds"));
}

#[tokio::test]
async fn get_blob_refuses_to_inline_oversize_content() {
    let (server, _dir) = server_with(2 * 1024 * 1024, 8 * 1024 * 1024);
    let big = vec![b'a'; 1024 * 1024 + 16];
    let put = structured(
        server
            .dispatch(
                "put_blob",
                &as_args(json!({"content_base64": b64(&big), "content_type": "text/plain"})),
            )
            .await,
    );
    let sha = put["sha256"].as_str().expect("sha").to_string();

    // Metadata only always works.
    let meta = structured(
        server
            .dispatch("get_blob", &as_args(json!({"sha256": sha})))
            .await,
    );
    assert_eq!(meta["size"], big.len() as u64);

    let inline = structured(
        server
            .dispatch(
                "get_blob",
                &as_args(json!({"sha256": sha, "include_content": true})),
            )
            .await,
    );
    assert!(inline["error"]
        .as_str()
        .unwrap_or("")
        .contains("content_too_large"));
}
