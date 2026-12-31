# shelf — working contract

Content-addressed blob store for agents: bytes under their sha256 (SQLite metadata + files on disk) with TTLs, labels, a byte quota and attachment-only downloads. **MCP over Streamable HTTP + HTTP API, LAN-only, bearer-token protected.** No UI, no user accounts.

Suite context: `agent-infra` (https://github.com/niels-emmer/agent-infra) — shared conventions in its `docs/CONVENTIONS.md`; shared crate `agent-infra-kit` pinned in `Cargo.toml`.

## Commands

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release --locked
cargo run -- serve          # needs MCP_TOKEN (>=16 chars), PORT (default 8795), DB_PATH, BLOB_DIR
```

## Architecture map

- `src/store.rs` — blob store: SQLite schema, sha256 content-addressing, validators (sha, content type, filename, labels, owner), quota, TTL purge/sweep, `put`/`get_blob`/`get_meta`/`read`/`delete`/`list`/`stats`.
- `src/server.rs` — `ShelfServer` (rmcp `ServerHandler`), `tool_defs()` (shared with OpenAPI), `HELP`, dispatch.
- `src/app.rs` — axum router: `/healthz` (open), `/openapi.json` + `/mcp` + `/` (bearer), `/v1/blobs…` REST (upload routes have their own larger body cap).
- `src/config.rs` — env config (`PORT`, `BIND_HOST`, `PUBLIC_BASE_URL`, `DB_PATH`, `BLOB_DIR`, `MAX_BLOB_BYTES`, `MAX_TOTAL_BYTES`, `MCP_TOKEN`/`MCP_TOKEN_FILE`).
- `src/main.rs` — clap CLI: `serve`, `healthcheck`, `version`, HTTP client subcommands (`put`, `meta`, `list`, `rm`, `stats`).
- `tests/store.rs` — real SQLite + temp blob dir semantics; `tests/dispatch.rs` — MCP dispatch round-trips.

## Invariants / traps

- **Bearer on everything except `GET /healthz`**. `MCP_TOKEN_FILE` wins over `MCP_TOKEN`; fail-closed; constant-time compare.
- **Content-addressed:** sha256 (64 lowercase hex) is the identity. Identical bytes dedupe to one row/file (`created: false`). Re-putting the same sha adds no quota bytes.
- **Quota:** `SUM(size) + (new blob ? size : 0)` over live rows must stay `<= MAX_TOTAL_BYTES`, else `409 quota_exceeded`. `size > MAX_BLOB_BYTES` → `413 payload_too_large`. Empty body → `400 empty_body`.
- **TTL:** `ttl_seconds` 1..=2592000, omitted = never. Expired rows are purged on read and by a 60 s sweep (row + file).
- **Serving rule:** only `image/png`, `image/jpeg`, `image/gif`, `image/webp`, `text/plain`, `application/json`, `application/pdf` keep their stored content type; **everything else (HTML, SVG, XML …) is served `application/octet-stream`**. Always `Content-Disposition: attachment`, `CSP: default-src 'none'; sandbox`, `nosniff`, `ETag` = sha256.
- **Filenames** are sanitised (basename, `[A-Za-z0-9 ._()-+,]`, ≤200 chars, stripped of leading dots, fallback `blob-<sha8>`). Never interpolate a raw caller filename into a header.
- **Body limits:** upload routes `MAX_BLOB_BYTES + 4096`; JSON base64 upload additionally capped at 2 MiB in the handler; everything else 1 MiB.
- Never log tokens, Authorization headers, query strings, request bodies or blob bytes.
- **Agent usage contract stays in sync:** MCP `instructions`, `HELP`, tool descriptions and `AGENT-USAGE.md` carry the same when-to-use triggers; change them together.
- `API.md`/`README.md`/`CHANGELOG.md` stay true in the same change that alters a tool, arg or endpoint.
- Commit messages: `[ai]` + lifecycle report for non-trivial changes. Do not commit `.env`.

## Deploy (summary — full runbook in `docs/DEPLOYMENT.md`)

Host `office-pc` (`ssh office-pc`, `192.168.101.251`, user `niels`); deploy dir `/home/niels/docker/agent-infra-shelf/`. Build `linux/amd64` on the Mac, `docker save | gzip`, rsync, `docker load`, `docker compose up -d --no-build`. Host `.env` (600): `MCP_TOKEN`, `LAN_IP`, `PORT=8795`, `PUBLIC_BASE_URL`, `MAX_BLOB_BYTES`, `MAX_TOTAL_BYTES`. LAN-only bind `${LAN_IP}:8795:8795`. The `/data` volume holds both `shelf.db` and `blobs/`.

## Pointers

- API contract: `API.md` · Install prompt: `INSTALL.md` · Agent usage: `AGENT-USAGE.md` · Decisions: `docs/decision-log.md`
- Threat model: `docs/threat-models/shelf.md`
- Suite conventions: https://github.com/niels-emmer/agent-infra/blob/main/docs/CONVENTIONS.md
