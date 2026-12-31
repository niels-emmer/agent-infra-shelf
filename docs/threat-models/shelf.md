# Threat model — shelf

Scope: a LAN-only, single-bearer-token content-addressed blob store for local agents. No PII
is required for operation; callers may store any file (which may contain sensitive data).

## Assets
- The bearer token (grants full control: store, read, list and delete any blob).
- Stored blobs and their metadata (filenames, labels, owners).
- Disk space and availability (agents rely on shelf to hand files around).
- The SQLite DB + blob directory on the `/data` volume.

## Trust boundaries
- Internet ↔ LAN: not exposed; compose binds only the host LAN IP, no NPM/public.
- Any LAN host ↔ shelf: bearer token required on every path except `/healthz`.
- Container ↔ host: non-root uid 10001, read-only rootfs, cap_drop ALL, no-new-privileges, own
  bridge network, single mounted data volume.
- Stored content ↔ anyone who downloads it: shelf never parses, executes or renders blobs.

## STRIDE

| Threat | Vector | Mitigation |
| --- | --- | --- |
| Spoofing | Stolen/leaked bearer token | Random 256-bit token (`openssl rand -hex 32`); never logged; constant-time compare; token in host `.env` + client env file (0600). No per-agent identity (single token) — AR-1. |
| Tampering | Unauthenticated write/delete | Bearer on `/mcp` and `/v1`; only `/healthz` is open. Content is addressed by sha256: a served blob is exactly the bytes stored (ETag = sha256). |
| Repudiation | Who stored/deleted a blob? | `owner` on each blob is self-declared (AR-1); full request logs are not kept. |
| Information disclosure | Stored content read by any token holder | Accepted: one shared token means one trust domain — documented "never store secrets". Logs never include blob bytes, query strings or tokens. |
| — | Stored HTML/SVG rendered by a browser | Never rendered: `Content-Disposition: attachment`, `CSP: default-src 'none'; sandbox`, `X-Content-Type-Options: nosniff`; inline-safe type allow-list, everything else `application/octet-stream`. |
| Denial of service | Disk fill / quota flood / huge uploads | Per-blob cap (`MAX_BLOB_BYTES`, 32 MiB), store quota (`MAX_TOTAL_BYTES`, 1 GiB) → `409 quota_exceeded`; upload body limit = cap + 4 KiB; JSON body cap 2 MiB; other routes 1 MiB; `mem_limit`/`pids_limit`/`cpus`; container tmpfs `/tmp` 64 MB. |
| Denial of service | Expired blobs pinning quota | Expired rows/files are purged on every read and by a 60 s sweep. |
| Elevation of privilege | Path traversal / header injection via sha or filename | sha must be 64 lowercase hex chars (validated before any path use); filename sanitised to a safe ASCII basename before it enters `Content-Disposition`. |
| Tampering | Malicious metadata breaking list filters | Labels validated (≤20, ≤64 chars, no control chars/commas), `labels` stored as a JSON array and matched via `json_each`; SQL uses bound parameters only. |

## Accepted risks

- **AR-1 — One shared bearer token and self-declared `owner`:** any token holder can store, list,
  read and delete any blob; `owner` is metadata, not identity. Accepted for v1 because the token
  is only given to trusted local agents; per-agent tokens are Keyward's job.
- **AR-2 — Store contents are not encrypted at rest or automatically backed up.** The `/data`
  volume survives container rebuilds; the host's backup policy covers the volume. A lost volume
  loses stored blobs.
- **AR-3 — No rate limiting on uploads/deletes.** Bounded by the quota and the container's
  resource limits; the perimeter is the LAN + bearer token.
- **AR-4 — Orphan blob files.** A crash between the file rename and the SQLite upsert leaves an
  unreferenced file in `BLOB_DIR` until manual cleanup; it is not reachable through the API.

## Residual
No per-agent authorisation; no content scanning or malware protection (the store is a byte
store — callers decide what to store); no audit history beyond the blob's `created_at`/`owner`.
