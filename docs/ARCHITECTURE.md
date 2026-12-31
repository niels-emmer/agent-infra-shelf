# Architecture

```
agent client ──POST /mcp (bearer)──┐
CLI / script ──/v1 (bearer)────────┤  axum app (src/app.rs)
                                   ├─ /healthz  (open)
                                   ├─ /openapi.json, /  (bearer)
                                   ├─ /v1/blobs… (bearer; upload routes have a larger body cap)
                                   └─ /mcp  →  StreamableHttpService<ShelfServer>  (rmcp)
                                                    │
                                              ShelfServer::dispatch  (src/server.rs)
                                                    │
                                              Store (src/store.rs)
                                                ├─ SQLite /data/shelf.db   (metadata)
                                                └─ /data/blobs/<sha256>    (bytes)
```

- **Store**: one `rusqlite::Connection` behind a mutex (single writer). Every public method
  purges expired rows first (and removes their files); a background sweep runs every 60 s.
  `put` writes the bytes to a temp file and renames them into place, then upserts the row in
  a `BEGIN IMMEDIATE` transaction (quota check + dedupe decision in the same transaction).
- **Content addressing**: the sha256 of the bytes is the primary key and the filename on disk.
  A repeat put of the same bytes refreshes metadata (`created: false`) and adds no quota bytes.
- **Quota**: `SUM(size)` over live rows plus the new blob's size must stay within
  `MAX_TOTAL_BYTES`, else `409 quota_exceeded`. A blob larger than `MAX_BLOB_BYTES` is
  `413 payload_too_large`.
- **Serving**: `GET /v1/blobs/{sha}` reads metadata + bytes and responds with
  `Content-Disposition: attachment`, `Content-Security-Policy: default-src 'none'; sandbox`,
  `X-Content-Type-Options: nosniff` and an `ETag` equal to the sha256. Only inline-safe types
  keep their stored content type; everything else is served `application/octet-stream`.
- **MCP**: the stateless rmcp `StreamableHttpService` gets a fresh `ShelfServer` per request;
  the bearer check runs in the axum handler; `RequestAuth` is inserted into request extensions.
- **OpenAPI**: `tool_defs()` is the single source for both `tools/list` and `x-mcp-tools`.
- **Body caps**: `PUT`/`POST /v1/blobs` live in a sub-router with
  `RequestBodyLimitLayer(MAX_BLOB_BYTES + 4096)`; the JSON (`POST`) handler additionally
  rejects bodies over 2 MiB. Every other route is capped at 1 MiB.
- **CLI**: `serve`/`healthcheck`/`version` are local; `put`/`meta`/`list`/`rm`/`stats` are thin
  HTTP clients over `/v1`.
