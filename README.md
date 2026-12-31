# shelf

Content-addressed blob store for AI agents. Put bytes (a screenshot, a diagram, a PDF, a tarball, a test report), get back a sha256, a size, labels and a LAN URL; fetch them again by hash from any agent or session. Identical bytes dedupe, optional TTLs expire them, a byte quota bounds the store — and downloads are always served as attachments so nothing renders from it.

One small Rust service. MCP server over Streamable HTTP (`POST /mcp`) plus an HTTP API. LAN-only, bearer-token protected, no UI, no user accounts.

Part of the [agent-infra](https://github.com/niels-emmer/agent-infra) suite.

Examples use `192.0.2.10` as a placeholder for your server's LAN address.

## Why

Agents produce files, and there is nowhere shared to put them: outputs land in temp folders or get base64'd into a 1 MiB tool response. shelf is the one place to drop a file and hand the hash on — and the sha256 is the identity, so the same bytes never get stored twice.

Never store secrets or credential material: every token holder can read any blob, and labels and filenames are not private.

## Tools (MCP)

| Tool | What it does |
| --- | --- |
| `help` | Onboarding and usage guide. |
| `put_blob(content_base64, filename?, content_type?, labels?, ttl_seconds?, owner?)` | Store bytes under their sha256; returns metadata (`sha256`, `size`, `content_type`, `filename`, `labels`, `owner`, `created_at`, `expires_at`, `url`) plus `created`. Identical bytes dedupe (`created: false`) and refresh metadata supplied. |
| `get_blob(sha256, include_content?)` | Metadata; with `include_content: true` also `content_base64` (only up to 1 MiB inline). |
| `list_blobs(label?, owner?, limit?)` | Metadata list, newest first (default 100, max 1000). |
| `delete_blob(sha256)` | Remove bytes + metadata. |
| `stats` | `{blobs, total_bytes, max_total_bytes, max_blob_bytes}`. |

**When to use:** when a file must outlive the tool response or be shared between agents/sessions, or when you need an earlier artefact again. The always-on contract is [AGENT-USAGE.md](AGENT-USAGE.md) (mirrored in the MCP `instructions` and tool descriptions).

## HTTP endpoints

| Method & path | Auth | Purpose |
| --- | --- | --- |
| `GET /healthz` | none (the only open path) | `{"status":"ok","version":"0.1.0","uptime_s":N}` |
| `POST /mcp` | `Authorization: Bearer <token>` | MCP Streamable HTTP (JSON-RPC 2.0, stateless) |
| `GET /openapi.json` | Bearer | OpenAPI 3.1 + `x-mcp-tools` |
| `GET /` | Bearer | Service info JSON |
| `PUT /v1/blobs` | Bearer | Upload raw bytes (`Content-Type`, `X-Shelf-Filename`, `X-Shelf-Labels`, `X-Shelf-TTL-Seconds`, `X-Shelf-Owner`) |
| `POST /v1/blobs` | Bearer | Upload JSON base64 (`{content_base64, …}`; body ≤ 2 MiB) |
| `GET /v1/blobs` | Bearer | List metadata (`?label=&owner=&prefix=&limit=`) |
| `GET`/`HEAD /v1/blobs/{sha256}` | Bearer | Download (attachment; safe content type only) / headers |
| `GET /v1/blobs/{sha256}/meta` | Bearer | Metadata JSON |
| `DELETE /v1/blobs/{sha256}` | Bearer | Delete a blob |
| `GET /v1/stats` | Bearer | Usage numbers |

The full agent-facing contract is in [API.md](API.md).

## Serving safety

- `Content-Disposition: attachment` on every download, `Content-Security-Policy: default-src 'none'; sandbox`, `X-Content-Type-Options: nosniff`, `ETag` = sha256.
- Only `image/png`, `image/jpeg`, `image/gif`, `image/webp`, `text/plain`, `application/json` and `application/pdf` keep their stored content type; **everything else — including `text/html`, `image/svg+xml` and XML — is served as `application/octet-stream`.**

## Stack

Rust 1.91 · axum 0.8 · rmcp 3.17 (MCP Streamable HTTP) · rusqlite (bundled SQLite, WAL) · sha2 · base64 · shared [`agent-infra-kit`](https://github.com/niels-emmer/agent-infra/tree/main/kit). One container, one SQLite file, one blob directory.

## Quick start (local)

```sh
cp .env.example .env           # set MCP_TOKEN=$(openssl rand -hex 32)
set -a; . ./.env; set +a
cargo run -- serve             # http://127.0.0.1:8795
curl -fsS http://127.0.0.1:8795/healthz
```

Fails closed: no `MCP_TOKEN` / `MCP_TOKEN_FILE` (≥ 16 chars) → exits.

## Configuration

| Variable | Default | Notes |
| --- | --- | --- |
| `MCP_TOKEN` / `MCP_TOKEN_FILE` | — (required) | Bearer token; `MCP_TOKEN_FILE` wins; fail-closed. |
| `LAN_IP` | `192.0.2.10` | Host LAN address the compose port binding publishes on; override in `.env`. |
| `PORT` | `8795` | Container listen port; compose maps `${PORT:-8795}` on `LAN_IP`. |
| `BIND_HOST` | `0.0.0.0` | Keep `0.0.0.0` in the container; LAN-only is enforced by compose `ports:`. |
| `PUBLIC_BASE_URL` | `http://192.0.2.10:8795` | Advertised in `/openapi.json` and in every blob `url`. |
| `DB_PATH` | `/data/shelf.db` | SQLite metadata path (volume `agent-infra-shelf-data`). |
| `BLOB_DIR` | `/data/blobs` | Blob bytes directory (same volume). |
| `MAX_BLOB_BYTES` | `33554432` | Largest single blob (32 MiB). |
| `MAX_TOTAL_BYTES` | `1073741824` | Store quota (1 GiB). |

## Install into your agent

See [INSTALL.md](INSTALL.md) — it has the copy-paste prompt to give your agent. Or:

```json
{
  "mcp": { "servers": { "shelf": {
    "type": "remote",
    "url": "http://192.0.2.10:8795/mcp",
    "headers": { "Authorization": "Bearer {env:SHELF_MCP_TOKEN}" },
    "disabled": false
  } } }
}
```

## CLI

```sh
shelf serve | healthcheck | version
shelf put <file> [--content-type …] [--filename …] [--owner …] [--label …]... [--ttl-seconds N]
shelf meta <sha256>
shelf list [--label …] [--owner …] [--limit N]
shelf rm <sha256>
shelf stats
```

The HTTP commands use `SHELF_BASE_URL` (default `http://127.0.0.1:$PORT`) and the token from `MCP_TOKEN`/`MCP_TOKEN_FILE`.

## Testing

`cargo test` — 14 tests: store semantics (9: content addressing + dedupe, quota/size validation, TTL expiry + sweep, content-type allow-list, filename sanitisation, sha validation, list filters, delete, stats) and MCP dispatch (5, including the usage-contract trigger phrases).

## Deploy

Server LAN-only on `192.0.2.10:8795`; build the `linux/amd64` image on the Mac and ship it (`docs/DEPLOYMENT.md`).

## Licence

MIT — see [LICENSE](LICENSE).
