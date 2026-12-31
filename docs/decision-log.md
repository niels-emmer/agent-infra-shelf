# Decision log — shelf

## 2026-12-31 — initial design

- **What it is.** A content-addressed blob store for agent files: sha256 is the primary key and
  the on-disk filename. Bytes live in `BLOB_DIR` (temp file + rename), metadata in SQLite.
  Rejected: a key/value name-based store (names collide, no natural dedupe, path games).
- **Dedupe semantics.** A repeat put of the same bytes returns `created: false` and refreshes
  supplied metadata: `content_type` always replaced, `filename`/`labels`/`owner`/`expires_at`
  only when supplied, `created_at` never changes. Rejected: reject duplicate puts (callers
  cannot tell whether their metadata landed) and merge-labels-always (surprising).
- **Quota, not eviction.** A store-wide byte quota rejects new blobs (`409 quota_exceeded`);
  nothing is evicted behind the caller's back. Per-blob cap `MAX_BLOB_BYTES` (32 MiB default),
  quota `MAX_TOTAL_BYTES` (1 GiB default). Rejected: LRU eviction (silent data loss).
- **TTL.** Optional `ttl_seconds` 1..=2592000 (30 days); omitted = never expires. Expired rows
  are purged on read and by a 60 s sweep. Rejected: a global default TTL (breaks "keep this").
- **Serving safety.** Downloads are always `Content-Disposition: attachment` +
  `Content-Security-Policy: default-src 'none'; sandbox` + `nosniff`, and only an inline-safe
  content-type allow-list keeps its stored type — `text/html`, `image/svg+xml` and all XML are
  served `application/octet-stream`. Rejected: serving stored types as-is (stored XSS on the
  LAN from any token holder, and browsers ignore `attachment` for some types' sniffing).
- **Two upload routes.** `PUT /v1/blobs` for raw bytes (body cap `MAX_BLOB_BYTES + 4096`) and
  `POST /v1/blobs` for JSON base64 (body cap 2 MiB, so an MCP `put_blob` fits under a sane
  limit). Rejected: base64-only (33 % inflation plus a 44 MiB body cap for no gain).
- **`get_blob` inline cap 1 MiB.** MCP tools return JSON; inlining more than 1 MiB base64 would
  blow tool-result budgets. Larger blobs return `content_too_large` plus the download URL.
- **Filename sanitisation + sha validation.** Filenames are reduced to a safe ASCII basename
  (≤200 chars, fallback `blob-<sha8>`); sha path parameters must be exactly 64 lowercase hex
  chars (no traversal possible, no upstream encoding games).
- **Bytes write before the DB row.** File temp+rename first, then the SQLite upsert; on a quota
  or DB error a newly-written file is removed. A crash in between can leave an orphan file,
  never a row without bytes.
- **One shared bearer token, LAN-only.** Same trust model as the rest of the suite; `owner` is
  self-declared metadata, not authentication (accepted risk AR-1 in the threat model).
- **Logs.** Request logs carry method/path/status/duration only — never tokens, headers, query
  strings, bodies or blob bytes.
- **Kit.** `agent-infra-kit` `kit-v0.1.2` unchanged; shelf's larger body limits are local axum
  layers, not kit changes.
