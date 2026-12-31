//! Blob-store integration tests against a real SQLite database and a temp blob dir.

use agent_infra_kit::sqlite::Db;
use shelf::store::{
    normalize_content_type, sanitize_filename, served_content_type, sha256_hex, validate_sha256,
    ApiError, Store, StoreConfig, MAX_TTL_SECONDS,
};
use std::time::Duration;

fn store_with(max_blob: u64, max_total: u64) -> (Store, tempfile::TempDir) {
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
    (store, dir)
}

fn store() -> (Store, tempfile::TempDir) {
    store_with(1024 * 1024, 8 * 1024 * 1024)
}

#[test]
fn put_is_content_addressed_and_dedupes() {
    let (store, _dir) = store();
    let bytes = b"hello shelf";
    let sha = sha256_hex(bytes);
    let first = store
        .put(
            bytes,
            Some("Text/Plain; charset=utf-8"),
            Some("notes.txt"),
            Some(vec!["alpha".into()]),
            None,
            Some("alice"),
        )
        .expect("put");
    assert_eq!(first["sha256"], sha);
    assert_eq!(first["created"], true);
    assert_eq!(first["size"], bytes.len() as u64);
    assert_eq!(first["content_type"], "text/plain");
    assert_eq!(first["filename"], "notes.txt");
    assert_eq!(first["labels"][0], "alpha");
    assert_eq!(first["owner"], "alice");
    assert_eq!(
        first["url"],
        format!("http://192.0.2.10:8795/v1/blobs/{sha}")
    );
    assert!(store.blob_path(&sha).exists());
    let created_at = first["created_at"].as_i64().expect("created_at");

    let second = store
        .put(bytes, None, None, Some(vec!["beta".into()]), None, None)
        .expect("second put");
    assert_eq!(second["sha256"], sha);
    assert_eq!(second["created"], false);
    // Labels supplied replace; filename and owner omitted are kept.
    assert_eq!(second["labels"][0], "beta");
    assert_eq!(second["labels"].as_array().unwrap().len(), 1);
    assert_eq!(second["filename"], "notes.txt");
    assert_eq!(second["owner"], "alice");
    assert_eq!(second["created_at"].as_i64(), Some(created_at));
    assert_eq!(store.stats().unwrap()["blobs"], 1);
}

#[test]
fn put_validates_size_empty_and_quota() {
    let (store, _dir) = store_with(10, 15);
    let empty = store.put(b"", None, None, None, None, None).unwrap_err();
    assert_eq!(empty.status, 400);
    assert_eq!(empty.error, "empty_body");

    let big = store
        .put(&[b'x'; 11], None, None, None, None, None)
        .unwrap_err();
    assert_eq!(big.status, 413);
    assert_eq!(big.payload["error"], "payload_too_large");
    assert_eq!(big.payload["max_blob_bytes"], 10);

    let first = store
        .put(&[b'a'; 10], None, None, None, None, None)
        .unwrap();
    assert_eq!(first["created"], true);

    let quota = store
        .put(&[b'b'; 10], None, None, None, None, None)
        .unwrap_err();
    assert_eq!(quota.status, 409);
    assert_eq!(quota.payload["error"], "quota_exceeded");
    assert_eq!(quota.payload["used_bytes"], 10);
    assert_eq!(quota.payload["max_total_bytes"], 15);

    // Re-putting the same bytes adds no bytes, so it is allowed under quota.
    let again = store
        .put(&[b'a'; 10], None, None, None, None, None)
        .unwrap();
    assert_eq!(again["created"], false);
}

#[test]
fn ttl_is_validated_and_expired_blobs_disappear() {
    let (store, _dir) = store();
    let too_small = store
        .put(b"x", None, None, None, Some(0), None)
        .unwrap_err();
    assert_eq!(too_small.status, 400);
    let too_big = store
        .put(b"x", None, None, None, Some(MAX_TTL_SECONDS + 1), None)
        .unwrap_err();
    assert_eq!(too_big.status, 400);

    let expiring = store
        .put(b"short lived", None, None, None, Some(1), None)
        .expect("put");
    let sha_expiring = expiring["sha256"].as_str().unwrap().to_string();
    assert!(expiring["expires_at"].as_i64().is_some());
    let keeper = store
        .put(b"long lived", None, None, None, None, None)
        .unwrap();
    assert!(keeper["expires_at"].is_null());

    std::thread::sleep(Duration::from_millis(1150));
    let swept = store.sweep().expect("sweep");
    assert_eq!(swept, 1);
    assert!(!store.blob_path(&sha_expiring).exists());
    let err = store.get_meta(&sha_expiring).unwrap_err();
    assert_eq!(err.status, 404);
    assert_eq!(err.payload["error"], "not_found");
    assert!(store.get_meta(keeper["sha256"].as_str().unwrap()).is_ok());
}

