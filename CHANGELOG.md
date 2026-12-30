# Changelog

All notable changes to this project will be documented in this file.

The format is based on Keep a Changelog, and this project adheres to Semantic Versioning.

## [Unreleased]

## [0.9.0] - 2026-12-30

### Added

- `limit` on the geometric and part match tools for assets and folders keeps the highest-scoring matches and reports how many were left out.
- `detail` on every match tool: `compact` (the new default) or `full`.

### Changed

- **Match results are compact by default.** They keep pcli2's structure and key names but return only each asset's `id` and `path`, the scores and any group. Metadata is included when `metadata` is set; until now it was always included. Pass `detail: "full"` for the previous output, including timestamps and comparison URLs.

## [0.8.0] - 2026-12-29

### Added

- Tools accept `env` to run one call in another PCLI2 environment without changing the active one. The exceptions are the tools where it has no meaning: version, thumbnail cache cleanup, `pcli2_environment_*` and the config tools except `pcli2_config_validate`.

### Changed

- **Unknown arguments are refused.** They were silently ignored, so a call could answer a different question than the one asked. The error names the unknown arguments and lists the accepted ones, and schemas now set `additionalProperties: false`.

### Fixed

- Warnings pcli2 writes on a successful run, such as a match list cut off at its limit, now reach the client as a second text block. Such results omit `structuredContent`, because clients that prefer it would not show the warning.

## [0.7.1] - 2026-12-29

### Added

- CI and release runs restart by themselves, up to three times, when GitHub never assigned a machine to a job. Runs with a real failure are left alone.

### Fixed

- `PCLI2_MCP_NO_STARTUP_CHECK=1` now starts the server. It previously stopped with "pcli2 was not found", the error it is meant to bypass.
- The `kind` argument of `pcli2_tenant_failures` advertises a valid schema for arrays. The allowed values now apply to each item, so strict clients no longer reject a list.

### Changed

- Update axum to 0.8, base64 to 0.23 and the other Rust dependencies, plus two pinned GitHub Actions. The thumbnail route uses the path syntax axum 0.8 requires, and tests now build the server's real routes.

## [0.7.0] - 2026-12-28

### Changed

- **Breaking: migrated to the stateless MCP protocol revision 2026-07-28.** This server implements the modern stateless revision only; the legacy `initialize` handshake and any protocol-level session are gone. Breaking changes are accepted (single-client deployment).
- Every `POST /mcp` request must carry the request-metadata headers `MCP-Protocol-Version` and `Mcp-Method` (plus `Mcp-Name` on `tools/call`), mirrored into the body's `params._meta`. A missing, malformed, or mismatched header is rejected with `400` and `-32020`; an unsupported protocol version is rejected with `400` and `-32022`, naming the supported version.
- `tools/list` and the new `server/discover` carry caching hints (`ttlMs`, `cacheScope`); every result is stamped `resultType: "complete"`.
- Tools now advertise a human-readable `title` and `annotations` (`readOnlyHint`, `destructiveHint`, `idempotentHint`, `openWorldHint`) derived from the tool table.
- A `tools/call` whose pcli2 output is valid JSON also exposes it as `structuredContent`, while the serialized JSON stays in the text content for compatibility.
- `pcli2_asset_thumbnail` returns native MCP `image` content (a base64 PNG block) instead of an HTML `<img>` wrapper; the `response_mode` argument is removed. Thumbnails are still cached on disk for the `/thumbnail/:cache_key` endpoint.
- The startup self-check instructions are now surfaced via `server/discover` (previously `initialize`).

### Added

- A `server/discover` method reporting the server's identity, supported protocol versions, capabilities, and instructions.
- `GET /ready` (readiness: the pcli2 binary is present) and `GET /metrics` (operational counters) endpoints; `GET /health` remains a bare liveness check.
- In-process request, tool-call, and JSON-RPC-error counters exposed at `/metrics`.

### Removed

- The `initialize` method (legacy handshake), refused with `400` / `-32022 UnsupportedProtocolVersionError`.
- The `ping` method, dropped by the 2026-07-28 revision; use `/health` and `/ready` for liveness and readiness.
- `GET`/`DELETE` on `/mcp`, which are not supported and return `405`.
- The thumbnail `response_mode` argument.

