# Changelog

## [0.1.0] — 2026-12-31

- Initial release: content-addressed (sha256) blob store for agent files — SQLite metadata +
  bytes on disk, optional TTLs, labels, owner, byte quota; REST API (`PUT`/`POST`/`GET`/`HEAD`/
  `DELETE /v1/blobs`, `/v1/stats`) and six MCP tools (`help`, `put_blob`, `get_blob`,
  `list_blobs`, `delete_blob`, `stats`); attachment-only downloads with an inline-safe
  content-type allow-list; CLI; hardened container.
