# shelf — Agent API

Machine-readable spec: `GET /openapi.json` (bearer token required; includes `x-mcp-tools` with JSON Schemas for every tool).

- **Base URL (LAN):** `http://192.0.2.10:8795`
- **MCP endpoint:** `POST http://192.0.2.10:8795/mcp` (MCP Streamable HTTP, stateless, JSON-RPC 2.0, JSON responses)
- **Auth:** `Authorization: Bearer $SHELF_MCP_TOKEN` on every path except `GET /healthz`
- **Liveness:** `GET /healthz` → `{"status":"ok","version":"0.1.0","uptime_s":123}` (no auth)

## Connect

OpenCode (`opencode.json`, under `mcp.servers`):

```json
{
  "mcp": {
    "servers": {
      "shelf": {
        "type": "remote",
        "url": "http://192.0.2.10:8795/mcp",
        "headers": { "Authorization": "Bearer {env:SHELF_MCP_TOKEN}" },
        "disabled": false
      }
    }
  }
}
```

Token file: `~/.config/opencode/agent-infra.env` (`SHELF_MCP_TOKEN=...`, mode 600, sourced from `~/.zshenv`).

Generic MCP Streamable HTTP client: URL `http://192.0.2.10:8795/mcp`, header `Authorization: Bearer <token>`, protocol `2025-06-18`, transport `streamable-http`, no session handling needed.

### Raw JSON-RPC examples

The Streamable HTTP transport needs `Accept: application/json, text/event-stream`; a request without it is answered `406`.

```sh
TOKEN="$SHELF_MCP_TOKEN"
BASE="http://192.0.2.10:8795"
ACCEPT='Accept: application/json, text/event-stream'

# initialize
curl -fsS "$BASE/mcp" -H "Authorization: Bearer $TOKEN" -H "$ACCEPT" -H 'Content-Type: application/json' \
  -d '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"agent","version":"1.0"}}}'

# tools/list
curl -fsS "$BASE/mcp" -H "Authorization: Bearer $TOKEN" -H "$ACCEPT" -H 'Content-Type: application/json' \
  -d '{"jsonrpc":"2.0","id":2,"method":"tools/list"}'

# tools/call — put_blob (base64 of "hello shelf")
curl -fsS "$BASE/mcp" -H "Authorization: Bearer $TOKEN" -H "$ACCEPT" -H 'Content-Type: application/json' \
  -d '{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"put_blob","arguments":{"content_base64":"aGVsbG8gc2hlbGY=","filename":"notes.txt","content_type":"text/plain","labels":["demo"]}}}'

# tools/call — get_blob metadata only
curl -fsS "$BASE/mcp" -H "Authorization: Bearer $TOKEN" -H "$ACCEPT" -H 'Content-Type: application/json' \
  -d '{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"get_blob","arguments":{"sha256":"<64-hex>"}}}'
```

## Tools

When to call these (the usage contract): [AGENT-USAGE.md](AGENT-USAGE.md) — also mirrored in the MCP server `instructions` and each tool description.

Every tool returns `structuredContent` plus the same JSON in `content[0].text`.

### `help`
No arguments. Returns the usage guide (`{"help":"..."}`).

### `put_blob`
| Arg | Type | Notes |
| --- | --- | --- |
| `content_base64` | string | required; standard base64 of the bytes (non-empty, ≤ `MAX_BLOB_BYTES` decoded) |
| `filename` | string | optional; sanitised (basename, safe ASCII, ≤200 chars); default `blob-<sha8>` |
| `content_type` | string | optional; normalised lowercase `type/subtype`; default `application/octet-stream` |
| `labels` | string[] | optional; ≤20 labels, ≤64 chars each |
| `ttl_seconds` | integer | optional; 1..=2592000; omitted = never expires |
| `owner` | string | optional; 1..=100 chars |

Returns `{sha256, size, content_type, filename, labels, owner, created_at, expires_at, url, created}`. `created` is `false` when the sha256 already existed (metadata supplied is refreshed; `content_type` is always replaced; `filename`, `labels`, `owner`, `expires_at` are replaced only when supplied).

### `get_blob`
`sha256` (required, 64 lowercase hex), `include_content` (boolean, default false). Returns metadata, plus `content_base64` and `encoding: "base64"` when `include_content` is true and the blob is ≤ 1 MiB. Larger blobs with `include_content: true` return the structured error `content_too_large` and the download URL — fetch with `GET /v1/blobs/<sha>`.

### `list_blobs`
`label` (optional), `owner` (optional), `limit` (default 100, cap 1000). Returns `{"blobs":[…], "count": N}`, newest first.

### `delete_blob`
`sha256` (required). Returns `{"deleted": true, "sha256": …}`. Errors: `not_found`.

### `stats`
No arguments. Returns `{"blobs": N, "total_bytes": N, "max_total_bytes": N, "max_blob_bytes": N}`.

## REST API (bearer)

All `/v1` endpoints use the same bearer token; errors are `{"error":"…"}` (400 validation, 404 `not_found`, 409 `quota_exceeded`, 413 `payload_too_large`, 500 `internal_error`).

```sh
# upload raw bytes (route body cap = MAX_BLOB_BYTES + 4096)
curl -fsS -X PUT "$BASE/v1/blobs" -H "Authorization: Bearer $TOKEN" \
  -H 'Content-Type: image/png' -H 'X-Shelf-Filename: shot.png' \
  -H 'X-Shelf-Labels: qa,site' -H 'X-Shelf-Owner: agent-1' \
  -H 'X-Shelf-TTL-Seconds: 86400' --data-binary @shot.png

# upload JSON base64 (body ≤ 2 MiB)
curl -fsS -X POST "$BASE/v1/blobs" -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' \
  -d '{"content_base64":"aGVsbG8=","filename":"hello.txt","content_type":"text/plain"}'

# download / headers / meta / list / stats / delete
curl -fsS "$BASE/v1/blobs/<sha>" -H "Authorization: Bearer $TOKEN" -o out.bin
curl -fsS -I "$BASE/v1/blobs/<sha>" -H "Authorization: Bearer $TOKEN"
curl -fsS "$BASE/v1/blobs/<sha>/meta" -H "Authorization: Bearer $TOKEN"
curl -fsS "$BASE/v1/blobs?label=qa&owner=agent-1&prefix=ab12&limit=50" -H "Authorization: Bearer $TOKEN"
curl -fsS "$BASE/v1/stats" -H "Authorization: Bearer $TOKEN"
curl -fsS -X DELETE "$BASE/v1/blobs/<sha>" -H "Authorization: Bearer $TOKEN"
```

Download responses always carry `Content-Disposition: attachment`, `Content-Security-Policy: default-src 'none'; sandbox`, `X-Content-Type-Options: nosniff`, `ETag: "<sha256>"`. Only inline-safe types keep their stored type; everything else is `application/octet-stream`.

## Limits / errors

- Body caps: upload routes `MAX_BLOB_BYTES + 4096`; JSON base64 upload 2 MiB; all other routes 1 MiB.
- Per-blob cap `MAX_BLOB_BYTES` (default 32 MiB); store quota `MAX_TOTAL_BYTES` (default 1 GiB).
- Validation errors: machine-readable `{"error":"…"}` in `structuredContent` / JSON body.
- Unknown tool → `isError: true` with `{"error":"unknown tool: …"}`.