### Fixed

- An unknown method now returns `404` with `-32601 MethodNotFound` (previously `200`).

## [0.6.0] - 2026-12-21

### Added

- Five tenant metadata tools list assets, measure coverage, find missing values, rename fields and delete fields.
- Preview metadata inference with `dry_run` on PCLI2 2.9+. PCLI2 3.0+ also accepts a reference asset UUID and folder UUIDs for matching, dependencies, missing metadata and reports.
- With PCLI2 3.1+, request asset details, assign single or batch uploads to collections, and restrict duplication reports to matches across folders.

### Changed

- The minimum PCLI2 version remains 2.8.0. The CLI contract test checks the minimum and latest releases and accounts for when each option was introduced.
- Use canonical environment commands, support tenant selection for user lookups and concurrency for metadata batches, and align output formats with PCLI2. Remove the ignored similarity metadata flag.
- Verify releases on four platforms with dry runs, archive and checksum validation, provenance and an SPDX software bill of materials.

### Security

- Read-only mode blocks metadata inference, tenant metadata renames and field deletion.
- Update dependencies to address RustSec advisories and run automated dependency audits.

## [0.5.0] - 2026-12-16

### Added

- MCP clients can send `ping` to check server responsiveness without starting PCLI2 or contacting Physna.

### Changed

- Accepted notifications now return HTTP 202 with an empty body.
- Read-only servers advertise 57 tools and hide 28 tools that change Physna data, authentication or configuration. The full server still advertises 85 tools.
- Clients that send an `Origin` header to `/mcp` must use a matching HTTP loopback origin and port. Native clients can omit the header.

### Fixed

- Cancelling a command now stops its PCLI2 child and pipe readers. Output limit errors interrupt execution immediately.
- Login passes the client secret directly through the child environment, even when the client ID resembles a command-line flag.
- Updated locked dependencies including bytes, anyhow and Tokio.

## [0.4.0] - 2026-10-31

### Added

- **Offline pcli2 startup self-check.** On `serve`, before the server listens, pcli2 is probed for compatibility with **no network or credentials**, in two cheap parts:
  - **Version floor.** `pcli2 --version` is parsed and compared against the minimum the tool table requires (pcli2 **2.8.0**). A below-minimum version is reported as a warning.
  - **Subcommand "anchor" presence.** The newest subcommand per group — `catalog list`, `report list`, `tenant failures`, `folder description get`, `asset move`, `user list` — is probed with `pcli2 <group> --help`. Presence is read from the exit status (an unknown subcommand prints `unrecognized subcommand` and exits non-zero), which is robust to new pcli2 versions and catches both a *too-old* binary and a *breaking* release that renamed or removed a group — the two cases a bare version number cannot see.
  - **Surfaced two ways.** Always to the server log, and to the model via the `initialize` response's `instructions` field (protocol `2025-03-26`), so the client knows which pcli2 it is driving and whether it is supported, e.g. *"This MCP server wraps the pcli2 CLI v2.8.2. Supported: pcli2 meets the required 2.8.0 (tested 2.8.1 - 2.8.2); All 6 expected subcommand groups are present."*
  - **Fail-closed only on a missing binary.** A missing or unexecutable pcli2 aborts the start with an actionable error (install pcli2, put it on `PATH`, or set `PCLI2_BIN`); a below-minimum version or a missing group is a warning, not a refusal. The deeper, networked `pcli2 doctor` check remains available on demand as an MCP tool.
- **`PCLI2_MCP_NO_STARTUP_CHECK`** disables the check (set to `1`/`true`/`on`/`yes`) for the rare environment where pcli2 is absent or the probe is undesirable.

### Notes

