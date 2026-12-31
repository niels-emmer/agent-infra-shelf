# Install shelf into your agent

## Ask your agent

Copy this prompt (replace `192.0.2.10` with your server's LAN address):

```
Install the agent-infra shelf MCP server for me.

Read these first:
- https://raw.githubusercontent.com/niels-emmer/agent-infra-shelf/main/INSTALL.md
- https://raw.githubusercontent.com/niels-emmer/agent-infra-shelf/main/API.md
- https://raw.githubusercontent.com/niels-emmer/agent-infra-shelf/main/AGENT-USAGE.md

Server: http://192.0.2.10:8795/mcp  (MCP Streamable HTTP)
Auth:   Authorization: Bearer $SHELF_MCP_TOKEN   (token in ~/.config/opencode/agent-infra.env)

Add it to my OpenCode MCP config as mcp.servers.shelf (type remote), then verify
with initialize + tools/list and call the `help` tool. Tell me what it can do.

Then make the usage rules always-on: copy the block from AGENT-USAGE.md into my
agent's global instructions. For OpenCode, write it to
`~/.config/opencode/instructions/agent-infra-shelf.md` and add that path to the
`instructions` array in `~/.config/opencode/opencode.json`. For other hosts, append
the delimited block to my global `AGENTS.md` (or `CLAUDE.md` for Claude Code),
replacing any existing block between the `agent-infra:shelf:start`/`agent-infra:shelf:end`
markers. Confirm the instruction file is loaded and call `help`.
```

## Manual steps

1. On the Mac, make sure the token is in `~/.config/opencode/agent-infra.env` (mode 600):
   `SHELF_MCP_TOKEN=<the host MCP_TOKEN>`.
   `~/.zshenv` sources `agent-infra.env` (`set -a; . …; set +a`) so the OpenCode service sees it.
2. Add to `~/.config/opencode/opencode.json` under `mcp.servers`:

   ```json
   "shelf": {
     "type": "remote",
     "url": "http://192.0.2.10:8795/mcp",
     "headers": { "Authorization": "Bearer {env:SHELF_MCP_TOKEN}" },
     "disabled": false
   }
   ```

3. Restart the OpenCode service from a fresh shell (`opencode service restart`) when convenient — the
   running session is unaffected by config edits until then.
4. Verify:

   ```sh
   curl -fsS http://192.0.2.10:8795/healthz
   curl -s -o /dev/null -w '%{http_code}\n' -X POST http://192.0.2.10:8795/mcp -H 'Content-Type: application/json' -d '{}'   # 401
   ```

   Then `initialize` + `tools/list` with the bearer token (see API.md) should list 6 tools.

5. Ask your agent to call the `help` tool and try `stats` before storing anything.
6. Install the usage rules so the agent stores files deliberately:
   - **OpenCode:** copy the block from `AGENT-USAGE.md` to `~/.config/opencode/instructions/agent-infra-shelf.md` and add that path to the `instructions` array in `~/.config/opencode/opencode.json`.
   - **Other hosts:** append the delimited block (`agent-infra:shelf:start` … `agent-infra:shelf:end`) to your global `AGENTS.md` (or `CLAUDE.md` for Claude Code), replacing any existing block between the markers.

## Notes for agents

- Only `GET /healthz` is unauthenticated.
- Token is sent as `Authorization: Bearer …`; never log it.
- Tool list: `help`, `put_blob`, `get_blob`, `list_blobs`, `delete_blob`, `stats`.
- Large uploads use `PUT /v1/blobs` with raw bytes (up to `MAX_BLOB_BYTES`); `get_blob` inlines at most 1 MiB.
- Never store secrets: every token holder can read every blob.
- Calls are stateless; no session handling required.
- Usage contract: `AGENT-USAGE.md` (mirrored in MCP `instructions` and tool descriptions).

## Offboarding (removing the service)

1. **OpenCode:** remove `mcp.servers.shelf` from `~/.config/opencode/opencode.json`; delete the `SHELF_MCP_TOKEN` line from `~/.config/opencode/agent-infra.env`; restart the OpenCode service.
2. **NanoClaw:** `ncl groups config remove-mcp-server --id <group-id> --name shelf`; delete `shelf.token` from the group folder; sync `container.json`; restart the group.
3. **Keyward:** remove the `shelf` backend from `KEYWARD_BACKENDS` and delete `/run/secrets/shelf_token`; restart keyward. Scoped principals that reference `shelf:*` or `shelf:<tool>` are revoked or updated.
4. **Atlas:** unregister the service (`DELETE /v1/services/{id}`).
5. **Host:** `cd /home/deploy/docker/agent-infra-shelf && docker compose down`; delete the deploy dir; `docker volume rm agent-infra-shelf-data` (this deletes every stored blob); `docker rmi agent-infra-shelf:latest`.
6. **Usage rules:** delete `~/.config/opencode/instructions/agent-infra-shelf.md` and its path from the `instructions` array in `~/.config/opencode/opencode.json`, or delete the `agent-infra:shelf:start` … `agent-infra:shelf:end` block from your global `AGENTS.md` / `CLAUDE.md`.
7. **Bookkeeping:** remove the rows from gbrain `notes/home-lan-services` and the `agent-infra-shelf` entry from the environment snapshot.