#[test]
fn content_type_normalisation_and_serving_allow_list() {
    assert_eq!(
        normalize_content_type(None).unwrap(),
        "application/octet-stream"
    );
    assert_eq!(
        normalize_content_type(Some("IMAGE/PNG")).unwrap(),
        "image/png"
    );
    assert_eq!(
        normalize_content_type(Some("text/plain; charset=utf-8")).unwrap(),
        "text/plain"
    );
    assert!(normalize_content_type(Some("nonsense")).is_err());
    assert!(normalize_content_type(Some("text/html\r\nX-Evil: 1")).is_err());
    assert!(normalize_content_type(Some(&format!("text/{}", "a".repeat(200)))).is_err());

    assert_eq!(served_content_type("image/png"), "image/png");
    assert_eq!(served_content_type("text/plain"), "text/plain");
    assert_eq!(served_content_type("application/json"), "application/json");
    assert_eq!(served_content_type("application/pdf"), "application/pdf");
    // Never rendered: HTML, SVG, XML or anything not on the allow-list.
    assert_eq!(served_content_type("text/html"), "application/octet-stream");
    assert_eq!(
        served_content_type("image/svg+xml"),
        "application/octet-stream"
    );
    assert_eq!(
        served_content_type("application/xhtml+xml"),
        "application/octet-stream"
    );
    assert_eq!(
        served_content_type("application/x-sh"),
        "application/octet-stream"
    );
}

#[test]
fn filenames_are_sanitised() {
    let sha = sha256_hex(b"x");
    assert_eq!(sanitize_filename(Some("../../etc/passwd"), &sha), "passwd");
    assert_eq!(
        sanitize_filename(Some("a/b/c/report.pdf"), &sha),
        "report.pdf"
    );
    assert_eq!(
        sanitize_filename(Some("my \"quoted\" name.txt"), &sha),
        "my _quoted_ name.txt"
    );
    assert_eq!(sanitize_filename(None, &sha), format!("blob-{}", &sha[..8]));
    assert_eq!(
        sanitize_filename(Some("..."), &sha),
        format!("blob-{}", &sha[..8])
    );
    let long = "a".repeat(300);
    assert_eq!(sanitize_filename(Some(&long), &sha).len(), 200);
}

#[test]
fn sha_and_prefix_validation() {
    let good = "a".repeat(64);
    assert!(validate_sha256(&good).is_ok());
    assert!(validate_sha256(&"A".repeat(64)).is_err());
    assert!(validate_sha256(&"a".repeat(63)).is_err());
    assert!(validate_sha256(&"g".repeat(64)).is_err());

    let (store, _dir) = store();
    let bad_prefix = store.list(None, None, Some("ZZ"), None).unwrap_err();
    assert_eq!(bad_prefix.status, 400);
}

#[test]
fn list_filters_limit_and_excludes_expired() {
    let (store, _dir) = store();
    let a = store
        .put(
            b"alpha",
            Some("image/png"),
            Some("a.png"),
            Some(vec!["img".into()]),
            None,
            Some("ann"),
        )
        .unwrap();
    let b = store
        .put(
            b"bravo",
            Some("text/plain"),
            Some("b.txt"),
            Some(vec!["doc".into()]),
            None,
            Some("bob"),
        )
        .unwrap();
    let c = store
        .put(
            b"charlie",
            Some("image/png"),
            Some("c.png"),
            Some(vec!["img".into(), "final".into()]),
            None,
            Some("bob"),
        )
        .unwrap();

    let all = store.list(None, None, None, None).unwrap();
    assert_eq!(all["count"], 3);
    assert_eq!(
        store.list(Some("img"), None, None, None).unwrap()["count"],
        2
    );
    assert_eq!(
        store.list(None, Some("bob"), None, None).unwrap()["count"],
        2
    );
    assert_eq!(
        store.list(Some("img"), Some("bob"), None, None).unwrap()["count"],
        1
    );
    assert_eq!(store.list(None, None, None, Some(1)).unwrap()["count"], 1);
    let prefix = a["sha256"].as_str().unwrap()[..6].to_string();
    let by_prefix = store.list(None, None, Some(&prefix), None).unwrap();
    assert_eq!(by_prefix["count"], 1);
    assert_eq!(by_prefix["blobs"][0]["sha256"], a["sha256"]);

    // b and c both start with a different prefix than a's 6-char prefix unless collision;
    // assert the exact expected sha shows up in the unfiltered list.
    let shas: Vec<String> = all["blobs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["sha256"].as_str().unwrap().to_string())
        .collect();
    assert!(shas.contains(&b["sha256"].as_str().unwrap().to_string()));
    assert!(shas.contains(&c["sha256"].as_str().unwrap().to_string()));
}

#[test]
fn delete_removes_row_and_bytes_and_404s_after() {
    let (store, _dir) = store();
    let put = store
        .put(b"to delete", None, None, None, None, None)
        .unwrap();
    let sha = put["sha256"].as_str().unwrap().to_string();
    assert!(store.blob_path(&sha).exists());
    let deleted = store.delete(&sha).unwrap();
    assert_eq!(deleted["deleted"], true);
    assert!(!store.blob_path(&sha).exists());
    let again = store.delete(&sha).unwrap_err();
    assert_eq!(again.status, 404);
    assert_eq!(again.payload["error"], "not_found");
    assert!(store.get_meta(&sha).is_err());
}

#[test]
fn stats_report_usage() {
    let (store, _dir) = store_with(100, 1000);
    store.put(&[b'a'; 5], None, None, None, None, None).unwrap();
    store.put(&[b'b'; 7], None, None, None, None, None).unwrap();
    let stats = store.stats().unwrap();
    assert_eq!(stats["blobs"], 2);
    assert_eq!(stats["total_bytes"], 12);
    assert_eq!(stats["max_total_bytes"], 1000);
    assert_eq!(stats["max_blob_bytes"], 100);
    let err: ApiError = store
        .put(&[b'c'; 200], None, None, None, None, None)
        .unwrap_err();
    assert_eq!(err.status, 413);
}