- **Verified against pcli2 2.8.2.** The self-check and the full 85-tool surface were exercised end-to-end against the live pcli2 2.8.2 binary (env `shared`, tenant `demo-1`): the read tools, deep sub-commands (`tenant metadata list`, `config get path`), text/geometric matching, and both `isError` paths. pcli2 2.8.2 (a deps/security + OpenAPI-spec refresh; the only code change is a zip-extraction tweak in `asset download`) introduced no change to the command tree this server wraps.
- **Maintenance.** `plan-dist-manifest.json` (a cargo-dist local plan manifest — environment- and version-specific) was untracked and added to `.gitignore`; it is regenerated on every `dist plan`/release.

## [0.3.0] - 2026-10-28

### Changed

- **Requires pcli2 2.8 or newer.** Tool definitions were synced with the pcli2 2.8.1 command tree.
- pcli2 is now always spawned with `PCLI2_FORMAT=json`, so every `--format`-accepting command defaults to the machine-readable JSON that LLM clients consume. An explicit `format` argument still overrides the default (e.g. a `format=xlsx` report export). The unit and integration tests now assert this.
- pcli2 is also spawned with `PCLI2_SAFE_CSV=1`, so any CSV a tool emits (report download, a `format=csv` request, a match export) is guarded against spreadsheet formula injection.
- **Error contract**: a pcli2 execution or validation failure is now returned to the model as an `isError: true` tool result instead of a JSON-RPC `-32602` error, so it can read the message and self-correct (e.g. "folder not found" → try another path). Only malformed JSON-RPC (bad JSON, wrong version, unknown method) still raises a JSON-RPC error.
- The OAuth2 `client_secret` is now forwarded to pcli2 via the `PCLI2_CLIENT_SECRET` environment variable instead of on the command line, so it never appears in a process list or in the execution log (pcli2 prefers the env var over the flag).
- `pcli2_folder_geometric_match` accepts `--groups` and a new `format=xlsx` option (alongside `json`, `csv`, `xls`); `format=table` is accepted where pcli2 supports it.
- `pcli2_folder_create` accepts `--description` for a new folder.
- Output is documented as JSON-by-default, with a full argument schema still available via `tools/list`.

### Added

- New pcli2 2.x command groups, one tool per subcommand:
  - **Reports**: `pcli2_report_list`, `pcli2_report_get`, `pcli2_report_download`, `pcli2_report_diagnose`, `pcli2_report_delete`, `pcli2_report_create` (the last with `wait`/`poll-interval` for polling a report to completion).
  - **Catalogs**: `pcli2_catalog_list`, `pcli2_catalog_geometric_match`, `pcli2_catalog_part_match`, `pcli2_catalog_visual_match` (search a tenant you can reach, via `in`).
  - **Tenant insight**: `pcli2_tenant_failures` (with `kind`/`limit`) and `pcli2_tenant_usage` (with `from`/`to`/`days`/`daily`, documented as mutually exclusive).
  - **Folder metadata**: `pcli2_folder_description_get`, `pcli2_folder_description_set`, `pcli2_folder_description_clear`.
  - **Assembly repair**: `pcli2_asset_resolve_dependency` (link a missing dependency to a standing-in asset), `pcli2_asset_move` (move an asset to another folder), and `pcli2_asset_diagnose` (explain why an asset failed to process).
  - **Generic passthrough**: `pcli2_api` reaches any Physna API endpoint with an authenticated request, body fields (`field`/`raw_field`/`input`), `method`, `paginate`, and per-call `tenant`.
- The tool table grew from 66 to 85 tools; one unit test still pins an argv case for every tool, so a new tool without a case fails the build.
- **Security.** `--token <TOKEN>` (or the `MCP_TOKEN` environment variable) requires `Authorization: Bearer <TOKEN>` on every `/mcp` request, compared in constant time; when unconfigured the route is open, which is correct for a server bound to loopback. A missing or wrong token yields `401`.
- **Security.** `--read-only` mode refuses every tool that mutates Physna data, an authentication session, or local config state, and limits the generic `pcli2_api` passthrough to `GET`/`HEAD` requests with no body. Refusals are returned as `isError: true` content. `pcli2_cache_clear` and `pcli2_thumbnail_cache_cleanup` remain available as local maintenance.
- Tests: a pure `forward_secrets` unit test proving the secret leaves argv; integration tests for the `isError` error contract, read-only refusals (including the `pcli2_api` GET/HEAD gate) and bearer auth.

