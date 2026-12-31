# Security

## Reporting

Report suspected vulnerabilities privately via GitHub's "Report a vulnerability" (Security → Advisories) rather than a public issue.

## Model

shelf is a **LAN-only** service, bearer-token protected, with no user accounts or personal data. The token is the only credential and grants full control of the store (read, write, delete any blob). Threat model: [docs/threat-models/shelf.md](docs/threat-models/shelf.md).

- Do not expose the service to the public internet.
- **Never store secrets** (tokens, keys, credentials, personal data): every token holder can read any blob, and labels/filenames are not private.
- Never commit `.env` or tokens. Tokens in the repo are only ever test fixtures.
- Downloads are always `Content-Disposition: attachment` with `CSP: sandbox`; HTML/SVG/XML are served as `application/octet-stream` — shelf never renders stored content.
- Container: non-root uid 10001, read-only rootfs, `cap_drop: ALL`, `no-new-privileges`, own Docker network.
