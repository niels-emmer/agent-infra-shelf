# Deployment — office-pc

Target: `office-pc` (`ssh office-pc`, `192.168.101.251`, user `niels`, Linux amd64).

Placeholders in public docs: `server` = host alias, `deploy` = deploy user, `192.0.2.10` = host
LAN IP. Compose dir: `/home/niels/docker/agent-infra-shelf/`.
URL: `http://192.168.101.251:8795` — LAN only, never behind nginx-proxy-manager.

## Build

The host has registry access, but the suite ships images built on the Mac for `linux/amd64`:

```sh
docker buildx build --platform linux/amd64 -t agent-infra-shelf:latest --load .
docker save agent-infra-shelf:latest | gzip > /tmp/agent-infra-shelf.tar.gz
rsync -a --exclude '.env' --exclude '.env.*' ./ server:/home/niels/docker/agent-infra-shelf/
rsync -a /tmp/agent-infra-shelf.tar.gz server:/tmp/
ssh server 'docker load -i /tmp/agent-infra-shelf.tar.gz && cd /home/niels/docker/agent-infra-shelf && docker compose up -d --no-build'
```

`docker build` on the host also works if registry access is available.

## What runs

- One container `agent-infra-shelf`, image `agent-infra-shelf:latest`.
- Port: `${LAN_IP:-192.168.101.251}:${PORT:-8795}:8795` (LAN IP only; never `0.0.0.0`).
- Network: own bridge `agent-infra-shelf-net`. Not `proxy-net`.
- Volume: `agent-infra-shelf-data` → `/data` (SQLite WAL at `/data/shelf.db`, blobs in `/data/blobs`).
- Hardening: non-root uid 10001, `read_only: true`, tmpfs `/tmp` (64 MB, noexec/nosuid/nodev), `cap_drop: ALL`, `no-new-privileges`, `mem_limit: 256m`, `pids_limit: 128`, `cpus: 1.0`, healthcheck `shelf healthcheck` on `/healthz`, `restart: unless-stopped`, json-file logs 10m×3.

## Host `.env`

`/home/niels/docker/agent-infra-shelf/.env` (mode 600, gitignored, created once, never rsynced):

```
MCP_TOKEN=<64 hex from `openssl rand -hex 32`>
LAN_IP=192.168.101.251
PORT=8795
PUBLIC_BASE_URL=http://192.168.101.251:8795
MAX_BLOB_BYTES=33554432
MAX_TOTAL_BYTES=1073741824
```

## Verification checklist

```sh
ssh server 'docker ps --filter name=agent-infra-shelf --format "{{.Names}} {{.Status}} {{.Ports}}"'
ssh server 'docker inspect agent-infra-shelf --format "user={{.Config.User}} read_only={{.HostConfig.ReadonlyRootfs}} cap_drop={{.HostConfig.CapDrop}} sec={{.HostConfig.SecurityOpt}}"'
ssh server 'ss -tlnp | grep 8795'                    # LAN IP only
curl -fsS http://192.168.101.251:8795/healthz
curl -s -o /dev/null -w '%{http_code}\n' -X POST http://192.168.101.251:8795/mcp -H 'Content-Type: application/json' -d '{}'   # 401
curl -s -o /dev/null -w '%{http_code}\n' http://192.168.101.251:8795/openapi.json                                              # 401
```

With the token: `initialize` + `tools/list` (6 tools), a round trip (`put_blob` → `get_blob` →
`delete_blob`), `/openapi.json` → 200.

## Rollback

`docker tag <prev-image-id> agent-infra-shelf:latest && cd /home/niels/docker/agent-infra-shelf && docker compose up -d --no-build`.
The 0.1.0 SQLite schema is additive-only, so rollback needs no migration.