### Notes

- `pcli2 completions` and `pcli2 man` are intentionally **not** exposed: they generate shell completions and man pages — a developer convenience — not Physna operations an agent would perform.

## [0.2.0] - 2026-09-13

### Changed

- **Requires pcli2 2.0 or newer.** Tool definitions were synced with the pcli2 2.0.1 command tree.
- `pcli2_asset_thumbnail` now passes `--output` (pcli2 2.0 removed `--file`); thumbnail calls failed against pcli2 2.x before this fix.
- Tool schemas and argv construction are generated from a single declarative table (`src/tools.rs`); arguments are validated (required keys, enums, numeric ranges, types) before pcli2 runs, and string-typed booleans/numbers are accepted.
- pcli2 is always spawned non-interactively with `PCLI2_NO_INPUT=1`, `PCLI2_NO_COLOR=1`, `PCLI2_NO_UPDATE_CHECK=1` and `PCLI2_ERROR_FORMAT=json`; JSON error lines from pcli2 are rendered as `LEVEL (kind): message` in tool errors.
- `pcli2` (legacy list tool) with `resource=asset` now accepts `folder_uuid` as well as `folder_path`.
- `pcli2_tenant_use` requires `name` (or the legacy alias `tenant_name`) instead of failing at pcli2.
- Long flags (`--tenant`, `--format`) are used instead of `-t`/`-f`.

### Added

- New pcli2 2.x options on existing tools: `recursive`, `checkpoint`, `format=xls` + `output` (folder geometric-match), `limit`/`threshold` (visual-match), `limit` (text-match), `reload` (folder resolve), metadata type `url`, `yes` on mutating tools.
- New tools: `pcli2_doctor`, `pcli2_tenant_clear`, `pcli2_tenant_metadata_list`, `pcli2_folder_list`, `pcli2_folder_create`, `pcli2_folder_delete`, `pcli2_folder_rename`, `pcli2_folder_move`, `pcli2_folder_download`, `pcli2_folder_upload`, `pcli2_folder_thumbnail`, `pcli2_auth_login`, `pcli2_auth_logout`, `pcli2_auth_get`, `pcli2_auth_clear_token`, `pcli2_auth_expiration`, `pcli2_asset_list`, `pcli2_asset_create`, `pcli2_asset_create_batch`, `pcli2_asset_delete`, `pcli2_asset_download`, `pcli2_asset_dependency_diff`, `pcli2_asset_geometric_match`, `pcli2_asset_similarity`, `pcli2_asset_counts`, `pcli2_asset_inventory`, `pcli2_asset_metadata_get`, `pcli2_asset_metadata_create_batch`, `pcli2_asset_metadata_inference`, `pcli2_config_validate`, `pcli2_config_export`, `pcli2_config_import`, `pcli2_cache_clear`.
- Unit test table with an argv case for every tool (fails when a tool is added without one); integration tests with an argv-echoing mock pcli2 covering `call_tool`, the thumbnail `--output` path, the child environment, and JSON error rendering.

## [0.1.15] - 2026-04-15

### Changed

- Updated README: fix stale version reference (v0.1.11 → v0.1.15), consolidate features section, remove redundant "Enhanced Features" section.

## [0.1.14] - 2026-04-15

### Added

- `pcli2_environment_use` tool → `pcli2 env use --name <name>`
- `pcli2_environment_add` tool → `pcli2 env add --name <name> [--api-url ...] [--ui-url ...] [--auth-url ...]`
- `pcli2_environment_remove` tool → `pcli2 env remove --name <name>`
- `pcli2_environment_reset` tool → `pcli2 env reset`
- `pcli2_user_list` tool → `pcli2 user list`
- `pcli2_user_get` tool → `pcli2 user get <user_id>`

### Changed

- Environment tools (`pcli2_environment_list` / `_get`) now invoke the canonical `pcli2 env ...` alias instead of `pcli2 environment ...`.

## [0.1.13] - 2026-04-15

### Changed

- **Breaking (MCP tool names):** Renamed `pcli2_config_environment_list` → `pcli2_environment_list` and `pcli2_config_environment_get` → `pcli2_environment_get` to match pcli2 v1.1.7, which promoted `environment` from a `config` subcommand to a top-level command.
- `pcli2` list tool: when `resource=asset`, `folder_path` is now required and `folder_uuid` is no longer accepted (reflects pcli2 v1.1.7 `asset list` signature). A new `recursive` option forwards `--recursive` to `asset list`.

## [0.1.12] - 2026-02-20

### Changed

- Documentation: emphasize `url` mode is recommended for LLM thumbnail workflows over `data_url` mode

## [0.1.11] - 2026-02-19

### Added

- Thumbnail cache for efficient image serving via HTTP URLs (`/thumbnail/:cache_key`)
- New tool `pcli2_thumbnail_cache_cleanup` to remove expired thumbnails
- Disk-based cache at `~/.pcli2-mcp/thumbnails/` with configurable TTL (default 24 hours)
- HTML response for `pcli2_asset_thumbnail` with embedded image URL instead of base64 data

### Changed

- `pcli2_asset_thumbnail` now returns HTML with image URL instead of base64-encoded image data
- AppState extended to include optional thumbnail cache reference

## [0.1.10] - 2026-02-19

### Fixed

- Verified correct MIME type handling for thumbnail downloads (`image/png` with PNG magic byte validation).

## [0.1.9] - 2026-02-12

### Added

- Comprehensive unit and integration tests for all modules (45+ unit tests, 10+ integration tests).
- Server start time indicator in logs for better operational awareness.
- Chrono dependency for time formatting capabilities.

### Changed

- Improved banner formatting with centered version display.
- Changed default log level from debug to info for cleaner output.
- Added clear instruction to press Ctrl+C to stop the server.
- Modularized codebase into separate files (cli, error, mcp, pcli2, server) for better maintainability.
- Fixed tracing initialization to prevent duplicate subscriber errors.

## [0.1.8] - 2026-02-11

### Added

- Request body size limits and timeouts for MCP HTTP requests.
- PCLI2 command timeouts and max output size enforcement.

### Changed

- Stricter JSON-RPC request validation for required fields and types.
- Tool schema construction refactored for consistency and reuse.

## [0.1.7] - 2026-02-11

### Added

- Added MCP tool for `pcli2 asset metadata delete`.

### Changed

- Metadata delete tool now accepts multiple names and optional `format`.
- Banner now displays the running `pcli2-mcp` version.

## [0.1.6] - 2026-02-11

### Changed

- Improved MCP request logging with clearer tool context.

## [0.1.5] - 2026-02-11

### Changed

- Logged PCLI2 commands are now shell-escaped for copy/paste (with a compact emoji prefix).

## [0.1.4] - 2026-02-11

### Added

- Oranda documentation publishing via GitHub Pages.
- Oranda configuration and docs workflow.
- Quick Start validation example for listing MCP tools with curl.

### Changed

- README restructured to introduce core concepts and step-by-step setup.
- Installation guidance now prefers pre-built binaries and references source builds as optional.

## [0.1.3] - 2026-02-09

### Added

- Added tenant state filtering via the new `--type` option for `pcli2 tenant state`.
- Streamed asset thumbnails over MCP as base64 image content with fallback data URLs.

## [0.1.2] - 2026-02-09

### Added

- Support for additional PCLI2 tools (tenant, config/environment, folder, asset, metadata).
- CLI improvements: `serve --log-level` and `config --host`.
- Mock `pcli2` integration test for tool wiring.
- Expanded README with client setup instructions and tool reference table.

### Changed

- Tool schema construction refactored for reuse and consistency.
- Removed folder thumbnail tool and asset download support.

## [0.1.1] - 2026-02-08

### Added

- Badges and NOTICE file.
- GitHub Actions CI and cargo-dist release workflow.
- README improvements and client setup instructions.

### Changed

- Remote repository renamed to `pcli2-mcp`.

## [0.1.0] - 2026-02-08

### Added

- MCP-over-HTTP server with JSON-RPC 2.0 interface.
- `pcli2` tool for listing folders or assets.
- `pcli2_geometric_match` tool for asset similarity search.
