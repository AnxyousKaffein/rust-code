# OpenCode Rust migration

Goal: a standalone Rust OpenCode. Entry point: `packages/cli-rs`'s existing `opencode-native` ([ADR-001](DECISIONS.md)). See [port rules](RULES.md) and the [glossary](GLOSSARY.md).

| Slice                                      | State                                     | Evidence or next dependency                                                                                                                                           |
| ------------------------------------------ | ----------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Pair QR                                    | Renderer verified; terminal pilot only    | [`qr-rs/`](qr-rs/README.md); native CLI and TUI already render the terminal QR in Rust. The web caller and removal of N-API scaffolding are still open.               |
| Local server startup                       | Rust preview tested on Linux; parity open | [`serve --stdio` probe](check-standalone.ts) matches the [baseline](standalone-reference.json) except for `persistentPty`. Opt-in only; no production routing change. |
| Local directory listing (`fs.list`)        | 21 recorded cases match on Linux          | First HTTP call in a plain native `--standalone` TUI launch. The Rust preview returns the public filesystem listing without booting project services.                 |
| Project location (`location.get`)          | 13 recorded cases match on Linux          | [`location-reference.jsonl`](location-reference.jsonl) covers plain directories, Git checkouts, and linked worktrees. Git metadata reads use system Git.              |
| Event stream bootstrap (`event.subscribe`) | 5 recorded cases match on Linux           | [`event-reference.jsonl`](event-reference.jsonl) covers SSE handshake, auth, query validation, reconnect and stdin EOF.                                               |
| Session creation and prompt admission      | 8 recorded cases match on Linux           | [`session-admission-reference.jsonl`](session-admission-reference.jsonl) captures idempotency and on-disk persistence across process death.                           |
| Active sessions (`session.active`)         | 6 recorded cases match on Linux          | [`session-active-reference.jsonl`](session-active-reference.jsonl) replays against a real process-local coordinator, one model step through `opencode-ai`, and the idle wait path. |
| VCS, project and config startup reads      | Recorded cases match on Linux             | [`startup-reference.jsonl`](startup-reference.jsonl) covers git/plain/detached/empty locations, project persistence and ordering, and global/direct/project/content config entries. TS branch info settles asynchronously, so its pre-refresh empty reads are recorded as `poll` rows and excluded from the Rust diff. |
| Session interrupt (`session.interrupt`)    | 7 recorded cases match on Linux           | [`session-interrupt-reference.jsonl`](session-interrupt-reference.jsonl) covers missing/invalid/idle/running/settled/unauthorized interrupts and the aborted step outcome against a gated fixture model. |
| Session tool execution (`session.tools`) | Recorded case matches semantically on Linux | [`session-tools-reference.jsonl`](session-tools-reference.jsonl) covers a read-tool step + continuation: TS executes via Code Mode `execute`, Rust via direct `read` (same loop, settled tool state, result sent back, final answer). Native `read` is path-constrained to the session location. |
| Session execution events (`session.events`) | Byte-identical recorded types | [`session-events-reference.jsonl`](session-events-reference.jsonl) diff-clean: TS reuses one logical step across tool continuations (same assistant ID, `startAssistant` already marked), so the preview now suppresses only the follow-up step's *publication* (`step.started/first-token/text.*/ended`) via a drain thread-local while still persisting the second assistant message — `--session-events`, `--session-tools`, and `--session-context` all diff-clean in the same binary. |
| Location catalogs                          | Recorded cases match on Linux             | [`catalogs-reference.jsonl`](catalogs-reference.jsonl) (`poll` rows excluded) matches exactly for agents, commands, skills, references, providers/models (configured plus the bundled `opencode` catalog), and the default model.             |
| models.dev catalog                         | Full bundled catalog decoded; parity verified in 3 envs | [`catalog-full-reference.jsonl`](catalog-full-reference.jsonl) (no credentials: only `opencode`, its 13 free models, `preferFree` default `big-pickle`), [`catalog-flags-reference.jsonl`](catalog-flags-reference.jsonl) (`OPENCODE_FLAGS=model_speeds,model_promotions`), and [`catalog-env-reference.jsonl`](catalog-env-reference.jsonl) (`ANTHROPIC_API_KEY` connected: `anthropic` offered with its Messages variants and fast-tier prices) all match TS exactly on `provider.list`/`model.list`/`model.default`. The vendored `models-dev-snapshot.b64` decodes the full 335-provider snapshot with TS `normalize`/`route`/cost/promotion/`variant` rules. Provider-plugin catalogs beyond models.dev (dynamic discovery) are still open. |
| Remaining server routes and runtime        | Partially open                            | Preview covers startup/info/fs/location/event/catalogs/sessions + read/shell/write/edit tools, text attachments, and step/tool/inbox/execution/usage SSE. Still open: Gemini audio/video delivery, permission/question flows, MCP/integration/form routes, persistent PTY, provider-plugin dynamic catalogs, and non-Unix serve. |
| Managed service (`serve --service`)        | Native on Linux; TS delegation removed    | `serve --service` runs the preview natively: chdir home, incumbent check, address-in-use retry (15s/`OPENCODE_SERVICE_BIND_TIMEOUT_MS`), registration `{id,version,url,pid,password}` 0600 with owns-check every 5s, persisted password, `server listening on <url>`, signal shutdown (143/130), CORS per `isAllowedCorsOrigin` + Effect preflight. Verified in isolated HOME/XDG: binds, registers, `service status` finds it, second `serve --service` exits 0 via incumbent, `service start` (ensure) spawns this binary (`OPENCODE_TS_BIN` ignored), `service stop` kills it and clears the registration. `connect`/`ensure` no longer delegate to TS. |
| Remote access (OpenTunnel)                 | Native client on Linux; E2E verified      | `opencode-service::tunnel` ports `@opentunnel/client` 0.6.2: XDG identity storage (0600 files/0700 dir, `tunnel.json`/`pending.json`/`token`/`private-key.pem`/`certificate.pem`/`chain.pem`), hosted API (`POST /api/tunnel`, `POST|GET /api/tunnel/:id/certificate`, `DELETE`) with SDK retries, P-256 CSR generation (ring, CN+SAN+wildcard), `ensure`/`create`/`completePending`, and the bridge (WS `opentunnel` subprotocol, attach/ping/pong/drain, binary data frames, local mTLS termination, forwarding, backoff, fatal codes). `service set remote true` and `pair --remote` run `ensure` natively (5-min timeout, setup line) with **no** `delegate::enable_remote` TS child; `serve --service` with `remote` attaches the route and publishes `https://<route>.<hostname>` in `/api/info`. Verified against a fake OpenTunnel API+bridge in isolated HOME/XDG: create/bind(P-256 CSR)/get, identity persisted 0600, route written, bridge attach (`routes=[<route>]`), `/api/info` includes the public URL, `pair --remote` prints link+QR, stop exits 143. `delegate::enable_remote` remains only for explicit external-service interop tests. Remote MCP servers/catalogs remain. |
| Web/desktop, extensions and other surfaces | Open                                      | Still need target and compatibility decisions before scheduling ports.                                                                                                |

## Local startup replay

From the repo root, with the workspace dependencies installed:

```sh
bun rust/check-standalone.ts | diff -u rust/standalone-reference.json -
```

Run the same probe against the opt-in Rust preview (Unix only; tested on Linux):

```sh
bun run --cwd packages/cli-rs cargo build --locked -p opencode-cli --bin opencode-native --features native-stdio-preview
bun rust/check-standalone.ts "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/standalone-reference.json -
```

The probe launches `serve --stdio --port 0` in an isolated temp directory. It checks the ready line, Basic auth rejection and acceptance on `GET /api/info`, then closes stdin while keeping an HTTP connection idle. It verifies that the process exits successfully, the connection closes, and new connections are refused. PID, hostname, URLs, and temp paths are checked against the process and its environment. The snapshot records `version: "local"` from a local TS source build.

The comparison fails on one field: the reference advertises `persistentPty: true` on this host; Rust reports `false` because it does not implement persistent PTY. The reference is unchanged. This is a startup check, not a passing parity gate or a full application recording. The standard `--standalone` client still starts the existing backend.

## First TUI request: `GET /api/fs/list`

The native CLI adopts the location returned by `fs.list` before mounting the TUI (`packages/cli-rs/crates/cli/src/commands/default.rs`). If that read fails, the client calls `GET /api/location`. A launch with `--session` also looks up that session before selecting a directory. After mount, `GET /api/event` carries `server.connected`; the store then reads `/api/session/active`, `/api/location`, `/api/vcs`, and `/api/project`. Location sync also reads `/api/config` and the catalogs (agents, commands, integrations, MCP, models, providers, references, skills, shells, permissions, and forms). This is a source inventory for the home path, not an exhaustive traffic replay; flags, plugins, and routes add calls.

```sh
bun rust/check-standalone.ts --fs-list | diff -u rust/fs-list-reference.jsonl -
bun rust/check-standalone.ts --fs-list "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/fs-list-reference.jsonl -
```

The filesystem probe compares status and JSON across 21 recorded requests in a synthetic workspace. It covers the startup query, default/alternate locations, sorting Unicode names, symlinks, parents/siblings, missing targets, repeated parameters, `HEAD`, a trailing slash, and auth rejection. The native listing uses the existing locked ICU4X collator and never starts TypeScript. The wire response only includes a location directory; the preview does not emulate TypeScript's project discovery, persistence, or Location-service activation. Host locale variants and unexpected I/O failures are not covered by this recording. A separate denied-directory smoke test confirmed that the `500` response reference appears in the Rust server log.

## Project identity: `GET /api/location`

```sh
bun rust/check-standalone.ts --location | diff -u rust/location-reference.jsonl -
bun rust/check-standalone.ts --location "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/location-reference.jsonl -
```

The probe requires Git and builds all repositories and worktrees under an isolated temp directory outside existing checkouts. Git uses no host configuration or network. The recorder checks path-derived project IDs against `SHA-1("directory:" + expectedRealPath)` before replacing them with `$DIRECTORY_ID`. The expected root commit, cached ID, and origin-derived IDs are stable and compared without normalization.

The response keeps the requested Location separate from the checkout and canonical project directories. A symlink can change the former without changing project identity. A linked worktree shares the main checkout's project ID but reports its own checkout directory. The fixtures also distinguish an empty repository's path-derived ID, a cached ID, and an origin-derived ID that takes precedence over a cache entry. Missing and unauthorized locations return `404` and `401` respectively.

The Rust preview matches all 13 recorded HTTP responses without starting TypeScript or changing the reference. It uses the system Git executable for read-only metadata commands, without network transports or the lease credentials. A separate probe checked that stdin EOF stops an in-flight Git child. For Git repositories, reproducing Git-specific identity requires Git on `PATH`; when discovery fails, the preview follows the original directory-derived fallback.

Mercurial, hosted workspaces, and project persistence/events are outside this preview. URL remotes with internationalized hosts are subject to the Rust client's existing ASCII-host parser limit.

## Project update: `PATCH /api/project/:projectID`

```sh
bun rust/check-standalone.ts --project-update | diff -u rust/project-update-reference.jsonl -
bun rust/check-standalone.ts --project-update "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/project-update-reference.jsonl -
```

One global (non-location-scoped) route was missing from the preview: only `GET /api/project` existed, so `PATCH` fell through to the 404 catch-all. The preview now patches the stored row with TS `Project.update` semantics and publishes `project.updated`: absent fields are untouched, empty `name`/icon `override`/`color` clear to null, `commands` is stored only for a non-empty `start` (otherwise null), an empty patch still bumps `time_updated`, and an unknown id is the TS `ProjectNotFoundError` (404). Two behaviors were fixed against executed TS probes rather than assumed: a relative `canonical` fails TS payload decoding as an opaque 500 `UnknownError` (`err_` ref), not a field 400, and a `location[directory]` query naming a deleted directory does **not** produce the scoped-route 204 here — TS applies the patch and returns 200. `--project-update` is byte-identical (9 rows) in the same binary; `--startup` (project list) is unchanged.

## Event stream bootstrap: `GET /api/event`

```sh
bun rust/check-standalone.ts --event | diff -u rust/event-reference.jsonl -
bun rust/check-standalone.ts --event "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/event-reference.jsonl -
```

The isolated HTTP probe records missing-auth and invalid-filter responses, the unfiltered SSE handshake, a reconnect with repeated `types` filters, and process/socket closure on stdin EOF with the stream open. It checks that `server.connected` is the first data event on both streams and that both the `evt_` ID and the v4 stream UUID are fresh before normalizing only those IDs. It records the headers and exact SSE framing. Heartbeat comments may arrive before the first data event; their relative order is not compared. The original handler schedules a heartbeat every 15 seconds; the probe records the initial comment, not sustained timing.

The Rust preview reproduces the five recorded cases without TypeScript. It derives filter literals from the existing Protocol OpenAPI at build time, and the HTTP body owns the heartbeat timer. A separate native `api get` smoke test observed the initial and periodic comments before stdin EOF closed the connection.

This covers the stdio client's Basic-auth bootstrap, not query-token auth, case-insensitive paths, duplicated path separators, event-bus delivery, filtering of later events, replay, or subscriber overflow. Do not switch `--standalone` until the client bootstrap routes are covered.

## Durable session and prompt admission

```sh
bun rust/check-standalone.ts --session-admission | diff -u rust/session-admission-reference.jsonl -
bun rust/check-standalone.ts --session-admission "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/session-admission-reference.jsonl -
```

Two isolated stdio server processes open the same temporary SQLite database in succession. The probe kills the first with `SIGKILL` as soon as it confirms admission with `resume: false`, without a graceful shutdown. The second reads the original session and pending prompt, retries with changed content, metadata, and delivery, then checks there is still one unchanged inbox item and no visible message. The probe verifies persisted timestamps and the path-derived project ID before normalizing them.

The Rust implementation uses bundled SQLite through `rusqlite` only under `native-stdio-preview`. Its private database defaults to `native-preview/sessions.sqlite` under the OpenCode data directory. An explicit `OPENCODE_DB` is for isolated runs; an existing non-preview database is refused, not migrated. This slice implements session creation and reads, plain-text admission (`resume: false` parks the item; the default resumes execution), inbox reads and unpaginated message reads. Attachments, exact schema-error wording, lifecycle SSE, and legacy storage compatibility are not covered. All eight recorded HTTP cases match on Linux, and the Rust unit and dependency-allowlist tests pass.

## Active sessions: `GET /api/session/active`

```sh
bun rust/check-standalone.ts --session-active | diff -u rust/session-active-reference.jsonl -
bun rust/check-standalone.ts --session-active "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/session-active-reference.jsonl -
```

The first command matches the six recorded TypeScript responses. The probe starts the original server in a temporary directory with an in-memory database and a synthetic model on loopback. A held model response keeps real execution active; the probe releases it, waits for execution to go idle, and verifies the assistant's reply in session history. A prompt admitted with `resume: false` stays out of the active map.

The Rust preview matches all six recorded HTTP responses without TypeScript. A process-local run coordinator (port of `SessionRunCoordinator`) owns one busy period per session: prompt admission wakes it, delivery consumes the inbox rows and inserts the visible messages in the same transaction, one model step runs through `opencode-ai` (OpenAI-compatible chat completions from `OPENCODE_CONFIG_CONTENT`), and `POST /api/experimental/session/:sessionID/wait` resolves when the coordinator goes idle. `GET /api/session/active` reads that same coordinator's map — never durable claims, inbox rows, or a client-projected status.

Coverage limits: tool calls are not executed yet (a step that asks for tools ends as a recorded assistant error), attachments are rejected, and lifecycle SSE does not carry execution events. The model step resolves providers only from `OPENCODE_CONFIG_CONTENT` with `@opencode/ai/providers/openai-compatible` packages.

## VCS, projects and configuration: `GET /api/vcs`, `GET /api/project`, `GET /api/config`

```sh
bun rust/check-standalone.ts --startup | diff -u rust/startup-reference.jsonl -
bun rust/check-standalone.ts --startup "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/startup-reference.jsonl -
```

The fixture builds a plain directory, a git checkout on `main`, a feature-branch worktree, a detached worktree, and an empty repo, plus a global config, a project `.opencode/opencode.jsonc`, and inline `OPENCODE_CONFIG_CONTENT`. TS refreshes VCS branch info from a forked reconcile after location boot, so the recorded reference includes its pre-refresh empty `poll` reads; the Rust preview resolves branches synchronously and the diff excludes those `poll` rows. All non-poll cases match: plain locations return `{branch:{}}`, git locations return current/default branches, missing locations return `404`, and unauthorized requests return `401`.

Project rows now persist in the preview database (schema v2 adds a `project` table; v1 databases gain it in place without touching session rows). Location resolution upserts through the same path session creation uses, listing excludes archived rows unless `archived=true`, and ordering is `time_active` desc then `id` asc like TS. Config discovery covers the global directory, ancestor `opencode.json{,c}` files, project `.opencode` directories (with their directory markers), and the inline content document last; `OPENCODE_DISABLE_PROJECT_CONFIG=1` still skips filesystem project sources. Managed/system policies, wellknown and integration documents, plugin-supplied documents, the project-overlay directory, and live config reload are not implemented yet.

## Session interrupt: `POST /api/session/:sessionID/interrupt`

```sh
bun rust/check-standalone.ts --session-interrupt | diff -u rust/session-interrupt-reference.jsonl -
bun rust/check-standalone.ts --session-interrupt "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/session-interrupt-reference.jsonl -
```

TS returns the bare `{ interrupted }` success schema (no `data` wrapper), a `SessionNotFoundError` 404 for unknown sessions, and a 400 `Params` error for IDs not starting with `ses`. The Rust preview matches all seven recorded cases against a fixture model whose response is held open: idling interrupt is a no-op (`false`), interrupting the held call returns `true`, the step settles as assistant `finish: "error"` with `{ type: "aborted", message: "Step interrupted" }` and idle outcome `interrupted`, and a later interrupt reports `false` again. Interruption is cooperative: the coordinator flips the generation's `watch` stop flag and the runner's stream loop observes it via `tokio::select`, keeping whatever text was already streamed. `?resume=true` claims a steer-scoped successor at settle (queued prompts stay parked), mirroring TS `SessionExecution.interrupt`; the recorded probe covers the no-resume path, and the resume successor is covered by the coordinator unit test.

## Location catalogs: agents, commands, skills, references, providers, models

```sh
bun rust/check-standalone.ts --catalogs | diff -u rust/catalogs-reference.jsonl -
bun rust/check-standalone.ts --catalogs "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/catalogs-reference.jsonl -
```

TS catalogs settle asynchronously (the first reads are cold empty snapshots recorded as `poll` rows); the Rust preview resolves synchronously, so the diff excludes `poll` rows. All non-poll cases match for agents (builtin defaults, global permissions, config and markdown overlays, `disabled` removal, default reordering, browser deny rules), commands (builtins, config, markdown), skills (builtins with the API-section replacement and the report diagnostics snapshot, config directories, `skills` items, `.claude`/`.agents` compatibility roots), references (builtin `files`, local and git entries), configured providers/models (overlay merges, inherited package/settings/headers/body, low/medium/high reasoning variants), and the default model. Missing agents/providers, missing locations, and unauthorized reads return the same `404`/`401` shapes as TS.

Coverage limits: the bundled models.dev snapshot is vendored as a trimmed `opencode`-only slice (`catalogs/assets/models-dev-opencode.json`, derived from `packages/core/src/models-dev/snapshot.txt` without touching it) and normalized with the TS rules for that provider; the rest of the catalog (other providers, speed/promotion date-cost views, provider-plugin overlays) is not decoded yet. Remote skill URLs, MCP prompts/skills, integration and wellknown documents, live reload/watchers, and the session-derived default-model fallback are not implemented.
## Full models.dev catalog: `GET /api/provider`, `GET /api/model`, `GET /api/model/default`

```sh
bun rust/check-standalone.ts --catalog-full | diff -u rust/catalog-full-reference.jsonl -
bun rust/check-standalone.ts --catalog-full "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/catalog-full-reference.jsonl -
```

The `--catalog-full` mode spawns the server with an empty `OPENCODE_CONFIG_CONTENT = {}` (no fixture provider) and polls `/api/provider` and `/api/model` until they settle, then records the settled lists, the default model, and an unauthorized read. Both TS and Rust return exactly one available provider (`opencode`, force-enabled with the public key when signed out) and its 13 free chat models in the same order — TS `preferFree` puts `big-pickle`, `deepseek-v4.1-flash-free`, and `muse-spark-1.3-contributor-free` first, and the derived default model is `big-pickle` on both. All other catalog providers are unavailable without env/config connections (every snapshot provider lists env vars), so they do not appear; with a connection they are offered through the same `Provider.available` rule.

The Rust decoder (`preview/catalogs/models_dev.rs`, `variant.rs`, `aisdk_native.rs`, `provider_packages.rs`) ports `ModelsDev.normalize`, `route`/`loadable`, cost tiers, dated multipliers/promotions evaluated against today's UTC day, service-tier speeds, all `Variant` protocols selected via the generated package table, `AISDKNative.native` (host maps, Mantle, Azure chat), the plugin `snapshots()` filter (deprecated, Bedrock profile-only ids, non-text chat), `OPENCODE_MODELS_PATH` with v1→v2 conversion, and the `model_speeds`/`model_promotions` flag views. The catalog decodes once per process and is warmed up off the request path; the first provider read after warm-up is ~1s on the dev host (the 5s probe timeout previously aborted cold decodes).
The flags mode (`--catalog-flags`, `OPENCODE_FLAGS=model_speeds,model_promotions`) and the connected-provider mode (`--catalog-env`, `ANTHROPIC_API_KEY` set so `anthropic` is available) record the same routes; both match TS exactly, including service-tier speeds marked in `experimental.speed`, dated promotions, and Anthropic fast-tier multiplier pricing (`{text: 2}` factors apply to every price path).
## Session tool execution: `POST /api/session/:sessionID/prompt` with tools

```sh
bun rust/check-standalone.ts --session-tools | diff -u rust/session-tools-reference.jsonl -
bun rust/check-standalone.ts --session-tools "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/session-tools-reference.jsonl -
```

The fixture model first asks for a file read (`fixture.txt` containing `hello tools`), then answers `Tool result received.` only when the continuation carries the tool result. TS routes this through Code Mode (`execute` calling `tools.read`); the Rust preview executes the direct `read` tool (read-only, canonical-path constrained to the session location) — the recorded row therefore differs only in the invoked tool name (`execute` vs `read`), with the same two assistant steps, settled completed tool state containing the file text, and final answer. The runner reloads durable history per step (no in-memory loop across drains), persists each step as its own assistant message (tool calls with `completed`/`error` state, unsettled calls settled as aborted/result-missing like the TS publisher), and bounds continuation by the agent step allowance. Attachments, permissions/questions, shell/edit/write tools, and lifecycle SSE execution events are still open.
## Session execution events: `GET /api/event` during a run

```sh
bun rust/check-standalone.ts --session-events | diff -u rust/session-events-reference.jsonl -
bun rust/check-standalone.ts --session-events "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/session-events-reference.jsonl -
```

With an SSE subscription open, a prompt that reads a file and continues produces, on both servers, `server.connected` followed by `session.step.started`, `session.step.first-token`, `session.tool.called`, `session.tool.success`, `session.step.streamed`, and `session.step.ended` (x2 steps). Rust additionally emits `session.text.started/delta/ended` on the answering step, which this TS capture did not include. Rust now also publishes inbox/execution/usage bookkeeping (`session.inbox.enqueued` on admit, `session.execution.started` on coordinator claim, `session.inbox.delivered` on promotion, `session.usage.updated` on settle) in the same relative order as TS. `session.tool.progress`/`session.tool.durable` are implemented in the pipeline (`StepEvent::ToolProgress`/`ToolDurable` with the generated types): `progress` publishes only on real tool updates (TS callers: shell `{shellID}`, subagent, websearch provider, Code Mode jobs — none of which the foreground preview builtins stream, and an empty fabricated update was verified wrong and removed), and `durable` publishes only for `execute` (the sole durable-start tool in TS, saving its run ID). In this probe TS takes the Code Mode `execute` path (hence its two `progress` + one `durable`) while Rust takes the direct `read` path, so those three events remain the recorded form divergence. Event IDs (fresh `evt_` per event) and timestamps always differ and are not compared. Subscribers can filter with repeated `types=` params, `rpc.` filters pass through, and a lagging subscriber drops live events instead of back-pressuring the runner.
## Session subagent tool: child spawn with `{sessionID,status}` progress

The preview now registers a real `subagent` tool (TS `SubagentTool` subset):
parent lookup, `experimental.subagent_depth` walk (default 1, TS exact
message), agent resolution via the effective catalog (`Unknown agent: …`,
`Agent … cannot run as a subagent` for primary mode), `subagent` permission
on the agent id, model override parsing (`provider/model#variant`, agent
model fallback, parent model last), create-or-continue semantics (child
must belong to the caller; agent/model switch on continue), then the real
progress publication through the execution-context sink —
`session.tool.progress {sessionID, status:"running"}` before prompting the
child (fresh children admitted with the spawn prefix and **not** woken
here, like TS `resume:false`; running continuations join their run) — and
TS's immediate background result text. Verified: new mode
`--session-subagent` is **diff-clean** TS vs Rust
(`tool:"subagent"`, child agent `general`, `progressShape:true` in both).
The earlier disposition now reads: `progress` publishes for shell
(`{shellID}`) and subagent (`{sessionID,status}`) in the preview; websearch
provider progress remains open (no providers registered).

## Session shell tool background: registered runs, `{shellID}` progress, synthetic completion

```sh
bun rust/check-standalone.ts --session-shell-background  # record TS rows -> rust/session-shell-background-reference.jsonl
bun rust/check-standalone.ts --session-shell-background <opencode-native>
```

The preview `shell` tool now uses the shared shell registry
(`shell::spawn_registered`: capture file, `sh_<id>`, watcher, eviction):
`background: true` returns TS's running result immediately
(`Command moved to the background (shell ID: …)`, `output` notice,
`fullOutputPath`, `pid`, `exitCode: null`), a foreground call that exceeds
its timeout moves to the background with TS's timeout sentence instead of
erroring, and completion admits the synthetic
`<background-result kind="shell" …>` notification and wakes the session. At
start, the tool reports real progress through its execution context:
`session.tool.progress {shellID}` (new sink in `opencode-ai`
`ToolExecuteContext.progress`, threaded through
`LoopOptions::progress` → `ToolRuntime::run_tools_with_progress`; `None`
everywhere else). Verified Rust rows: running notice with shell ID,
`notified: true`, `progressHasShellID: true`. **Now diff-clean**: inside
`execute`, the Code Mode shell input omits `background`/`timeout` (TS
`CodeModeInput`), so the fixture's `sleep 1` runs in the foreground to
completion — no background notice and no separate completion notification,
matching TS; and inner tool progress is turned into Code Mode `toolCalls`
rows (hooks) instead of leaking as exterior `execute` metadata, so
`progressHasShellID` is false on the outer call while direct `--session-shell`
keeps its real `{shellID}` progress.

## Session shell tool: foreground execution in the session root

```sh
bun rust/check-standalone.ts --session-shell | diff -u rust/session-shell-reference.jsonl -
bun rust/check-standalone.ts --session-shell "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/session-shell-reference.jsonl -
```

The fixture model runs `printf shell-marker-42` and answers only when the continuation carries the marker. TS routes through Code Mode `execute` (`tools.shell`); Rust executes the direct `shell` tool: platform shell (`sh -c` on Unix) in the session root (or a `workdir` canonicalizing inside it), foreground only, with timeout and combined stdout/stderr truncated at 30k chars, returning the `exitCode`/`truncated`/`wallTimeSeconds`/`output` shape. The recorded row differs only in the invoked name (`execute` vs `shell`). Background jobs, permission prompts, and machines are still open.
## Session write tool: confined file creation

```sh
bun rust/check-standalone.ts --session-write | diff -u rust/session-write-reference.jsonl -
bun rust/check-standalone.ts --session-write "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/session-write-reference.jsonl -
```

The fixture model writes `written.txt` with `write-marker-7` and answers only when the continuation confirms the write; the probe then reads the file from disk and asserts the exact content. TS routes through Code Mode `execute`; Rust executes the direct `write` tool confined to the session location (parent canonicalized inside the root, missing parents created), reporting `Created/Wrote file successfully: <path>` like the TS leaf. The recorded row differs only in the invoked name (`execute` vs `write`).
## Session prompt attachments: text file admission

```sh
bun rust/check-standalone.ts --session-attach | diff -u rust/session-attach-reference.jsonl -
bun rust/check-standalone.ts --session-attach "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/session-attach-reference.jsonl -
```

A prompt carrying a `data:text/plain;base64,...` attachment named `notes.txt` is admitted on both servers, persisted on the user message, lowered to a text part (`Attached file: notes.txt` + decoded body) for the model, and the fixture answer completes the turn — byte-identical recorded row. `file:` URIs confined to the session location are read the same way. Media attachments (image/PDF/audio/video), `media:` refs, and agent/skill attachments are still refused explicitly.
## Session edit tool: exact-match replacement

```sh
bun rust/check-standalone.ts --session-edit | diff -u rust/session-edit-reference.jsonl -
bun rust/check-standalone.ts --session-edit "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/session-edit-reference.jsonl -
```

The fixture model replaces `before-marker` with `after-marker` in `editable.txt`; the probe reads the file back from disk and asserts the exact edited content on both servers (TS via Code Mode `execute`, Rust via direct `edit`). The Rust leaf mirrors the TS exact tier and error messages (identical/empty/not-found/multiple-unchanged); typographic and trailing-whitespace retry tiers, region line-ending preservation, formatters, permission prompts, and diff metadata are later slices.
## Session glob tool: confined path search

```sh
bun rust/check-standalone.ts --session-glob | diff -u rust/session-glob-reference.jsonl -
bun rust/check-standalone.ts --session-glob "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/session-glob-reference.jsonl -
```

The fixture model searches `**/*.txt` over a workspace containing `fixture.txt` and `sub/nested.txt`; the continuation must carry `fixture.txt`. TS reaches the glob tool through Code Mode `Bun.Glob` (the `glob` tool itself is not in the default Code Mode catalog and `search` does not surface it in this build); Rust executes the direct confined `glob` (recursive walk, `**`/`*`/`?` segments, hidden skipped unless requested, `.git` always skipped, limit 100). The recorded row differs only in the invoked name (`execute` vs `glob`).
## Session grep tool: confined content search

```sh
bun rust/check-standalone.ts --session-grep | diff -u rust/session-grep-reference.jsonl -
bun rust/check-standalone.ts --session-grep "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/session-grep-reference.jsonl -
```

The fixture searches for the literal `grep-marker` in `fixture.txt`; the continuation must carry both the marker and the filename, then the final answer completes the turn on both servers. TS reaches search through Code Mode `execute` + `tools.shell` (`grep` is not in the Code Mode catalog of this build — `search("grep")` returns empty); Rust executes the direct confined `grep` (regex or literal, `include` glob filter, case sensitivity, newest-first bound at 100 matches, TS-shaped rendering). The recorded row differs only in the invoked name (`execute` vs `grep`). Ripgrep-backed semantics (gitignore, submatch windows, binary handling) are a later slice.
## Session media attachments: image prompts

```sh
bun rust/check-standalone.ts --session-attach-media | diff -u rust/session-attach-media-reference.jsonl -
bun rust/check-standalone.ts --session-attach-media "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/session-attach-media-reference.jsonl -
```

A prompt carrying a 4x4 PNG as a `data:image/png` attachment is admitted on both servers, persisted on the user message, lowered to a media part the model actually receives, and the fixture answer completes the turn — byte-identical recorded row. TS normalizes/resizes images on admission; the preview passes bytes through as a media part without normalization or media bounds. Audio/video, `media:` refs, PDF password checks, and agent/skill attachments are still refused or unimplemented.
## Session patch tool: multi-file patch application

```sh
bun rust/check-standalone.ts --session-patch | diff -u rust/session-patch-reference.jsonl -
bun rust/check-standalone.ts --session-patch "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/session-patch-reference.jsonl -
```

One patch adds `created.txt` and updates `existing.txt` (`old-marker` -> `new-marker`); the probe reads both files back from disk and asserts exact contents on both servers. TS reaches the operations through Code Mode `execute` primitives (`write`+`edit`, since `patch` is not in this build's Code Mode catalog); Rust executes the direct `patch` tool: `@opencode/util/patch` parse/derive port (heredoc unwrap, boundary/hunk errors, `@@` context seek with exact/rstrip/trim/normalized tiers, blank-line fallback), confined to the session location. Move, formatters, permissions, BOM/formatter sync, and diff metadata are later slices. The recorded row differs only in the invoked name (`execute` vs `patch`).
## Session skill tool: builtin skill loading

```sh
bun rust/check-standalone.ts --session-skill | diff -u rust/session-skill-reference.jsonl -
bun rust/check-standalone.ts --session-skill "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/session-skill-reference.jsonl -
```

The fixture model loads the `opencode` skill; the continuation must carry the `<skill_content>` envelope with the skill body, then the final answer completes the turn on both servers (TS via Code Mode `execute`, Rust via direct `skill`). The Rust leaf serves the bundled builtin assets (`opencode`, `report`, `browser`, `codemode-agents`) with the same envelope as `Skill.toModelOutput`. Disk-discovered skills, permission approval, and file sampling are later slices.
## Session permissions: configured deny

```sh
bun rust/check-standalone.ts --session-permission | diff -u rust/session-permission-reference.jsonl -
bun rust/check-standalone.ts --session-permission "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/session-permission-reference.jsonl -
```

With `permissions: [{action:"read",resource:"*",effect:"deny"},{action:"shell",...}]` in `OPENCODE_CONFIG_CONTENT`, a read/shell request never executes on either server: TS filters the denied tool out of the Code Mode catalog (the `execute` call fails with `Unknown tool`), while Rust evaluates last-match-wins rules (config -> agent -> session, default allow-all only when no rules are configured, mirroring the preview's headless posture) and settles the tool as `error` with `Permission denied: read`. `ask` without an interactive responder fails explicitly. The interactive permission/question UI (forms, replies, saved approvals) is still open.
## Session agent/skill attachments: prompt admission

```sh
bun rust/check-standalone.ts --session-attach-skills | diff -u rust/session-attach-skills-reference.jsonl -
bun rust/check-standalone.ts --session-attach-skills "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/session-attach-skills-reference.jsonl -
```

A prompt carrying `agents: [{name:"build"}]` and `skills: [{id:"opencode"}]` is admitted on both servers: agents persist as-is, the skill resolves to its prepared `<skill_content>` text (builtin assets; unknown ids fail with `Skill not found`), and history lowering puts skill text ahead of the user text exactly like TS `toLLMMessages`. Byte-identical recorded row. Disk-discovered skill resolution beyond the builtin table is still open.
## Session audio attachments: unsupported-media degradation

```sh
bun rust/check-standalone.ts --session-attach-av | diff -u rust/session-attach-av-reference.jsonl -
bun rust/check-standalone.ts --session-attach-av "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/session-attach-av-reference.jsonl -
```

A prompt carrying a WAV attachment as a `data:audio/wav` URL is admitted and persisted on both servers; because the fixture model declares no audio input (and the preview package is not a Gemini API), history lowering replaces the media with TS's `ERROR: Cannot read "clip.wav" (this model does not support audio input). Inform the user.` text instead of sending unsupported media to the provider. Byte-identical recorded row. True audio/video delivery on Gemini APIs and media bounding remain open.


## Session message pagination: `GET /api/session/:sessionID/message` query options

```sh
bun rust/check-standalone.ts --session-messages | diff -u rust/session-messages-reference.jsonl -
bun rust/check-standalone.ts --session-messages "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/session-messages-reference.jsonl -
```

With a tool turn persisted (user, two assistants, idle), `limit` (default 50, 1..200), `order` (default `desc`), `type` filter-before-pagination, and opaque `cursor` (`previous`/`next`, base64url JSON `{id,order,direction}`) match TS byte-for-byte in the recorded probe, including `InvalidCursorError` (400) for bad cursors and for cursor+order combinations. `page` semantics follow `SessionStore.messageRows` (direction flips the requested order; `previous` pages come back oldest-first within the page).

## Session inbox operations: cancel and delivery update

```sh
bun rust/check-standalone.ts --session-inbox-ops | diff -u rust/session-inbox-ops-reference.jsonl -
bun rust/check-standalone.ts --session-inbox-ops "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/session-inbox-ops-reference.jsonl -
```

With a parked (`resume:false`) queue prompt: `DELETE …/inbox/:inboxID` cancels it (204), a second cancel is a 204 no-op, and an unknown session is the shared `SessionNotFoundError` 404. `PATCH …/inbox/:inboxID {delivery:"steer"}` flips a queued item to steer (204, publishes `session.inbox.delivery.changed`, wakes execution so the prompt runs) and `… {delivery:"queue"}` on an already-delivered item is the TS-shaped 409 `ConflictError` (`Pending input cannot change to queue: <id>`). Byte-identical recorded rows (the random inbox id is normalized to a boolean in the probe record).

## Session message get: `GET /api/session/:sessionID/message/:messageID`

```sh
bun rust/check-standalone.ts --session-message-get | diff -u rust/session-message-get-reference.jsonl -
bun rust/check-standalone.ts --session-message-get "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/session-message-get-reference.jsonl -
```

One visible message resolves by id inside its session (200 with the message), a missing message is the TS-shaped `MessageNotFoundError` 404 (`sessionID`/`messageID`/`Message not found: <id>`), and a missing session is `SessionNotFoundError` (checked first) — byte-identical recorded rows.

## Session synthetic admission: `POST /api/session/:sessionID/synthetic`

```sh
bun rust/check-standalone.ts --session-synthetic | diff -u rust/session-synthetic-reference.jsonl -
bun rust/check-standalone.ts --session-synthetic "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/session-synthetic-reference.jsonl -
```

A synthetic item admitted parked (`resume:false`, queue) persists in the inbox; same-session retries by id return the stored payload (first admission wins); patching it to steer publishes `session.inbox.delivery.changed`, wakes execution, and delivers a `synthetic` visible message with the original text; reusing the delivered id reconciles to the stored item (200, requested delivery) exactly like TS `promotedFromMessage`; unknown sessions are `SessionNotFoundError`. Byte-identical recorded rows.

## Session shell endpoint: `POST /api/session/:sessionID/shell`

```sh
bun rust/check-standalone.ts --session-shell-user | diff -u rust/session-shell-user-reference.jsonl -
bun rust/check-standalone.ts --session-shell-user "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/session-shell-user-reference.jsonl -
```

A user shell command (`printf user-shell-marker`) runs in the session root, persists a `shell` message (`exited`, combined output) plus the synthetic `background-result` user notification (`The following shell command was executed by the user: …`), publishes `session.shell.started/ended`, answers 204, and unknown sessions are `SessionNotFoundError` — byte-identical recorded rows. Daemon/background observation, output files, and timeouts remain later slices (foreground only here).

## Session skill activation: `POST /api/experimental/session/:sessionID/skill`

```sh
bun rust/check-standalone.ts --session-skill-activate | diff -u rust/session-skill-activate-reference.jsonl -
bun rust/check-standalone.ts --session-skill-activate "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/session-skill-activate-reference.jsonl -
```

Activating the builtin `opencode` skill appends its `skill` message (via the `Continue` wake), publishes `session.skill.activated`, and resumes execution so the model answers from history including the skill text — byte-identical recorded rows. Unknown skills are `SkillNotFoundError` (404) and unknown sessions `SessionNotFoundError`. The wake is a forced continuation (`force` through the coordinator), so it steps even with no promotable inbox item, matching TS `execution.resume` → `Continue`.

## Session command endpoint: `POST /api/session/:sessionID/command`

```sh
bun rust/check-standalone.ts --session-command | diff -u rust/session-command-reference.jsonl -
bun rust/check-standalone.ts --session-command "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/session-command-reference.jsonl -
```

A config command (`greet` with template `Say hello to $1 from \`printf from-shell\`.`) expands `$1` and the shell interpolation, prompts the session with the resulting text (204), and the model answers — byte-identical recorded rows. Unknown commands are `CommandNotFoundError` (404) and unknown sessions `SessionNotFoundError`. Subagent spawning, agent/model switching, and Code Mode catalog filtering of commands are later slices.

## Session context: `GET /api/session/:sessionID/context`

```sh
bun rust/check-standalone.ts --session-context | diff -u rust/session-context-reference.jsonl -
bun rust/check-standalone.ts --session-context "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/session-context-reference.jsonl -
```

Active-context messages (`SessionHistory.load(.., "latest")`: every row from the latest completed compaction on, oldest first; without compactions, the whole transcript) match byte-for-byte, including the shared `SessionNotFoundError` 404.

## Session background endpoint: `POST /api/session/:sessionID/background`

```sh
bun rust/check-standalone.ts --session-background | diff -u rust/session-background-reference.jsonl -
bun rust/check-standalone.ts --session-background "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/session-background-reference.jsonl -
```

On an idle session with no backgroundable jobs, both servers answer 204 with no state change (TS `jobs.backgroundAll` returns empty and the synthetic notice is skipped); unknown sessions are `SessionNotFoundError`. Byte-identical recorded rows. Moving live foreground tools (shell/Code Mode jobs) to background observation is still open.

## Session generate endpoint: `POST /api/session/:sessionID/generate`

```sh
bun rust/check-standalone.ts --session-generate | diff -u rust/session-generate-reference.jsonl -
bun rust/check-standalone.ts --session-generate "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/session-generate-reference.jsonl -
```

A transient generation over current context plus the prompt returns `{text, tokens, cost}` without persisting any message (history stays empty), counts usage toward the session totals, and unknown sessions are `SessionNotFoundError` — byte-identical recorded rows. Forced output-tool mode (`output` schema) and title generation are later slices.

## Session switch/update: `POST /agent`, `POST /model`, `PATCH /api/session/:sessionID`

```sh
bun rust/check-standalone.ts --session-switch | diff -u rust/session-switch-reference.jsonl -
bun rust/check-standalone.ts --session-switch "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/session-switch-reference.jsonl -
```

Agent/model switch (204, durable `session.agent.selected`/`session.model.selected`, re-selection a no-op — agent falls back to the last assistant step, model variant defaults to `default`) and `PATCH` update (title/metadata/permissions/archived 204, `time.updated` bumped, experimental cwd in metadata preserved) persist byte-identically; unknown sessions are `SessionNotFoundError`. Empty-title regeneration (`SessionTitle.generate`) is not yet ported: accepted and ignored.

## Session remove endpoint: `DELETE /api/session/:sessionID`

```sh
bun rust/check-standalone.ts --session-remove | diff -u rust/session-remove-reference.jsonl -
bun rust/check-standalone.ts --session-remove "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/session-remove-reference.jsonl -
```

Deleting a session interrupts/awaits idle, removes the subtree parent-first (inbox/messages cascade), publishes `session.deleted`, and answers 204; both parent and child then 404 `SessionNotFoundError` — byte-identical recorded rows.

## Session move endpoint: `POST /api/session/:sessionID/move`

```sh
bun rust/check-standalone.ts --session-move | diff -u rust/session-move-reference.jsonl -
bun rust/check-standalone.ts --session-move "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/session-move-reference.jsonl -
```

An idle move resolves the destination project (tool-path `~`/relative expansion, subpath from the canonical project root), cancels pending inbox items, rewrites location/project/subpath, publishes `session.moved`, and propagates to direct children in the source directory — 204 byte-identical. Missing destinations are `InvalidRequestError` (400 `Directory does not exist: …`); unknown sessions are `SessionNotFoundError`. The active step-boundary handoff (pending `move` inbox item) is wired but not yet probe-verified.

## Session compact endpoint: `POST /api/session/:sessionID/compact`

```sh
bun rust/check-standalone.ts --session-compact | diff -u rust/session-compact-reference.jsonl -
bun rust/check-standalone.ts --session-compact "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/session-compact-reference.jsonl -
```

Compaction admission is idempotent (`SessionInbox.admitCompaction`): a fixed id admits `{id, type:"compaction", delivery:"steer", payload:{}}` (200 with the enqueued item), retries return the stored item, a second id returns the already-pending compaction, a non-`msg_` id is the shared `InvalidRequestError` 400, and unknown sessions are `SessionNotFoundError` — byte-identical recorded rows. The summary run/consumption of the pending control is a later slice (the wake is wired; delivery of `compaction`/`move` controls into the runner is still open).

## Session list endpoint: `GET /api/session`

```sh
bun rust/check-standalone.ts --session-list | diff -u rust/session-list-reference.jsonl -
bun rust/check-standalone.ts --session-list "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/session-list-reference.jsonl -
```

`Session.list` over `time.updated` (id tiebreak), effective direction flipped for `previous` anchors with rows reversed back, filters for directory/project+subpath/title GLOB search/parent (`null` = roots)/archived, default limit 50, opaque base64url JSON cursors carrying filters+order+anchor, `SessionsResponse` at the root (no `data` wrapper), `InvalidCursorError` on bad cursors and the shared query-validation `InvalidRequestError` on bad `limit` — byte-identical recorded rows.

## Session fork endpoint: `POST /api/session/:sessionID/fork`

```sh
bun rust/check-standalone.ts --session-fork | diff -u rust/session-fork-reference.jsonl -
bun rust/check-standalone.ts --session-fork "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/session-fork-reference.jsonl -
```

Forking copies the parent's settled history (running assistant/shell/compaction rows excluded) up to the boundary (`through` newest, or strictly `before` a message) under event-derived ids, with the parent's location/project/agent/model/metadata/permissions, `forkTitle` `(fork #N)`, zeroed usage and `fork:{sessionID,boundary}` — byte-identical recorded rows. Missing parent/message are 404 `SessionNotFoundError`/`MessageNotFoundError`; empty histories are `InvalidRequestError` (`empty_session`). Instruction-state seeding, blob externalization and the fork hook are later slices.

## Filesystem read/find: `GET /api/fs/read/*`, `GET /api/fs/find`

```sh
bun rust/check-standalone.ts --fs-read-find | diff -u rust/fs-read-find-reference.jsonl -
bun rust/check-standalone.ts --fs-read-find "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/fs-read-find-reference.jsonl -
```

`fs.read` streams one location-confined file (lexical + canonical containment, `FileNotFoundError` escape/missing) with `W/"<size-hex>-<mtime-hex>"` ETag, Last-Modified, `private, no-cache, no-transform`, download headers (CSP/referrer/nosniff, disposition), single-range 206 (incl. suffix), 416 unsatisfiable and 304 revalidation — byte-identical recorded rows. `fs.find` walks the location and fuzzy-ranks (score desc, shorter path, fff scan-order tiebreak), type/limit filters applied — byte-identical on the fixture (TS uses fff/ripgrep+fuzzysort; the preview uses a plain walk + subsequence score, gitignore/protected-dir semantics are a later slice).

## Config shells + VCS status/branches: `GET /api/config/shell`, `GET /api/vcs/status`, `GET /api/vcs/branch`

```sh
bun rust/check-standalone.ts --vcs-shells | diff -u rust/vcs-shells-reference.jsonl -
bun rust/check-standalone.ts --vcs-shells "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/vcs-shells-reference.jsonl -
```

`config.shells` lists `/etc/shells` entries that exist and are executable (`fish`/`nu` not acceptable), `vcs.status` maps porcelain v1 `-z` through TS `kind` with HEAD numstat counts (untracked files count their lines as additions), and `vcs.branch` lists `for-each-ref` names (symrefs excluded, search/limit applied) — byte-identical recorded rows on the fixture repo.

## VCS diff/base: `GET /api/vcs/diff`, `GET /api/vcs/base`

```sh
bun rust/check-standalone.ts --vcs-diff | diff -u rust/vcs-diff-reference.jsonl -
bun rust/check-standalone.ts --vcs-diff "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/vcs-diff-reference.jsonl -
```

`vcs.diff` in all three modes (working = HEAD→worktree + untracked, branch = merge-base→worktree, committed = merge-base→HEAD) matches byte-for-byte, including per-file patch text (`git diff --patch` chunks, `--no-index /dev/null` for untracked), numstat counts and the `kind` mapping. One recorded divergence remains in `vcs.base`, now verified as a TS selection-timing window (direct TS probes): cold `base` is `null`; the first `status` is still `[]`, and `base` immediately after it is still `null`, but after any further request (or a second `status`) TS resolves `{name:"main", source:"default"}` — provider selection lands asynchronously after the first scoped read. The preview now gates identically at the observable level (unbooted → `null`; booted via location/status read → resolved), but its synchronous boot resolves one request earlier than TS's async `notify → refresh`, so the harness's immediate `status → base` sequence differs by that one step. Reproducing the window would require artificial delays/counters per request sequence; not faked. The probe records only the shape for base (`hasBase`/`name`) and the diff rows carry the parity.

## Session diff endpoint: `GET /api/session/:sessionID/diff`

```sh
bun rust/check-standalone.ts --session-diff | diff -u rust/session-diff-reference.jsonl -
bun rust/check-standalone.ts --session-diff "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/session-diff-reference.jsonl -
```

Turn-range resolution mirrors `SessionDiff.turn` (anchor/last user lookup, idle-marker window with legacy fallback, location-span rejection, `InvalidRequestError` with `field` for non-user/precedes/span, `MessageNotFoundError` 404, empty when no anchor). Without captured snapshots the diff is `[]` on both servers — byte-identical recorded rows. Snapshot capture per step (and the resulting non-empty diffs) is a later slice.

## Session log endpoint: `GET /api/experimental/session/:sessionID/log`

```sh
bun rust/check-standalone.ts --session-log | diff -u rust/session-log-reference.jsonl -
bun rust/check-standalone.ts --session-log "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/session-log-reference.jsonl -
```

The preview keeps no durable event log, so replay is empty and the stream carries the single `log.synced` marker with `seq: 0` (the session-creation watermark), including for `after` beyond the end; unknown sessions are `SessionNotFoundError` — byte-identical recorded rows. `follow=true` streams live bus events for the aggregate (heartbeat keepalive); durable replay is a later slice.

## Session view/environment: `POST /api/session/:sessionID/view`, `PUT /api/session/:sessionID/environment`

```sh
bun rust/check-standalone.ts --session-view-env | diff -u rust/session-view-env-reference.jsonl -
bun rust/check-standalone.ts --session-view-env "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/session-view-env-reference.jsonl -
```

`view` advances the monotone `time.viewed` watermark only to the last idle time (future/stale values are 204 no-ops) and publishes `session.viewed`; `environment` replaces the process-local per-session variables applied to shell commands (`Command::env`, captured per drain) — byte-identical recorded rows, unknown sessions are `SessionNotFoundError`.

## Session transfer: `GET /api/experimental/session/:sessionID/export`, `POST /api/experimental/session/import`

```sh
bun rust/check-standalone.ts --session-transfer | diff -u rust/session-transfer-reference.jsonl -
bun rust/check-standalone.ts --session-transfer "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/session-transfer-reference.jsonl -
```

Export returns the session plus settled messages in durable order (running assistant/shell/compaction excluded; idle markers transfer), with `sanitize=true` redacting title/directory/text like TS. Import inserts at the resolved project location with busy/viewed/outcome clamping, `Session already exists` / `Session messages already exist` 409 conflicts (destination row never created on message conflicts), unknown parent/session 404 — byte-identical recorded rows.

## Filesystem write: `POST /api/experimental/fs/write`

```sh
bun rust/check-standalone.ts --fs-write | diff -u rust/fs-write-reference.jsonl -
bun rust/check-standalone.ts --fs-write "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/fs-write-reference.jsonl -
```

Writes the raw body to a location-relative or absolute path (not confined, unlike read), creating parent directories and returning the resolved absolute path; missing `path` is the shared `Missing key` query error — byte-identical recorded rows (TS requires a non-JSON content type for the raw body).

## Shell group: `GET/POST /api/shell`, `GET /api/shell/:id`, `GET /api/shell/:id/output`, `DELETE /api/shell/:id`

```sh
bun rust/check-standalone.ts --shell-group | diff -u rust/shell-group-reference.jsonl -
bun rust/check-standalone.ts --shell-group "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/shell-group-reference.jsonl -
```

Create spawns the command in the location with combined capture to file and `shell.created`/`shell.exited`/`shell.deleted` events; get reports status/exit/signal, output pages by byte cursor (default 64KiB, UTF-8 edge-safe), list shows only running commands, remove terminates+deletes (unknown id is a 204 no-op) and missing gets are `ShellNotFoundError` — byte-identical recorded rows. Daemon/pty-backed adoption and env-secret redaction are later slices.

## Session instruction entries: `GET/PUT/DELETE /api/experimental/session/:sessionID/instructions/entries[/:key]`

```sh
bun rust/check-standalone.ts --session-instructions | diff -u rust/session-instructions-reference.jsonl -
bun rust/check-standalone.ts --session-instructions "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/session-instructions-reference.jsonl -
```

Entries list key-ordered (non-removed only), put upserts with tombstone revival (identical live values are a no-op write), remove tombstones, keys validate `^[a-z0-9][a-z0-9._-]*$`, values over 256KiB are `InstructionEntryValueTooLargeError` (413), unknown sessions are `SessionNotFoundError` — byte-identical recorded rows. Announcing changes to the model at step boundaries is a later slice.

## Generate text: `POST /api/experimental/generate/text` (+ legacy `/api/experimental/generate`)

```sh
bun rust/check-standalone.ts --generate-text | diff -u rust/generate-text-reference.jsonl -
bun rust/check-standalone.ts --generate-text "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/generate-text-reference.jsonl -
```

One stateless call with an explicit model or the base config `model`, no tools and no persistence; unknown models are `ModelNotFoundError` (404) on both servers — byte-identical for that case. **Now diff-clean**: TS provides stateless `generate.*` from the global-config location (`locations.get(global.config)`), so the preview resolves text (`stateless_resolve_for`: explicit must exist as enabled chat there, else 404; no model requires a default there, else 503 `No model specified and no supported model is available`) and media (`missing_reply` against that location) the same way, while `session.generate` keeps resolving against the session location and still executes — `--generate-text`, `--generate-execute`, `--generate-media`, and `--session-generate` are all diff-clean in the same binary.

## Config update: `PATCH /api/experimental/config`

```sh
bun rust/check-standalone.ts --config-update | diff -u rust/config-update-reference.jsonl -
bun rust/check-standalone.ts --config-update "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/config-update-reference.jsonl -
```

Patches `shell`, per-agent `model` (null clears) and `experimental.mcp_apps`/`env_secrets` in the highest-precedence global document (`opencode.jsonc` last-existing wins, else created), creating parent dirs and answering 204 — byte-identical on-disk results. JSONC comments/trailing commas in the existing file are not preserved by the preview's plain-JSON edit (TS uses jsonc-parser modify); legacy `agent`/`mode` roots and `small_model` title handling are later slices.

## Job group: `GET /api/experimental/job`, `POST /api/experimental/job/:id/cancel`

```sh
bun rust/check-standalone.ts --job-group | diff -u rust/job-group-reference.jsonl -
bun rust/check-standalone.ts --job-group "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/job-group-reference.jsonl -
```

The preview runs no background jobs, so filtered lists (session/kind/status/descendants) are empty and cancel is a 204 no-op; an unknown `sessionID` filter is `SessionNotFoundError` — byte-identical recorded rows. Real background shell/subagent/image/video/codemode jobs are later slices.

## Migration status + env secrets: `GET /api/experimental/migration/v1`, `GET/PUT/DELETE /api/experimental/secret`

```sh
bun rust/check-standalone.ts --secret-migration | diff -u rust/secret-migration-reference.jsonl -
bun rust/check-standalone.ts --secret-migration "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/secret-migration-reference.jsonl -
```

Migration is `completed` (the preview never migrates a V1 database, like the noop build). Secrets are write-only metadata summaries behind the `env_secrets` flag (403 `ForbiddenError` when disabled), with POSIX name validation, scope/project rules, the 256-value bounds and scope-filtered listing — byte-identical recorded rows with `OPENCODE_FLAGS=env_secrets`. Output redaction of secret values in shell captures is a later slice.

## Skill file + fs watch: `GET /api/experimental/skill/:skillID/file/*`, `POST/DELETE /api/experimental/fs/watch`

```sh
bun rust/check-standalone.ts --skill-file-watch | diff -u rust/skill-file-watch-reference.jsonl -
bun rust/check-standalone.ts --skill-file-watch "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/skill-file-watch-reference.jsonl -
```

`skill.file` returns `SKILL.md` without frontmatter for builtins and confined on-disk files for disk skills (`SkillNotFoundError`/`FileNotFoundError` 404s); `fs.watch`/`fs.unwatch` register/remove a 200ms-polling watcher publishing `filesystem.changed` (add/change/unlink) on the location. `fs.watch` now honors the TS env gate exactly (`OPENCODE_FILEWATCHER_DISABLE` ?? `OPENCODE_DISABLE_FILEWATCHER`, truthy = `1`/`true`): existence/confinement is validated first (404), then the disabled service answers 503 `File watching is disabled` (`service: "filewatcher"`) — the three watch rows now match byte-for-byte with the harness flag set. The whole probe is now diff-clean: verified directly against TS, local skills resolve only after the location boots (`GET /api/location` read) — cold reads answer 404 `SkillNotFoundError` even for builtins, booteada reads serve `SKILL.md` without frontmatter. The preview gates its local registry on the same booted set (MCP skills unaffected).

## VCS init: `POST /api/vcs/init`

```sh
bun rust/check-standalone.ts --vcs-init | diff -u rust/vcs-init-reference.jsonl -
bun rust/check-standalone.ts --vcs-init "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/vcs-init-reference.jsonl -
```

Initializes `git` (default) or `hg` in a markerless project's directory and refreshes its persisted project; unknown providers are `InvalidRequestError` (`field: "provider"`, 400), an already-versioned project is `ConflictError` (409, resource = project dir), a missing project dir is 400 (`field: "location"`) and init failures are 503 — byte-identical recorded rows.

## Location reload: `POST /api/location/reload`

```sh
bun rust/check-standalone.ts --location-reload | diff -u rust/location-reload-reference.jsonl -
bun rust/check-standalone.ts --location-reload "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/location-reload-reference.jsonl -
```

Always 204 (scoped or not, repeated); the preview resolves locations per request without cached services to rebuild, so the observable refresh is re-resolving/persisting the requested project. Failures surface through the shared location lookup errors — byte-identical recorded rows.

## Websearch: `GET /api/websearch/provider`, `POST /api/websearch`

```sh
bun rust/check-standalone.ts --websearch | diff -u rust/websearch-reference.jsonl -
bun rust/check-standalone.ts --websearch "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/websearch-reference.jsonl -
```

No search providers are registered in the preview (they are plugin-provided: exa/tavily/firecrawl/parallel/tinyfish via integrations), so the provider list is empty and queries fail with the exact TS selection errors (`websearch_provider_required` / `websearch_provider_not_found`, `field: "providerID"`) — byte-identical recorded rows.

## Blob group: `GET/POST /api/experimental/blob`, `GET/PATCH/DELETE /api/experimental/blob/:blobID[/content]`

```sh
bun rust/check-standalone.ts --blob-group | diff -u rust/blob-group-reference.jsonl -
bun rust/check-standalone.ts --blob-group "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/blob-group-reference.jsonl -
```

Raw uploads are stored by SHA-256 under the server temp dir with magic-byte mime detection (content-type fallback), newest-first cursor listing (base64url anchors carrying filters), immutable content with quoted etag/range/304, name/metadata updates (100KiB limit) and hash-shared removal — byte-identical recorded rows (blob ids normalized). Image/video dimension+duration extraction from headers is a later slice; in-use-by-session conflict needs session blob refs (later).

## Credential group: `GET/POST /api/credential`, `PATCH /api/credential/:credentialID`, `POST .../activate`, `DELETE .../:credentialID`

```sh
bun rust/check-standalone.ts --credential-group | diff -u rust/credential-group-reference.jsonl -
bun rust/check-standalone.ts --credential-group "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/credential-group-reference.jsonl -
```

Create stores a credential (409 on duplicate id) activating it unless `activate: false` with an existing active; list marks exactly one active per integration; activate switches, update relabels (204), and remove falls back to the newest remaining credential — with `credential.updated`/`credential.switched` events — byte-identical recorded rows. Managed `integration.connect` policy denial and remote revocation on remove are later slices.

## Debug group: `POST /api/debug/heap-dump`, `GET/DELETE /api/debug/location`

```sh
bun rust/check-standalone.ts --debug-group | diff -u rust/debug-group-reference.jsonl -
bun rust/check-standalone.ts --debug-group "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/debug-group-reference.jsonl -
```

Heap dump validates an absolute `directory` (400 `field: "directory"` otherwise), writes an owner-only snapshot file there (or the log dir) and reports pid + process memory. `debug.location` now lists only booted locations (the preview's boot registry, marked on `GET /api/location` reads and dropped on evict), matching TS `LocationServiceMap.keys` observable behavior — verified against TS directly: `[]` initially and after session creation, `[root]` after a location read. The whole `--debug-group` probe is diff-clean.

## Worktree list: `GET /api/worktree?projectID=...`

```sh
bun rust/check-standalone.ts --worktree-list | diff -u rust/worktree-list-reference.jsonl -
bun rust/check-standalone.ts --worktree-list "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/worktree-list-reference.jsonl -
```

Returns the saved inventory for a known project (newest first, strategy echoed), empty when none were created; unknown projects are `ProjectNotFoundError` (404) — byte-identical recorded rows. Create/remove/refresh (strategy discovery + git worktree operations + setup scripts) are later slices.

## Media get: `GET /api/experimental/media/:hash`

```sh
bun rust/check-standalone.ts --media-get | diff -u rust/media-get-reference.jsonl -
bun rust/check-standalone.ts --media-get "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/media-get-reference.jsonl -
```

Serves a content-addressed blob only when a stored message/inbox item still references it (prompt attachments are externalized to hash-addressed blobs on admission), with immutable Cache-Control, quoted SHA-256 ETag, 304 revalidation and inline content-type only for png/jpeg/gif/webp; unreferenced hashes are `FileNotFoundError` (`Media blob not found: …`), malformed hashes are the shared RegExp query error — byte-identical recorded rows.

## Voice models: `GET /api/experimental/voice/models`

```sh
bun rust/check-standalone.ts --voice-models | diff -u rust/voice-models-reference.jsonl -
bun rust/check-standalone.ts --voice-models "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/voice-models-reference.jsonl -
```

Realtime engines (openai-live, openai-realtime, xai-realtime, gemini-live) offer their catalog voices — snapshot `voices` derived during normalization exactly like TS (realtime type, first catalog API, audio output, tool support, non-deprecated), release-date descending — marked available only with an env/config connection for the provider (openai-live also via the hosted opencode connection); the default is the first available model. Byte-identical recorded rows (9 models, none available, no default in the probe). `voice.session` (brokered WebRTC/WebSocket sessions) is a later slice.

## Worktree group: `POST/DELETE /api/worktree`, `POST /api/worktree/refresh`

```sh
bun rust/check-standalone.ts --worktree-group | diff -u rust/worktree-group-reference.jsonl -
bun rust/check-standalone.ts --worktree-group "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/worktree-group-reference.jsonl -
```

Git strategy: create (`git worktree add --detach`, suffixing on collision, source claimed as unowned root, setup `commands.start` with `OPENCODE_WORKTREE_BASE/PATH` and rollback on failure), remove (`git worktree remove [--force]`, dirty → `forceRequired`, missing repo → discard only with force), and refresh (porcelain discovery reconciled into the inventory, stale rows pruned) — byte-identical recorded rows including list order (newest first). Non-git strategies and managed sandbox backends are later slices.

## Voice session: `POST /api/experimental/voice/session`

```sh
bun rust/check-standalone.ts --voice-session | diff -u rust/voice-session-reference.jsonl -
bun rust/check-standalone.ts --voice-session "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/voice-session-reference.jsonl -
```

Without provider credentials, unknown models fail with the exact TS `Unsupported voice model: … This server lists …` 400 and known models with the per-provider missing-key 503 (`service` = provider) — byte-identical recorded rows. The brokered WebRTC/WebSocket connect with a real credential is a later slice.

## Session revert: `POST /api/session/:sessionID/revert/stage`, `DELETE .../revert`, `POST .../revert/commit`

```sh
bun rust/check-standalone.ts --session-revert | diff -u rust/session-revert-reference.jsonl -
bun rust/check-standalone.ts --session-revert "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/session-revert-reference.jsonl -
```

Stage validates the boundary message in this session and stores `revert` (empty file list — the runner captures no snapshots yet, so restore/diff are no-ops here), clear drops it and wakes, commit deletes messages and inbox items from the boundary seq onward and clears the stage; busy sessions are `SessionBusyError` (409), unknown message/session are 404 — byte-identical recorded rows. Snapshot capture/restore and file diffs are the remaining slice (shared with `session.diff`).

## Session forms: `GET/POST /api/session/:sessionID/form`, `GET .../:formID`, `POST .../:formID/reply`, `DELETE .../:formID`

```sh
bun rust/check-standalone.ts --session-form | diff -u rust/session-form-reference.jsonl -
bun rust/check-standalone.ts --session-form "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/session-form-reference.jsonl -
```

Process-local form registry with TS validation (unique keys, earlier-field `when` conditions; required/active/type/option answer checks), pending-only listing, ownership by session (404 `FormNotFoundError`), settled replies/cancels as 409 `FormAlreadySettledError`, and `form.created/replied/cancelled` events — byte-identical recorded rows. Session-deletion settlement and the interactive ask flow are later slices.

## Session context usage/raw: `GET /api/experimental/session/:sessionID/context/usage`, `.../context/raw`

```sh
bun rust/check-standalone.ts --context-usage | diff -u rust/context-usage-reference.jsonl -
bun rust/check-standalone.ts --context-usage "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/context-usage-reference.jsonl -
```

Both routes now attribute the active epoch like TS (wire items classified per message kind, delta-calibrated against per-step prompt tokens, buckets/steps/cache/media, raw parts with offsets): empty sessions match exactly (single baseline bucket), and after a turn the totals/measured match. The runner builds a real system selection per step and sends it (`select_system` in `SessionContext.select` order: base/agent prompt; identity; MCP guidance from connected servers' real `instructions` when a tool is reachable; references with descriptions; skills available under policy; env secrets only with the opt-in flag; discovery files global-then-project with `AGENTS.md` before `CLAUDE.md` at ≤512KiB; builtins `core/date` + `core/environment`; session instruction entries; selected agent instructions) captured per session (`record_live_system`/`record_live_tools`), and both routes report `source: "live"` with exactly what was sent once a measured step exists (empty sessions stay `estimated`). Raw parts now match TS at 11 in this fixture (verified `--context-usage` diff-clean): the runner registers a real `execute` tool (TS `CodeModeTool` subset) only with `full_codemode` on and `execute` not denied, over the tools this drain actually registers (placed builtins `read`/`shell`/`write`/`edit`/`patch`/`skill` plus connected MCP namespaces), with `core/codemode` catalog and `core/codemode-agents` guide slices rebuilt cold per step in `SessionContext.select` order. Scripts run fresh per call in psychoscript with `tools`/`search` hosts and a minimal real `Bun.Glob` (constructible, scan/scanSync/match confined to the session root); results settle as TS `{output, toolCalls, files}` with `resultValue` projection, recorder rows, forwarded progress, files from tool file parts, and a cold `Bun` surface limited to `Glob` (no invented `file`/`write`).

## Permission / flag / usage: `GET /api/permission/request`, `GET/PATCH/DELETE /api/permission/saved`, `POST/GET /api/session/:sessionID/permission[/:requestID]`, `POST .../reply`, `GET /api/experimental/flag`, `GET /api/experimental/usage/limits`

```sh
bun rust/check-standalone.ts --permission-flag-usage | diff -u rust/permission-flag-usage-reference.jsonl -
bun rust/check-standalone.ts --permission-flag-usage "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/permission-flag-usage-reference.jsonl -
```

Saved approvals persist in `permission_saved` (unique per project/action/resource, update conflicts on clash, `PermissionSavedNotFoundError` 404); standalone asks evaluate configured rules (builtin allow-all base, last-match-wins, `*.env` asks) with saved approvals as ask-only fallback, register pending requests (`permission.asked`/`permission.replied`), settle siblings on same-message reject and newly-allowed ones on `always`, and settle on session deletion. `flag.get` resolves the UI flags for the location (local channel defaults on, `OPENCODE_FLAGS`/config override, `env_secrets` opt-in only); `usage.limits` is `null` data without a Console connection (503 `ServiceUnavailableError` on read failure is a later slice, as are Console budget/Go fetches) — byte-identical recorded rows.

## Session stats: `GET /api/experimental/session/stats`

```sh
bun rust/check-standalone.ts --session-stats | diff -u rust/session-stats-reference.jsonl -
bun rust/check-standalone.ts --session-stats "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/session-stats-reference.jsonl -
```

Aggregates user/assistant messages in `[from, to)` (fork-clamped like TS, optional project filter): sessions/subagents split by `parentID`, top-level prompts, steps, summed tokens/cost, per-model steps/tokens/cost sorted by total tokens, daily activity in the requested zone (UTC/fixed offsets; full IANA/DST is a later slice), longest streak, and tool totals/detail (calls, succeeded/failed/unfinished, duration p50) from assistant `content` tool items. Invalid ranges and zones are `InvalidRequestError` 400 without `kind` — byte-identical recorded rows. Compaction-event usage additions are not yet folded in.

## Generate media: `POST /api/experimental/generate/image|transcription|decisions|video`, `GET .../video/:id`

```sh
bun rust/check-standalone.ts --generate-media | diff -u rust/generate-media-reference.jsonl -
bun rust/check-standalone.ts --generate-media "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/generate-media-reference.jsonl -
```

Unknown models are `ModelNotFoundError` (404), duplicate decision names are `InvalidRequestError` (`field: "questions"`, 400), and unknown video jobs are `VideoNotFoundError` (404, malformed ids the shared RegExp params error) — byte-identical shared rows. Recorded divergence (same as `generate.text`): TS resolves the inline fixture provider against its full catalog, so a chat fixture model is 404 there while the preview resolves it from effective config and answers 422 `UnsupportedModelError` with TS's exact message. Resolved media execution (provider calls, video jobs/blobs) is a later slice.

## Integration group: `GET /api/integration[/:integrationID]`, `POST .../connect/{key,external,oauth,command}`, `GET/POST/DELETE .../connect/{oauth,command}/:attemptID`, `POST /api/experimental/integration/wellknown`

```sh
bun rust/check-standalone.ts --integration-group | diff -u rust/integration-group-reference.jsonl -
bun rust/check-standalone.ts --integration-group "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/integration-group-reference.jsonl -
```

No provider plugins are registered in the preview, so the catalog is empty exactly like the TS probe location: unknown integrations are `IntegrationNotFoundError` (404) on get/key/command/oauth-status routes, oauth connect dies with TS's opaque 500 (random `ref`, same shape), cancels are 204 no-ops, and wellknown discovery fails as `InvalidRequestError` (`kind: "well_known_discovery"`, `Failed to load wellknown manifest from <url>/.well-known/opencode`) — byte-identical recorded rows except the random error ref. Plugin registration, real OAuth/command attempts, credential connections and managed-policy filtering are later slices.

## MCP group: `GET /api/mcp`, `GET /api/mcp/resource`, `PUT/DELETE /api/experimental/mcp/:server`, `POST .../connect|disconnect|app/resource|app/call`, `POST /api/experimental/client-mcp/token`

```sh
bun rust/check-standalone.ts --mcp-group | diff -u rust/mcp-group-reference.jsonl -
bun rust/check-standalone.ts --mcp-group "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/mcp-group-reference.jsonl -
```

No MCP servers are configured or connected in the preview: list and resource catalog are empty, remove/connect/disconnect/app-resource are `McpServerNotFoundError` (404, after the session check for app-resource), app-call is app-refused `ForbiddenError` before any session check, and the client-token route without the ticket header is the bare 404 the TS probe records — byte-identical recorded rows. Runtime stdio servers now spawn and connect (see MCP runtime slice); tool execution inside sessions, remote servers and resources remain later slices.

## Automation group: `POST/GET /api/experimental/automation`, `GET/PATCH/DELETE .../:automationID`, `POST .../pause|resume|run`

```sh
bun rust/check-standalone.ts --automation-group | diff -u rust/automation-group-reference.jsonl -
bun rust/check-standalone.ts --automation-group "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/automation-group-reference.jsonl -
```

Durable CRUD in the preview store (`automation` table): create validates name/trigger durations and session existence (`SessionNotFoundError` 404, `InvalidRequestError kind: "automation"` 400), derives directory/project from the creating session, computes `nextDueAt` for `every`/`at` triggers, and defaults prompt targets to the creating session; list filters by session/directory oldest-first, get/pause/resume/run/delete use `AutomationNotFoundError` (404), pause→`paused`, resume→`active`, run records a run (scheduler execution is a later slice) — byte-identical recorded rows (random `aut_` ids normalized to form).

## PTY group: `GET/POST /api/pty`, `GET/PUT/DELETE /api/pty/:ptyID`, `POST .../connect-token`, persistent-pty get/shutdown/handoff

```sh
bun rust/check-standalone.ts --pty-group | diff -u rust/pty-group-reference.jsonl -
bun rust/check-standalone.ts --pty-group "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/pty-group-reference.jsonl -
```

Process-local PTY registry spawning real child processes (shell by default, captured output under the server temp dir): create/get/list/update/remove and exit tracking follow TS shapes with `pty.created/updated/deleted` events; connect-token refuses without the `x-opencode-ticket: 1` header (`ForbiddenError`) and unknown ids are `PtyNotFoundError` (404). Persistent-pty get is 404 until terminals exist, shutdown is a 204 no-op and handoff answers `{ handoff: null }` — byte-identical recorded rows. WebSocket connect streaming is a later slice.

## Plugin group + global forms: `GET /api/plugin`, `GET /api/plugin/gui?id=`, `POST /api/plugin/check|update`, `GET /api/form`

```sh
bun rust/check-standalone.ts --plugin-group | diff -u rust/plugin-group-reference.jsonl -
bun rust/check-standalone.ts --plugin-group "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/plugin-group-reference.jsonl -
```

The preview now reports the real inventory (`--plugin-inventory`, byte-identical; `--plugin-group` waits for activation like the real client): the 111 built-in plugins in TS activation order (all `source:"builtin"`, `features:{server:true}`, `state:active`) followed by local plugins discovered under `.opencode/plugin|plugins` (directories and `.ts`/`.js` files, symlinks followed, sorted by path). Third-party JS is never executed by the preview: a local entry without a syntactic default export is `failed` with TS's load-validation message and an `err_` ref (verified against TS), and `gui` serves a local package's `./gui-experimental` bundle text only for *active* plugins (404 `PluginNotFoundError` otherwise). Unknown check/update targets are `InvalidRequestError` with `field: "target"`/`"targets"` (400), empty update is 204, and the location-wide `form.list` returns every pending form across sessions. The `plugin.updated` event publishes once on first location boot (TS `State.changes` over `[inventory, gui revisions]`; `--plugin-updated`, byte-identical — later reads never re-fire it while the inventory is unchanged). Config-declared plugins resolve the same way (`--plugin-package`, byte-identical): `-target` entries remove by id/path/selector, relative/`file://` targets resolve against their document (missing locals list as `failed`/`Plugin failed to load`), and bare package specs stay pending — never inventoried, and `check`/`update` reject them as not in inventory — matching TS offline (npm installs are not performed by the preview). Executing plugin code (installed packages, hooks/tools registration, hot reload) is a later slice.

## Machine + push groups: `GET/POST/DELETE /api/experimental/machine[/:name/update]`, `.../machine/file/{ticket,list}`, `GET/PUT/PATCH/DELETE /api/experimental/push[...]`

```sh
bun rust/check-standalone.ts --machine-push | diff -u rust/machine-push-reference.jsonl -
bun rust/check-standalone.ts --machine-push "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/machine-push-reference.jsonl -
```

No machines are paired: list is empty, remove/file-list are `MachineNotFoundError` (`No machine named "…".`, 404), file ticket is the bare 404 the TS probe records, and add/update fail unavailable until pairing exists. Push is fully in-memory with TS validation (https callback without credentials, future `expiresAt`, base64 uncompressed P-256 phone key via ECDH+HKDF agreement, future bell `until`), device register/update, per-device and shared session bells (subagent bells rejected), server settings, and `PushDeviceNotFoundError` (`No phone registered with ID ….`) — byte-identical recorded rows. Machine linking/file streaming and push delivery are later slices.

The shared session bells (`PUT/DELETE /api/experimental/push/session/:sessionID`) now have their own probe (`--push-session`, 12 rows, byte-identical): set with a future `until`, past-`until` core rejection, invalid level as the TS payload-decoding shape (`Expected Push.Level` at `["level"]`, `kind:"Payload"` — fixed in the preview after a direct TS-vs-Rust probe showed `Invalid level: …` without kind), subagent rejection, unknown-session acceptance, remove (204, idempotent, also for subagents), and the `sessions` map in `push.get`. Device-level bells share the same `check_bell` path and got the same decoding shape.

## Misc groups: artifacts, space, rpc, server pair

```sh
bun rust/check-standalone.ts --misc-groups | diff -u rust/misc-groups-reference.jsonl -
bun rust/check-standalone.ts --misc-groups "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/misc-groups-reference.jsonl -
```

Artifacts (`--artifacts`, 15 rows, byte-identical): the local provider (`static` capability, `local` audience, default) now really publishes — create/list/get/update/remove/view with TS validation (trimmed non-empty title, relative-path normalization, entry resolution, `artifact.json` manifest split with overlap checks, support gate) and `artifact_invalid` error shapes, snapshot files under `<data>/artifacts/<id>`, inline `Content` (64 KiB/file, 256 KiB total, UTF-8 only, rest `omitted`) with `source:"snapshot"`, and view serving (`308` root redirect, MIME by extension/sniff, sandbox/CSP/no-cache headers, `FileNotFoundError` for missing files). Two shape fixes came from the direct TS-vs-Rust probe: `.js` serves as `text/javascript; charset=utf-8` and the provider error reads `Artifact provider not found: …`. Records live in the preview store (`artifact_v2`, project-scoped like TS). The `artifact.updated` event publishes once when a location boots (TS `State.changes` first notification over provider snapshots; `--artifact-updated`, 5 rows, byte-identical — create/update/remove never re-fire it while the provider set is unchanged); non-local and plugin providers are later slices. Space: durable namespaces in the preview store (meta epoch row, per-space revisions, TS `epoch.revision[.head]` cursors) — write assigns revisions in first-appearance order, sync returns snapshot/delta pages under the 500-row budget, subscribe catch-up replays from cursor (or `resync`), reset rotates the epoch (204), and unknown streams are `InvalidRequestError` (`kind: "stream_not_found"`, `field: "stream"`, 400). Live delivery is now subscription-gated like TS `SpaceStore`/`EventFeed` (`--space-subscribe`, 10 rows, byte-identical): writes before subscribing never reach the stream, other spaces never leak in, unsubscribe stops delivery, and catch-up/resync go directed to the subscribing stream whatever its `types` filter (the preview previously broadcast every write to all streams, verified by a direct TS-vs-Rust SSE probe). RPC: no plugin RPCs are registered, so calls are `RpcError` (`type: "rpc.unavailable"`, 400). Pairing (`--pairing`, 8 rows, byte-identical): `POST /api/pair` mints a single-use code (`randomBytes(16)` base64url, 300s) redeemable at `/auth/connect/:code`, which skips credential checks like TS. API clients get a signed session token (`<expiry>.<mac>`, accepted as the password afterwards); browsers get a 302 to `/` with the `opencode_session[_<port>]` cookie (`Max-Age=34560000; Path=/; HttpOnly; SameSite=Lax`) or a plain-text 401, and the general auth gate also accepts that cookie (same-origin `Origin` guard). The preview derives the HMAC key from its stored password digest instead of the plaintext, so MAC values differ while the wire shape and verification match (verified by direct TS-vs-Rust probe). Plugin RPC dispatch is a later slice.

## Snapshots: per-step capture, `session.diff`, `session.revert` file restore

```sh
bun rust/check-standalone.ts --session-snapshot | diff -u rust/session-snapshot-reference.jsonl -
bun rust/check-standalone.ts --session-snapshot "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/session-snapshot-reference.jsonl -
```

Each assistant step captures a shadow-git tree before and after execution (source index seeded, in-scope `add -A`, >2 MiB untracked pruned, `write-tree`) and persists `snapshot.start/end/files`; `snapshots: false` disables capture like TS. `GET /api/session/:id/diff` diffs the first start to the last end in the turn window with full patches (default context = full file), and revert stage captures the pre-revert tree, restores planned files from their start trees, records the diff file list, and clear restores them back — byte-identical recorded rows on a git workspace (and unchanged empty shapes on non-git tmp dirs). Temp-index racing, split-index handling, pack maintenance and ignored-path nuance beyond `check-ignore` are later slices.

## Generate execution: `POST /api/experimental/generate/image|transcription` (real provider calls)

```sh
bun rust/check-standalone.ts --generate-execute | diff -u rust/generate-execute-reference.jsonl -
bun rust/check-standalone.ts --generate-execute "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/generate-execute-reference.jsonl -
```

Resolved image/transcription models now execute through `opencode-ai`'s OpenAI-compatible media clients (image generations with base64 materialization and usage, multipart transcription with text/language/duration), with provider failures as `ProviderRequestError` (502). Recorded divergence (same catalog rule as `generate.text`): TS 404s the inline fixture provider for media while Rust resolves it from effective config and completes the call — the executed rows above are the Rust-only evidence against the fixture wire. Decisions execute (System One wire); video jobs poll to completion with blobs (OpenRouter wire registered on the OpenAI-compatible provider).

## Generate decisions execution: `POST /api/experimental/generate/decisions`

```sh
bun rust/check-standalone.ts --generate-execute | diff -u rust/generate-execute-reference.jsonl -
```

Predicate/choice/score questions map to `opencode-ai` decisions (System One wire for the OpenAI-compatible provider: `{state, questions}` in, per-name `{type:"noul"|"choice"|"score"|"refusal"}` answers back, reordered to question order), text/json/file parts map to decision parts, and answers serialize in TS shape (predicate probability, choice value+probabilities+confidence, score, error reason/message) with tokens when reported — executed against the fixture in the `--generate-execute` rows above.

## Generate video jobs: `POST /api/experimental/generate/video`, `GET .../video/:id`

```sh
bun rust/check-standalone.ts --generate-execute | diff -u rust/generate-execute-reference.jsonl -
```

Video submissions resolve like the other media models, register a local job (`video_…` id, `running`), and poll the provider in the background (status → result → hash-addressed blobs, failures → `error` with `failed`/`cancelled`/`expired`/`unknown` reasons, 2h deadline). The OpenAI-compatible provider registers no video API in TS or Rust today, so a resolved video model fails at submission with `ProviderRequestError` (`does not serve any Video API`, 502) instead of creating a job — recorded in the `--generate-execute` rows. Registering a video protocol (OpenRouter/xAI wire) is the remaining slice.

## PTY WebSocket: `GET /api/pty/:ptyID/connect`

```sh
bun rust/check-standalone.ts --pty-ws | diff -u rust/pty-ws-reference.jsonl -
bun rust/check-standalone.ts --pty-ws "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/pty-ws-reference.jsonl -
```

The preview peeks the upgrade request on the raw socket, completes the RFC6455 handshake, replays captured output in 64 KiB text frames followed by the binary cursor meta frame (`0x00` + `{"cursor":N}`), tails new output while forwarding client frames to the process stdin (ping→pong, close→end), and 404s unknown PTYs before upgrading. Spawn now execs `command`+`args` directly like TS (no `sh -c` wrapping) with piped stdin and `TERM` set — byte-identical recorded rows.

## Persistent PTY: session terminals + `/api/experimental/persistent-pty/*`

```sh
bun rust/check-standalone.ts --persistent-pty | diff -u rust/persistent-pty-reference.jsonl -
bun rust/check-standalone.ts --persistent-pty "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/persistent-pty-reference.jsonl -
```

Session-owned terminals reuse the PTY registry with `sessionID`, `userTitle`, default 80x24 size and capture-derived output extents: list by session (empty for unknown sessions — TS does not 404 there), read answers only from the session's *current* terminal (marked by a resize/update or controller attach; null until then, full-height screen text with trailing blank rows kept otherwise), create defaults cwd to `/` like TS (`invalid_cwd` otherwise) and validates titles, `foregroundProcess` walks `/proc` descendants to the shell's current job, and `output` reports `head:0` with `tail` in PTY bytes (`\n` counts as `\r\n`), get/update (size/title)/remove mirror TS shapes, connect-token follows the ticket-header rule, and the WS connect shares the PTY upgrade path — byte-identical recorded rows (random ids normalized). Snapshots now render the screen (`--pty-snapshot`, byte-identical): a minimal VT renderer over the captured output (grid `cols`×`rows`, wrapping/scroll, CR/LF/BS/TAB, CSI cursor/erase) produces `text` without a trailing newline, the true cursor, and a base64 `checkpoint` (PTY raw stream plus the daemon's reset/tab-stop/cursor epilogue) matching TS byte-for-byte on the fixture. VT depth covers alternate screen and scrollback (`--pty-vt`, byte-identical): `ESC[?1049h/l` (and `?47`) swap buffers saving/restoring grid+scrollback+cursor without homing, `snapshot.text` includes the full scrollback while `terminal/read` answers only the visible window. Attach roles are implemented (`--pty-attach`, byte-identical): the persistent WS connect is ticket-gated, validates `cursor` (400 when negative/non-integer), sends `attached` (role, per-PTY generation incrementing per attach, `inputProtocol`, replay offsets in PTY bytes with retained head 0) + binary replay + `replay_complete`, marks the session's current terminal when the role is controller, and drops input from observers. Colors/attributes are tracked per cell (SGR reset/bold/dim/italic/underline/blink/reverse/strike, fg/bg palette-256 and RGB) and the checkpoint re-serializes styled runs in the daemon's normalized form (`ESC[0m` + separate codes, `31`→`38;5;1`, reset at styled line ends; `--pty-color`, byte-identical, plain-text fixture unchanged).

## WS links: `GET /api/experimental/machine/link`, `GET /api/experimental/client-mcp`

```sh
bun rust/check-standalone.ts --ws-links | diff -u rust/ws-links-reference.jsonl -
bun rust/check-standalone.ts --ws-links "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/ws-links-reference.jsonl -
```

Without an upgrade both paths refuse like TS (machine link 404; client MCP 400). With the `machines` flag on (default in dev builds), a WebSocket attempt to the machine link now completes the upgrade and holds open silently awaiting the handshake (`--machine-link`, byte-identical): any first message ends it with a bare 1008 PolicyViolation close and no reason — the shape TS uses for every refused handshake — because the preview has no paired machines or join strings to admit (the Noise_XX handshake itself, pairing and Iroh relays are later slices). Client-MCP attach completes the upgrade only with a ticket-shaped `?ticket=` and then drains JSON-RPC frames until close (tool registration is a later slice) — byte-identical recorded rows.

## MCP runtime (stdio): `PUT/DELETE /api/experimental/mcp/:server`, `POST .../connect|disconnect`, `GET /api/mcp`

```sh
bun rust/check-standalone.ts --mcp-runtime | diff -u rust/mcp-runtime-reference.jsonl -
bun rust/check-standalone.ts --mcp-runtime "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/mcp-runtime-reference.jsonl -
```

Local servers spawn over stdio with the legacy handshake (`initialize` → `notifications/initialized` → `tools/list`), report `connected`/`failed`/`disabled` in `mcp.list` with the server title, and remove/disconnect kill the child; unknown servers keep `McpServerNotFoundError` (404) — byte-identical recorded rows against the fixture server. Remote servers and resources/prompts catalogs landed in the next slice; 2026-07-28 negotiation remains.

## MCP remote + catalogs: Streamable HTTP servers, `GET /api/mcp/resource`, `app/resource` reads

```sh
bun rust/check-standalone.ts --mcp-remote | diff -u rust/mcp-remote-reference.jsonl -
bun rust/check-standalone.ts --mcp-remote "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/mcp-remote-reference.jsonl -
```

Remote (`type: "remote"`) servers connect over Streamable HTTP natively (no TS SDK): `initialize` (legacy `2025-06-18`, `roots` capability) capturing `Mcp-Session-Id` + negotiated `MCP-Protocol-Version`, `notifications/initialized`, then paginated `tools/list`, `resources/list`, `resources/templates/list`, `prompts/list` (all three also on stdio now); configured `headers` are sent, disabled servers report `disabled` without dialing, a 401/403 at initialize reports `needs_auth`, other failures `failed` with the error text. `GET /api/mcp/resource` merges `{resources, templates}` across connected servers (server-sorted, TS field filtering), `app/resource` reads via `resources/read` returning TS-shaped `{server, uri, contents[]}` (text/blob parts), `tools/call` works over HTTP for session tools, and remove/disconnect terminate the HTTP session (`DELETE` with session id). Recorded wire evidence: the fixture saw `initialize`, `notifications/initialized`, `tools/list`, `resources/list`, `resources/templates/list`, `prompts/list`, `resources/read` — byte-identical recorded rows (wire method set normalized) against the TS reference fixture. OAuth browser flow, events/skills/apps extensions and `prompts/get` surfacing remain later slices.

## MCP era negotiation: `server/discover` probe (`auto` default, `legacy`, pinned `2026-07-28`)

```sh
bun rust/check-standalone.ts --mcp-modern | diff -u rust/mcp-modern-reference.jsonl -
bun rust/check-standalone.ts --mcp-modern "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/mcp-modern-reference.jsonl -
```

Both transports negotiate the era like the TS SDK classifier: `auto` (default) first probes `server/discover` with the modern envelope (`_meta.protocolVersion/clientInfo/clientCapabilities`) under a 5s budget (capped by the startup timeout); a result whose `supportedVersions` overlaps `2026-07-28` connects modern **without** `initialize` (lists run directly, `MCP-Protocol-Version: 2026-07-28` onward, server title from the discover result); unusable replies, RPC errors, timeouts and closed stdio children fall back to legacy (`2025-06-18` initialize), with a stdio respawn when the child dies on the unknown probe (TS probes on a disposable sibling; one in-place respawn keeps the same outcome). `legacy` skips the probe; pinned `2026-07-28` fails without overlap (no fallback). The `-32022` corrective path is also ported: an RPC error reply to the probe carrying `data.supported` overlapping `2026-07-28` re-probes **once** asking for that version (structured `RpcFailure` on both transports, checked after the first probe only); a non-overlapping modern list fails with TS's `…; the server supports …. Set "protocol" …` text. Recorded rows byte-identical: a dying-on-probe stdio server still connects (respawn), a modern HTTP fixture that first rejects the probe with `-32022` then answers the corrective re-probe connects modern with wire evidence `discovered=true, initialized=false` and its resource in the catalog. Pool sharing, events/skills/apps and header-mirroring (SEP-2243) remain later slices.

## MCP OAuth (remote): native browser login, persisted credential, bearer + refresh

Remote servers that answer 401/403 run the full login natively (`preview/mcp/oauth.rs`, mirroring `packages/core/src/mcp/oauth.ts`): harvest `resource_metadata`/`scope` from the `WWW-Authenticate` challenge, RFC 9728 protected-resource discovery, RFC 8414/OIDC authorization-server discovery (slash-only issuer mismatch forgiven), dynamic client registration (or CIMD when `none` auth + metadata document are advertised; a configured `client_id` wins), PKCE S256, a loopback callback on an ephemeral port (both `127.0.0.1` and `localhost` registered; state checked, bare visits get 400 without settling, repeats 409, the browser response is held until the exchange answers), code exchange at `token_endpoint`, and persistence as an `oauth` credential under TS's `mcp_<sha1(name\0url)[..16]>` integration id so the same row serves both implementations. Connections then ride `Authorization: Bearer …` with refresh-ahead inside 30s of expiry (a rejected ahead-of-expiry refresh keeps the current token; sign-out is a later slice), and a login done once reconnects from the stored credential without a browser on later starts. Verified end-to-end in isolated HOME/XDG against a fake AS+resource: 401 → discovery → DCR (`redirect_uris` loopback pair, `auth=none`) → authorize with PKCE challenge → 302 to loopback → token exchange (`grant=authorization_code`, verifier present) → `initialize`/`tools/list`/catalogs with `Bearer good-token` → `connected` with title, PUT 204, DELETE 204 with session termination. Identity (`identity:`) bearer sources remain a later slice.

## MCP connection pool: one shared modern connection per identical config

```sh
bun rust/check-standalone.ts --mcp-pool | diff -u rust/mcp-pool-reference.jsonl -
bun rust/check-standalone.ts --mcp-pool "$PWD/packages/packages/cli-rs/target/debug/opencode-native" | diff -u rust/mcp-pool-reference.jsonl -
```

Identical configs share one physical connection, mirroring TS `McpPool`: the key is canonical JSON over everything that could change behaviour (type, timeout triple, protocol defaulting to `auto`, plus remote url/codemode/oauth fingerprint + the selected credential id, or local command/resolved cwd/fingerprinted environment/host plane; the server name is left out). Only connections that negotiate `2026-07-28` are retained in a slot; each add joins the slot when one exists, retain increments holders, and remove/disconnect/replace release — the last holder stops the transport (stdio kill / HTTP session DELETE). A legacy negotiation marks the key unpoolable for the process life (later starts go straight private, as does `pool: false`, `disabled`, and any `identity:` remote). Local servers without a configured cwd never pool (TS keeps each directory's own). Recorded rows byte-identical: two names over one modern fixture config show `connects: 1` physical connection in both TS and Rust, both `connected`, and removing one holder leaves the survivor `connected`.

## MCP tool execution in sessions: namespaced direct tools + `tools/call`

```sh
bun rust/check-standalone.ts --mcp-tools | diff -u rust/mcp-tools-reference.jsonl -
bun rust/check-standalone.ts --mcp-tools "$PWD/packages/cli-rs/target/packages/cli-rs/target/debug/opencode-native" | diff -u rust/mcp-tools-reference.jsonl -
```

Connected stdio servers' tools register in the runner as direct namespaced tools (`<server>_<tool>` with the server's input schema; permission action = effective name, resource `*`), executing `tools/call` over the live stdio connection and returning text content (errors as tool failures) — the fixture echo completes with `echo:hello-mcp` in both servers. Recorded naming divergence (existing pattern): TS invokes via Code Mode `execute`, Rust invokes the direct tool; remote servers, resources/prompts catalogs and app-call execution remain later slices.

## Native `uninstall` + package `plugin` commands (no TS delegation)

```sh
# Isolated HOME/XDG fixture dir; --dry-run leaves the cache intact, --force removes it.
HOME=<tmp> XDG_CACHE_HOME=<tmp>/.cache XDG_STATE_HOME=<tmp>/.local/state XDG_CONFIG_HOME=<tmp>/.config \
  opencode-native uninstall --dry-run   # Installation method: unknown; Dry run - no changes made; exit 0
HOME=<tmp> XDG_CACHE_HOME=<tmp>/.cache XDG_STATE_HOME=<tmp>/.local/state XDG_CONFIG_HOME=<tmp>/.config \
  opencode-native uninstall --force     # Background services stopped; Removed Cache; cache dir gone; exit 0
HOME=<tmp> XDG_CONFIG_HOME=<tmp>/.config OPENCODE_CONFIG_DIR=<tmp>/.config/opencode \
  opencode-native plugin remove not-configured  # Plugin "not-configured" is not configured; exit 0
```

`uninstall.rs` is a native port of `handlers/uninstall.ts` + `updater.ts` method/removal
detection (curl/brew/winget/npm/pnpm/bun/yarn/vp): it stops registered `service*.json`
background services (persistent-PTY shutdown then `stop::stop`), removes the shared cache,
cleans `.opencode/bin` PATH lines from the curl shell configs, runs the package-manager
removal, and prints the curl manual-removal hint. `plugin.rs` package commands are native:
`list/check/update` via the generated client + npm cache resolution, `remove` via JSONC
edits to the global `opencode.json` and the TUI `cli.json`, `add` via `npm install` into the
shared cache keyed by the TS npm layout plus the entrypoint-based config target. No
`delegate::forward`/`delegate::spawn` remains in either file (verified by grep); the
obsolete delegation tests in `crates/cli/tests/delegate.rs` were updated to the native
behavior (7 passed). Gates: `cargo fmt --check` clean, `clippy -D warnings` exit 0,
`cargo test --bins` 153+10 passed, `check:drift` clean.

## Native `acp` + standalone fallback (self binary, no TS)

```sh
# Isolated HOME; OPENCODE_TS_BIN names a fake that records if run. ACP initialize answers
# from the native preview and the fake never runs (no marker file).
printf initialize-jsonrpc | opencode-native acp -> {"protocolVersion":1,...,"agentInfo":{"name":"OpenCode",...}}
```

`commands/acp.rs` no longer resolves `TsCommand::from_env().standalone()`: it re-invokes
`current_exe serve --stdio --port 0` (the native preview), so `OPENCODE_TS_BIN` is ignored
for the private ACP server. `connect::start_standalone` does the same for the
`--standalone`/`standalone_fallback` paths. Verified: `acp initialize` returns a full
result with a fake `OPENCODE_TS_BIN` present (fake never executed); `fmt` clean,
`clippy -D warnings` exit 0, bins 153+10, service `connect::` 12 passed. The remaining
`env.ts()` uses are service discovery/version preference (Owner/shipped version), not
server startup; `service set remote true` still delegates (OpenTunnel SDK) and is a
separate slice.

## Native automation manual runs: prompt/shell execute for real

```sh
bun rust/check-standalone.ts --automation-group  # record TS rows -> rust/automation-group-reference.jsonl
bun rust/check-standalone.ts --automation-group <opencode-native> | diff -u rust/automation-group-reference.jsonl -
# -> no diff
```

`POST /api/experimental/automation/:id/run` (`run_now`) no longer just records:
`prompt` admits a steer inbox item into the target session (explicit
`to.session`, else the automation's own session; subagent targets and missing
targets fail with the TS `InvalidError` reasons) and wakes the coordinator,
publishing `session.inbox.enqueued`; `shell` spawns unattended in the
background exactly like TS `runShell` (immediate reply carries `runCount` only,
then a second settlement notes bounded `Exit code: …` output — late completion
never overwrites a paused record); `code` records a bounded failure (Code Mode
runtime is a separate slice). Error texts match TS (`Resume the automation
before running it`, `An event automation runs only when its event arrives`);
probe rows verified: prompt delivered to the session history (`Say hi.`
present), shell settled `lastOutcome:"fired"` with `lastOutput:"Exit code: 0\nshell-run-marker"`.
Known non-regression: `--session-tools` differs only in the documented
`execute` (TS Code Mode) vs `read` (Rust direct) tool name recorded earlier.
Gates: fmt clean; clippy clean on touched preview files; `--bins` ok;
`--automation-group --mcp-ext` diff-clean; `check:drift` clean.

## Native client-hosted MCP over WS (`client-mcp` runtime)

```sh
bun rust/check-standalone.ts --client-mcp  # record TS rows -> rust/client-mcp-reference.jsonl
bun rust/check-standalone.ts --client-mcp <opencode-native> | diff -u rust/client-mcp-reference.jsonl -
# -> no diff
```

`GET /api/experimental/client-mcp` now attaches for real (was drain-only):
ticket gate kept, then the server registers the client under `name`
(`Transport::ClientWs` with outbox/inbox/next_id channels), sends
`initialize` (id 1) + `tools/list` (id 2), follows the `initialize` reply with
`notifications/initialized`, stores the `tools/list` reply as the entry's
tools (so the session runner registers `<name>_<tool>` direct tools and
`tools/call` round-trips through `request()` over the socket), routes all
later replies by JSON-RPC id, answers pings via the outbox, and unregisters
on close. Client entries are internal like TS `AttachedEntry`: marked
`client_ws`, never listed by `GET /api/mcp`, and removed entirely when the
socket closes.

Probe rows (identical TS/Rust): `client token 200`, `client attached []`
(never listed in either), `client wire [initialize, notifications/initialized, tools/list]`,
`client detached []`. Caveat kept honest: model-driven invocation of a client
tool is not exercised by the probe in either server (TS records no tool part
via its fixture either; TS calls it through its internal registry) — the Rust
runner path is the same `call_tool` used by stdio/HTTP servers, and the manual
WS probe verified registration visible in `/api/mcp` before the internal-only
alignment plus clean detach. Gates: fmt/clippy clean on touched files; `--bins`
ok; `--client-mcp --mcp-group --mcp-runtime --ws-links` diff-clean; drift clean.

### Interactive permission asks in tool calls

An `ask` permission in the runner no longer fails fast: it registers a
pending request (`permission::register_ask`, decision recorded on settle),
publishes `permission.asked`, and awaits `permission::await_decision`
(interrupt-aware) — `once`/`always` proceed, `reject`/interrupt fail with
`The user declined the request`. The drain captures session + interrupt
watch + bus into `ACTIVE_ASK` (like ruleset/env) so tool closures can ask.
Probe `--permission-interactive`: Rust shows
`count:1 actions:["read"]`, reply `once` → 204, tool `read` completed,
answered. TS records no ask in this fixture (its Code Mode `execute`+shell
path completes without a `read` ask) — recorded form divergence, same class
as `execute` vs direct tools (`--session-permission` differs only in that
tool name). Gates: fmt/clippy clean on touched files; `--bins` ok;
`--permission-flag-usage` diff-clean; drift clean (after freeing disk:
root hit 100%, `target/debug/{deps,build}` pruned, 20G free).

### Automation `code` actions: embedded JS runtime (psychoscript)

`code` automations execute for real in the embedded psychoscript VM (already
in the shipped graph via `opencode-plugin`'s `script` feature; the CLI adds a
direct workspace dependency on it — no new third-party crate, no TS fallback).
`preview/automation_code.rs` ports the TS subset: textual `tools.<path>`
scan (dot/bracket forms), forbidden-tool rejection with TS's exact message,
unknown-tool rejection, `input = {state, now, runs, args}` bindings, async
`tools` hosts (builtins through the runner's tool set under unattended
policy — `ask` allows, explicit `deny` blocks; MCP through `mcp::call_tool`),
automation `timeout`, 32 KiB output bound, and `{state?, done?, send?}`
decoding with TS's error prefix. Settlement: returned state persists (and is
carried in the response), `send.prompt` (optional `send.to`) admits into the
target session, failures record `failed` without pausing (`codeFailed`).
Verified manually against the preview (`fired`, state `{ok:true}` persisted,
send delivered as a user message). Creation authorization now mirrors TS
HTTP exactly (`authorize_code_creation`, `Unattended = []`): scan/resolve
first, explicit `deny` fails fast (403), saved approvals allow, and any
remaining `ask` — including scoped `ask` resources like `read:fixture.txt`
(TS `request(item)` resources `["*", ...scoped]`) — returns
`403 ForbiddenError: Permission <action> needs approval, and nobody is
present to give it`. The `code` row of `--automation-group` is now
byte-identical TS vs Rust (the 403 above). Execution-time unattended grants
still apply to already-authorized automations.

### Automation scheduler: due timer firing

A background tick (`automation::tick`, spawned from `serve()` every
`OPENCODE_AUTOMATION_TICK_MS` ms, default 1000, 0 disables) fires active
timer automations whose `next_due_at` has passed: it re-reads each candidate
(claim), executes it through the same `run_once` core as manual `run`
(prompt admission / shell background / code bounded failure), and advances
`next_due_at` from `now` so missed slots are skipped, never burst (TS
`AutomationLifecycle` subset). Event automations never fire from the tick.
Verified: Rust probe row `automation scheduler fired {runCountAtLeast1:true,
lastOutcome:"fired"}` within seconds of creating a `1 seconds` automation.
Recorded divergence: the TS reference in the same fixture window reports
`runCountAtLeast1:false` after 30s (its loop waits on lease/leadership and
`nextWake` only looks at future slots, so the fixture never takes the tick);
the Rust scheduler firing is the intended `Automation.tick` behavior, kept
as-is rather than slowed to match. Gates: fmt/clippy clean; `--bins` ok;
drift clean (see below).

## Full probe battery (93 modes, TS reference vs Rust binary)

Ran every registered `--<mode>` probe against the Rust binary and compared
with its TS reference (`rust/*-reference.jsonl`):

- **103/109 byte-identical** in raw output after the Code Mode + continuation-publication + shell-in-Code-Mode + automation-interval-floor + debug-location-boot + skill-boot-gate + stateless-generate-location + project-update + push-session + space-subscribe + pairing + artifacts + pty-snapshot + artifact-updated + plugin-inventory + plugin-updated + plugin-package + pty-vt + pty-attach + pty-color + machine-link slices (109 modes; battery runs intermittently flake `session-stats` default on timing — reruns clear it).
- Excluding `poll` rows (pre-refresh reads TS emits and Rust resolves
  synchronously — the established comparison rule for this harness),
  **108/109 identical**; `catalog-env`, `catalog-flags`, `catalog-full`,
  `catalogs`, and `startup` join the clean set (their raw diffs are poll
  rows and `settings` map key order only).
- Remaining 1 mode is dispositioned (`vcs-diff`, one row): `vcs.base`
  provider-selection timing window — TS registers `opencode.vcs.git` from its
  internal plugin list asynchronously after the first scoped read of a
  location, so `status → base` immediately after still answers `null` there
  while the preview's synchronous boot resolves one request earlier; no
  synchronous signal exists to mirror without artificial delays (see the
  VCS section for the direct TS probes).
  `session-events`, `session-shell-background`,
  `automation-group`, `debug-group`, `skill-file-watch`, and the three
  stateless `generate-*` modes are diff-clean (continuation
  publication suppressed with persistence kept; Code Mode shell foreground
  semantics; TS `every` interval floors — prompt/shell ≥1 minute, code ≥15s —
  reject the fixture's `1 seconds` on both servers, so no scheduler fire is
  observed; debug.location lists booted locations only).
- Two harness-noise rows normalized in the probe itself (random 500 `ref`
  now recorded as presence; empty-page cursor now recorded as present keys)
  and one real fix: the messages cursor serializes explicit `null`s on an
  empty page like TS (`Some(None)`), verified by `--session-admission` and
  `--session-messages` now diff-clean.

### Session commands: agent/model switch and subagent spawn

`POST /api/session/:sessionID/command` now applies the command definition's
routing effects like TS `ConfigCommandPlugin`: `resolve_command_template`
returns the full `ResolvedCommand` (template + `agent` + `model` (string
`provider/model` or object) + `subagent`/`subtask` + description, agent mode
resolved from effective config). A normal command switches agent/model
durably (`SessionPatch` + `agent.selected`/`model.selected` events, no-op
when already selected on agent) before prompting this session; a subagent
command (flag or subagent-mode agent) creates a child `SessionInfo` under
this session with the selected agent/model, prompts it with the
`You are a subagent spawned by another session.` prefix, and wakes it.
Verified in `--session-command` (diff-clean):
`command switcher applied {agent:"build", model:"session-fixture/fixture-model"}`,
`command subagent child {hasChild:true, parentIsSelf:true, agent:"build"}`.
Gates: fmt/clippy clean; `--bins` ok; drift clean.

### Prompt attachments: unknown types admitted, bad schemes exact

Admission no longer rejects unknown media: MIME resolves like TS
(`detect_media_type` sniff, else declared/extension fallback excluding
octet-stream/image/pdf/textual per `fallbackMime`, else
`application/octet-stream`) and the history lowering degrades unsupported
media to `ERROR: Cannot read …` for models without the modality (already
ported). Non-`data:`/`file:`/`media:` URIs fail with TS's exact
`AttachmentError` (`field: "files"`):
`Unsupported attachment URI: <uri>`. Verified in `--session-attach-media`
(diff-clean): unknown-type data URL admitted 200, `https://` URI 400 with
the exact message/field. The now-unused `unsupported()` helper was removed.
Gates: fmt/clippy clean; `--bins` ok; drift clean.

### Prompt attachments: `media:<hash>` re-admission

`materialize_attachments` now handles `media:<sha256>` URIs like TS
`readBlobAttachment`: validates the lowercase-hex hash, reads the stored
blob row + bytes unchanged (they were normalized at first admission), and
re-admits with the stored MIME. Unknown/malformed refs fail with TS's exact
shape (`InvalidRequestError`, `field: "files"`, no `kind`):
`Attachment is no longer stored: media:<hash>`. The probe harness had a
pre-existing shadowing bug (a second `mediaModel` for image generation
shadowed the attach-media one) — renamed the generator fixture to
`imageGenModel`; `--generate-execute`'s recorded TS-vs-Rust divergence
(TS 404 vs Rust executes) is unchanged. Verified: `--session-attach-media`
diff-clean including `media ref readmitted 200` and the missing-ref 400 row
byte-identical. Gates: fmt/clippy clean on touched files; `--bins` ok;
drift clean.

### Hosted GPT-Live: Console credential + org header

Without an OpenAI key, `openai-live` falls back to the hosted OpenCode
connection exactly like TS `sessionAccess`: the active stored `opencode`
credential (key value or oauth access token; `external` never qualifies),
the model's configured `settings.baseURL` from the effective catalog, and
`x-opencode-org-id` only when credential metadata carries a string `orgID`.
Missing credential or missing base URL yields TS's exact 503
(`GPT-Live needs an OpenAI API key … or an OpenCode Console connection …`,
`service:"openai"`). Verified against a loopback fake: stored key
`oc-hosted-key` + `orgID:"org-42"` → `POST /v1/live/sessions` with
`Authorization: Bearer oc-hosted-key`, `x-opencode-org-id: org-42`, session
200 `{type:"webrtc", sdp:"v=0 hosted-sdp"}`. `--voice-models` and
`--voice-session` stay diff-clean.

### Voice sessions: brokered connect (SDP exchange / ephemeral secrets)

`POST /api/experimental/voice/session` brokers for real when a credential
exists (was a flat 503). Port of TS `Realtime.connect`: transport validation
(`<model> only supports <types> transport` → 400), key resolution from the
provider's catalog env vars, then per engine — `openai-live`:
`POST {base}/live/sessions` → `{type:webrtc, sdp}`; `openai-realtime`
websocket: `POST /realtime/client_secrets` (60s expiry) →
`{type:websocket, url, token, expiresAt}`; `openai-realtime` webrtc:
multipart `sdp`+`session` to `/realtime/calls[?dcid=]` → answer SDP;
`xai-realtime`: client secret at xAI; `gemini-live`: `POST /auth_tokens`
(`x-goog-api-key`, 30-min token, 60s session) → constrained WS URL + expiry
seconds. Provider failures map to 503 `ServiceUnavailableError` with
`service`; rejections map to 400. Provider bases default to TS's exact URLs
(`OPENCODE_VOICE_{OPENAI,XAI,GOOGLE}_BASE` overrides exist only so tests can
point at a loopback fake; the hosted GPT-Live `opencode` org-header path is
not ported because the preview stores no such credential metadata).
Verified: `--voice-session` diff-clean (unknown model 400, no credential
503, bad transport without credential 503 in both) and a manual loopback
probe with `XAI_API_KEY` set returning `secret_xai_1` plus the 400 transport
rejection with a key present. Gates: fmt/clippy clean on touched files;
`--bins` ok; drift clean.

### Session inbox list: capability header, query ignored

`GET /api/session/:sessionID/inbox` no longer rejects query strings. TS
selects the media-refs read by the `x-opencode-capabilities` header
(`experimental-media-uri`, comma-split, case-insensitive — `wantsMediaRefs`),
never by query; the endpoint takes no query at all. The preview stores
attachments inline (blob registered apart), so both reads return the same
rows; the header predicate (`session::wants_media_refs`) is kept as TS's
branch point and query strings are ignored. Verified in
`--session-inbox-ops` (diff-clean, random ids normalized to count/presence):
`inbox list ignores query 200`, `inbox list media refs capability 200` with
the parked item present in both.

### PTY WebSocket single-use ticket consumption

The PTY upgrade (`/api/pty/:ptyID/connect`) now consumes a present
`?ticket=` against scope `pty:<id>` + request directory (resolved with the
same `location::requested` rule emission uses: query directory, else the
process cwd — a raw `location[directory]`-only scope broke ticketed
connects without that parameter). Refusal is `403` empty; a ticketless
upgrade still relies on the Basic auth gate above the raw socket, like TS.
The persistent-PTY connect-token now also emits a real scoped ticket
(was an unstored id). Verified: `--pty-ws` diff-clean including
`pty ws ticket reuse refused {opened:false}` in both servers, and
`--client-mcp` still diff-clean after the same resolution fix there.
Gates: fmt/clippy clean on touched files; `--bins` ok; drift clean.

### Single-use connect tickets (`PtyTicket` parity)

`preview/tickets.rs` is a real single-use store (TS `PtyTicket`): `issue`
mints a ticket scoped to `pty:<id>` or `mcp:<name>` plus directory with a 60s
TTL (capacity-capped with expired-first eviction); `consume` removes it
atomically only on an exact scope match (mismatch keeps it, expiry drops it).
Emission points now store scope: `POST /api/experimental/client-mcp/token`
(`mcp:<name from query>`, respuesta `expires_in`) and
`POST /api/pty/:id/connect-token` (`pty:<id>`). The `client-mcp` WS attach
consumes with `(mcp:<name>, location[directory])` and refuses 403-empty on
mismatch/reuse/expiry; a ticketless attach still requires the Basic auth
already enforced above the raw socket. Verified in the probe: reusing a
consumed ticket does not open (`opened:false` in both servers). The PTY WS
attach path keeps its existing Basic-auth gate (its ticket issuance is stored
scoped now; consumption there is unchanged, like TS server-side upgrade in
the client tests).

## Native MCP extensions: skills catalog, app/call, events validation

```sh
bun rust/check-standalone.ts --mcp-ext  # record TS rows -> rust/mcp-ext-reference.jsonl
bun rust/check-standalone.ts --mcp-ext <opencode-native> | diff -u rust/mcp-ext-reference.jsonl -
# -> no diff
```

Corrections found by executing the probe (all in the preview, no new HTTP surface):

- The fixture entry was rejected by both servers until its digest carried the
  `sha256:` prefix and the manifest used real frontmatter (`name` must equal the
  root's last segment; digest is `sha256:<64 hex>`). `decode_skill` now enforces
  exactly that (frontmatter name rule, description length, listed resources with
  `size`/`sha256:` digests inside the root including SKILL.md itself).
- MCP skills register in `skill_list` as `<server>:<name>` with `name = id`
  (TS `Skill.Name.make(id)`), `path = skill://<id>/SKILL.md` via the URI, empty
  lazy content; `skill_file` resolves `<server>:<name>` from the snapshot and
  `<server>:<uri ending /SKILL.md>` via `skills/get`, reading through
  `resources/read` with size/digest verification (`read_skill_file`), returning
  the body without frontmatter for `SKILL.md`. No banner is prepended on
  `skill/file` (TS `Skill.instructions` adds it only at activation).
- `app/call` executes for real (TS `McpTool.appCall` order): `mcp_apps` flag gate
  (`flag::mcp_apps_enabled`, location-scoped), tool resolution + `app` visibility
  refuse before the session check, then permission over the session ruleset
  (`runner::ruleset_for(config, agent, session.permissions)` + `evaluate_rules`:
  built-in allow-all wins, explicit deny → `Permission denied: <action>`,
  unresolved ask → `The user declined the request`), then `tools/call` returning
  `{isError, content, structuredContent?, _meta?}`; a failed call is an
  `isError: true` result, never an HTTP error. Verified row: `ext app call`
  `200 {isError:false, content:[{type:text,text:"echo:hi-ext"}]}`.
- `events/list` is NOT fetched at connect (TS wire in the probe:
  `server/discover, skills/list, tools/list` at connect; `resources/read` only
  when the skill file is read). `entry.events` stays a lazy cache populated by
  `mcp::event_types` (modern + events extension, paginated live read, per-entry
  `decode_event_type`), consumed by automation validation: an `Event` trigger
  now fails create/update unless the server is connected and offers the type
  with `push` delivery (`No push event type <name> on MCP server <server>`,
  TS `AutomationEvent.check` / `checkEvent`). Dead helpers from the earlier
  stub (`tool_app_uri`, `runner::assert_app_permission`) removed; clippy clean
  on the touched preview files.

Gates: `cargo fmt` clean; `cargo clippy -p opencode-cli --features
native-stdio-preview --all-targets` clean on preview files (remaining warnings
live in untouched `opencode-ai`); `cargo test -p opencode-cli --features
native-stdio-preview --bins` ok; probes `--mcp-ext --mcp-pool --mcp-modern
--mcp-remote --mcp-runtime --mcp-tools --mcp-group` all diff-clean vs their
references; `check:drift` clean. Cache cleanup: `target/debug/incremental` and
`.fingerprint` removed before builds (root disk ~99% full, ~5.9G free).

## Native service discovery: `OPENCODE_TS_BIN` no longer preferred by default

`connect::Env::ts()` now resolves to this binary itself (`current_exe`, falling
back to the bundled server beside it, never to a bare `opencode` on PATH), so
`Owner` preference, `newer_binary` restart checks, and `mismatch` warnings all
compare against the native binary. `ts_bin`/`OPENCODE_TS_BIN` are still read
into `Env` for explicit external-service interop tests, but they never win on
default paths (verified by `discovery_prefers_this_binary_over_the_typescript_one`
and the updated `mismatch` assertions). `delegate.rs`
(`exec`/`spawn`/`enable_remote`) has no production callers left — only the
interop tests in `crates/cli/tests/delegate.rs` (7 passed) exercise it — and
`service set remote true`/`pair --remote` already run through the native
OpenTunnel client. `discover::discover` likewise prefers this binary's own
service (`current_exe`), never `TsCommand::from_env()`. Gates:
`cargo test -p opencode-service --lib connect::` 12 passed;
`cargo test -p opencode-cli --test delegate --test service` ok;
clippy clean on `opencode-service`; cache cleanup done (root ~99%, ~7.8G free).

### Machine link Noise_XX handshake + pairing (verified)

- `machine.*` HTTP is implemented in Rust against the preview store:
  `list` (statuses `unpaired`/`offline`/`online`/`incompatible` from stored
  rows + an in-memory live registry keyed like TS `Machine.make(...).status()`,
  with `refuse` not overriding a live connection), `add` (name validation
  `invalid_name` 400, idempotent insert, `AlreadyPaired` 409 `ConflictError`,
  join string `ocjoin_` + base64url JSON `{v,home,secret,expires,reach}`
  with `sha256(secret)` hash stored, 300s TTL, `join_too_long` guard),
  `remove` (204 / `MachineNotFoundError`), `update` (unknown 404,
  `invalid_version` 400 validated before link state, offline 503 with
  `describeRefusal`, online `up-to-date` shortcut when the hello version is
  ≥ `0.2.0`; worker RPC itself is a later slice), `file/ticket` (POST only;
  ticketless-shaped URL, matches TS when GET is used: 404 empty) and
  `file/list` (known-but-offline 503 / unknown 404 / not-a-machine-path 400).
  Flag gate reads `machines` from the global-config location
  (`flag.rs` now resolves `experimental.machines`); disabled → 403.
- Home identity persists at `<state>/machine/home-key`: raw 32-byte seed,
  `wx` create, mode `0600` (dir `0700`), loaded with the TS length/mode
  `InvalidKey` messages; Ed25519 sign via ring PKCS#8
  (`from_pkcs8_maybe_unchecked`, v1 seed-only documents) and verify accepting
  any 32-byte key. A unit test pins seed→public/signature against Node vectors.
- `/api/experimental/machine/link`: full Noise_XX responder (TS `Link.serve`)
  inside a 10s deadline: exact-size msg1/msg3, msg2 home proof
  `HOME‖static‖h1`, msg3 worker proof `MACHINE‖remote‖h2` + flag/secret gate,
  identify-then-join admission (secret hash spent on try), welcome =
  `toWelcomeName(machine)` as one transport message, then the framed hello:
  protocol 3/4 → registered `online` `{os,arch,version?,connection:{type:"websocket"}}`
  and drained until close (protocol-4 mux is a later slice); out-of-range →
  framed `hello-refused {minProtocol:3,maxProtocol:4,recommendedVersion:"0.2.0" if <3}`
  then bare close; unreadable → recorded `incompatible`, bare close. Every
  refusal: close 1008, empty reason, no extra frames. Flag off → bare 404.
- Bug found and fixed in the Rust Noise AES-GCM decrypt: `open_in_place`
  returns the plaintext slice; returning the whole buffer kept the tag bytes
  (msg3 static came back 48 B). Covered by the live handshake probe.
- Evidence: `bun rust/check-standalone.ts --machine-link-handshake` is
  byte-identical TS vs Rust (invalid name, add shape, valid join → welcome +
  `online`, reconnect, wrong secret → closed, bad worker signature → closed,
  hello protocol 2 → framed hello-refused + `incompatible` bookkeeping,
  update unknown/bad-version/up-to-date, remove). Neighbors
  `--machine-link`, `--machine-push`, `--ws-links` byte-identical. Reference
  saved as `rust/machine-link-handshake-reference.jsonl` (reach normalized in
  the probe: TS appends `{type:"iroh"}` when its endpoint binds; the preview
  has no Iroh). Gates: `cargo fmt --check` clean, clippy clean on touched
  files, `cargo test -p opencode-cli --bins` 158+10 passed, `check:drift`
  clean.

### Battery 110 modes + worker update RPC (verified)

- Full battery (110 modes, semantic compare excluding `poll` rows):
  **104/110 pass**. Fails: `catalog-env`, `catalog-flags`, `catalog-full`,
  `catalogs` (known poll/settings-order class) and `vcs-diff` (known
  `vcs.base` timing window). `--machine-link-handshake` is byte-identical in
  raw output; its one battery DIFF was timing flake (the `online` listing
  depends on the probe's open-socket window) — rerun byte-identical.
- Worker `update` RPC over protocol 3 is implemented: outbound framed
  messages go through a per-machine channel with a writer task encrypting
  them; inbound `update` replies are matched by `req` to the waiting HTTP
  call (oneshot registry). `POST .../update` now performs the real RPC in
  the non-shortcut paths: ok → `UpdateResult {machine,version,state,
  runningProcesses?,activeForwards?}` (state defaults `downloading`);
  refused → 409 `ConflictError` `"<m>'s worker did not update: <message??reason>"`;
  timeout (30s `UPDATE_DEADLINE`) → 503; link lost mid-call → 503
  `Lost connection to <m>; the update may or may not have started.`
  Evidence: `--machine-update-rpc` byte-identical TS vs Rust (explicit
  version + `drain` → `draining` with counts; `force` + refusal → 409).
  Reference: `rust/machine-update-rpc-reference.jsonl`.
- Gates: fmt clean, clippy clean on touched files, `cargo test --bins`
  158+10 passed, `check:drift` clean; neighbors `--machine-link`,
  `--machine-push`, `--ws-links`, `--machine-link-handshake` byte-identical.

### mux-v1 protocol-4 session (verified, control channel)

- Frame codec in Rust (`machine/mux.rs`) matches all 12 valid and rejects
  all 15 invalid pinned vectors from `packages/core/test/fixture/mux-v1-vectors.json`
  (unit test). Home session (`role: "home"`, default budgets): SETTINGS is
  the first mux frame after a protocol-4 hello
  (`{version:1, controlCredit:524288, maxBulkPayload:65514, channels:["bulk-read","bulk-write"]}`),
  channel 1 carries the same JSON RPCs as wire-v3 with `MSG_END` reassembly,
  control send credit starts at `INITIAL_CONTROL_CREDIT` (256 KiB) and grows
  by the peer SETTINGS delta, receive credit is the 512 KiB window with
  `WindowUpdate` returned once ≥ half is consumed; `update` replies dispatch
  by `req` exactly as on protocol 3. Non-control frames currently close the
  demux (bulk channels are the next slice).
- Evidence: `--machine-mux` byte-identical TS vs Rust (welcome, home
  SETTINGS first with exact fields, update ok/refused over ch1, worker saw
  2 update RPCs, machine listed `online`). Reference:
  `rust/machine-mux-reference.jsonl`. Neighbors `--machine-link-handshake`,
  `--machine-update-rpc`, `--machine-link` byte-identical. Gates: fmt clean,
  clippy clean on touched files, `cargo test --bins` 159+10 passed.

### Machine file routes over mux bulk-read + fs control (verified)

- Dynamic mux channels in the home session: `OpenAck` delivers to the
  opener (ok value carries ack `initialCredit` as send credit; refusal
  becomes `ChannelFailure` with `fsError`), inbound bulk `Data` appends to
  the channel's chunk queue (FIN closes it), `WindowUpdate` returns credit,
  `Reset` fails the channel. The mux writer now also carries pre-encoded
  frames (OPEN/DATA/WINDOW_UPDATE/RESET) from `machine.rs`.
- `files` over the link (TS driver): `stat`/`list`/`read` via control `fs`
  RPC (`call_worker_fs` with `allowsRefusal` mapping), `read` switches to
  `bulkReadAll` on mux links when the range is whole-file or > 64 KiB
  (credit 1 MiB, `FileInfo` required from the ack, window returned at half
  consumption, clean-close Reset). `file/list` resolves symlinks through a
  zero-byte read and sorts directories first (TS `fileList`).
- HTTP: `file/ticket` now issues the real 1-hour ticket
  (`<expiry>.<mac>`, payload `<expiry>\n<path>`, digest-derived key like
  session tokens) with `expires` in ms. New `GET file/read` route mirrors
  TS `serveFile`: one-byte probe read, `W/"<size hex>-<mtime hex>"` ETag,
  Last-Modified, 304 handling, single Range (206/416), download headers,
  body via bulk or control read. Error mapping follows TS `fileErrors`
  (404 `FileNotFoundError`, 403/409 by reason text, 503 offline).
- Evidence: `--machine-file` byte-identical TS vs Rust (ticket shape, list,
  small read + ETag/disposition, 304, range 206 with hash, 404 missing,
  400 not-a-machine-path). Reference: `rust/machine-file-reference.jsonl`.
  Neighbors `--machine-link-handshake`, `--machine-mux`,
  `--machine-update-rpc`, `--machine-link`, `--machine-push` identical.
  Gates: fmt clean, clippy clean on touched files, tests 159+10, drift clean.

### Machine bulk-write over mux (verified by unit roundtrip)

- `bulk_write_all` in Rust mirrors TS `bulkWriteStream`: OPEN
  `{kind:"bulk-write", mode, initialCredit:4096}`, DATA honouring
  WINDOW_UPDATE credit, FIN with the last piece (empty FIN for empty
  payloads), outcome read concurrently on the same channel
  (`{"ok":true}` or `{"ok":false,"error":FsError}` → NotFound/WrongKind/
  Failed mapping; unreadable outcome → Failed). `write_machine_bytes`
  selects bulk over mux above the 64 KiB threshold and control `fs`
  (base64) below it, mirroring driver `write`/`append`. No HTTP caller
  writes to machines today (session tools do not yet route machine paths
  in the preview — recorded, not faked), so this slice is verified by a
  unit roundtrip test with a fake peer over the live registry: 200 KB in
  windowed chunks, byte-exact reassembly, ok outcome. Gates: fmt/clippy
  clean on touched files, tests 160+10, drift clean; `--machine-file`,
  `--machine-mux`, `--machine-link-handshake` still byte-identical.

### SessionTitle.generate (verified)

- Empty-title PATCH now regenerates like TS: first user message (or bounded
  conversation context with a current title: original head 2000 + recent
  tail within 8000 UTF-16 units, `Original request:`/`Recent conversation:`
  framing), title-agent selection per TS `selectTitle` (agent model →
  provider small-model families → lower variant; preferred re-resolved
  through runner select), one attempt with the selected model and a second
  with the primary when the first yields nothing, first-nonempty-line
  extraction, truncate at 100, rename only if still current and not
  renamed mid-flight (in-flight watch marks). Generation failures never
  error the PATCH. `text_boundary::head` added (UTF-16 budget, mirror of
  TS) with unit coverage.
- Evidence: `--session-title` byte-identical TS vs Rust (empty session
  no-op, regeneration from first message, idempotent second regeneration).
  Two recorder normalizations: pre-regeneration fallback title (TS stamps
  `New session - <ISO>` at create; Rust omits it there) and model-call
  count (TS also auto-generates after the first prompt in its runner).
  Reference: `rust/session-title-reference.jsonl`. Neighbors
  `--session-active`, `--session-switch`, `--session-generate` identical.
  Gates: fmt clean, clippy clean on touched files, tests 160+10 (+util 31).

### Session machine tools routing (verified)

- `read`/`write`/`edit` on typed machine paths (`gpu:/...`, `gpu:~/...`,
  Windows drive forms) now route through the live worker link instead of
  local confinement: `machine::resolve_typed_machine_path` mirrors TS
  `EnvironmentPath.typed` + `resolvePrefixed` (known-machine gate, absolute
  or `~` by machine rules, home expansion from the live hello, offline →
  tool failure before any permission ask). Reads use `fs stat` + driver
  selection (bulk-read on mux for whole files, control `fs read` ranges
  otherwise); writes preserve BOM (`writeTextPreservingBom`: 3-byte probe)
  and use bulk-write above 64 KiB, control `fs write` below; edits read,
  apply the local exact-match engine, write back with BOM preserved.
  `publish` of `toolCalls` unchanged for executed inner calls.
- Two load-bearing mux bugs found and fixed while proving it:
  (1) `serve_mux_link` polled the outbox (1 ms) then blocked reading, so a
  control message landing in the outbox while the read waited deadlocked
  (the worker was waiting for exactly that message) — the loop now
  `select!`s outbox vs next frame. (2) `bulk_read_all` and the
  `bulk_write_all` outcome reader treated the FIN empty-chunk sentinel as
  "keep waiting" instead of end-of-stream — timeouts on every bulk read.
- Drain continuation fidelity: when the internal `agent_loop` already
  continued past tool results and closed with final text
  (`continued_internally`, finish Stop), the drain no longer reopens a
  model step for a second public continuation. Instead it persists the
  closing text as its own assistant (finish Stop, tools step finishes
  ToolCalls) with no new step lifecycle — matching TS step/message shape
  (`--session-tools`: tool step + text step) without the extra model call
  the old path made. `record.needsContinuation` TS semantics preserved for
  the non-split paths.
- Config agent `disabled` key: the Rust overlay parser read `disable`;
  TS schema field is `disabled` (accepted both). A disabled title agent
  now actually disappears from `agents_for_root`.
- Evidence: `--session-machine-tools` byte-identical (protocol-4 worker:
  read of `filebox:/home/worker/a.txt`, 150 KiB bulk-write byte-exact on
  one bulk-write channel, edit round-trip; modelCalls 4 = TS). Neighbors
  re-run identical: `--session-tools`, `--session-events`,
  `--session-messages`, `--session-write`, `--session-edit`,
  `--session-title`, `--session-active`, `--session-compact`,
  `--session-generate`, full session battery (admission, interrupt, shell,
  background, subagent, glob, grep, patch, skill, permission, inbox-ops,
  message-get, synthetic, command, context, switch, remove, move, list,
  fork, diff, log, view-env, instructions), `--machine-file`,
  `--machine-mux`, `--machine-link-handshake`, `--machine-update-rpc`,
  `--machine-push`. Gates: fmt clean, clippy clean on touched files
  (remaining warnings pre-existing elsewhere), tests 160+10, drift clean.

### Machine file ticket-only read access (verified)

- `GET/HEAD /api/experimental/machine/file/read` now admits a signed
  ticket in place of credentials, mirroring TS exactly:
  `verify_file_ticket` (preview.rs) mirrors `ServerAuth.verifyFileTicket`/
  `verifySignature` — `<expiry>.<mac>` over `<expiry>\n<path>` with the
  `opencode-machine-file-v1` key (same digest-derived keying as issuance),
  digits-only expiry, constant-time compare, `expires*1000 > now`.
  `single_query_param` mirrors `singleSearchParam` (duplicate or empty →
  absent). The authorization gate exempts the route only when the ticket
  verifies for the exact `path`; a present-but-invalid ticket with valid
  credentials gets the handler 401 "File ticket is invalid, expired or for
  another path", and without credentials the generic gate 401 (TS
  middleware order). Ticket values differ across implementations by the
  already-dispositioned MAC derivation; probes never record them.
- Evidence: `--machine-file-ticket` byte-identical (valid ticket without
  credentials 200 + body/etag; no ticket 401 generic; bad ticket with
  credentials 401 handler message; bad ticket without 401 generic; ticket
  for another path both ways; credentials-only 200; empty ticket treated
  as absent; duplicated ticket param → generic 401). Pure expiry rejection
  shares the same verify path (exercised via invalid MACs). Neighbors
  identical: `--machine-file`, `--machine-link-handshake`, `--machine-mux`,
  `--machine-update-rpc`, `--session-machine-tools`, `--machine-push`,
  `--pairing`. Gates: fmt clean, no new clippy warnings on touched lines,
  tests 160+10, drift clean.

### Catalog settings key order + poll disposition (verified)

- The `catalog*` diffs were two distinct things: (1) TS cold-read `poll`
  rows (empty, then builtin-only, then settled list) recorded by the
  harness while its async catalog loads — excluded from the diff by the
  long-standing criterion (`Plugin.awaitActivation` contract: lists may
  be empty/partial cold; the Rust preview resolves synchronously and
  answers complete on the first read, so it legitimately emits fewer
  poll rows). (2) A real text diff: for the bundled `opencode` provider,
  TS serializes `settings` with `apiKey` first
  (`{"apiKey":"public","baseURL":…}`), Rust with `baseURL` first (the
  snapshot's key) because the `apiKey:"public"` enablement insert landed
  last. Fix: a fresh `apiKey` is `shift_insert`ed at position 0 in
  `providers_for` (an existing key keeps its position, matching the TS
  spread); model settings inherit the provider order, so the model rows
  follow.
- Evidence: `--catalogs`, `--catalog-full`, `--catalog-flags`,
  `--catalog-env` are text-identical TS vs Rust excluding `poll` rows
  (previously only semantically equal: 2 text diffs on the opencode
  provider settings). Neighbors identical: `--generate-text`,
  `--session-title`, `--plugin-inventory`. Gates: fmt clean, tests
  160+10, drift clean. No new clippy warnings on touched lines.

### Plugin supervisor operations in the inventory (verified)

- `inventory()` now mirrors TS `PluginSupervisor.resolve` instead of
  blindly appending locals and deleting removes: discovery adds come
  first, config ops apply after in scan order, and builtins carry an
  `enabled` set (listing = enabled pre builtins → loaded packages →
  enabled post builtins → failures, the registry's snapshot order).
  Removes only disable; `-*` also clears recorded failures; the two
  `PluginInternal.guarded` builtins (`opencode.provider.opencode`,
  `opencode.config.policy`) can never be removed. An `add` whose target
  selects plugins (matches a builtin id, `*`, `prefix.*`, or starts with
  `opencode.`) re-enables the matched builtins instead of loading.
  Locals still never execute (no loaded id; matching for them stays by
  path), and bare package specs stay pending offline as before.
- Evidence: `--plugin-ops` byte-identical (config
  `["-*", "-opencode.tool.read", "opencode.*", "-opencode.provider.openai", "bare-pkg@1.0.0"]`
  over one valid local and one broken local: total 110, both guarded
  kept, `opencode.tool.read` re-enabled, `opencode.provider.openai`
  off, 0 locals, 0 packages, 0 failed). Neighbors identical:
  `--plugin-inventory`, `--plugin-package`, `--plugin-updated`,
  `--plugin-group`. Gates: fmt clean, tests 160+10, drift clean; the
  clippy warning at plugin.rs:246 (`useless_conversion` in `local_info`)
  is pre-existing.

### Local plugin execution in the preview (verified)

- Local server plugins now execute for real in the Rust preview
  (`pluginexec.rs`): the entrypoint tree is loaded with a scoped module
  loader, compiled and run in a confined psychoscript VM; the default
  export is validated like TS (`id` + `effect`/`setup` function, else
  `LOAD_ERROR`), and `setup` runs against a host whose
  `tool.transform(editor.add)`, `tool.hook`, and `storage.*` land in Rust
  state. Functions never cross to the host (psychoscript refuses):
  registrations carry only data, and tool calls re-enter the plugin's own
  session via its exported `callTool`. Activations are cached per
  target+mtime. `local_info` reports the real declared `id` on success.
  Registered tools join the session tool registry by name (permission
  checked like the builtins) and execute through the plugin session.
  Intentionally out of scope for this slice: firing hook callbacks in the
  drain, the Effect-typed host domains, and npm package installs.
- Evidence: `--plugin-exec` byte-identical (plugin `fixture.echo`
  registering `echo_probe` + an `execute.before` hook): inventory row
  `{id:"fixture.echo", features:{server:true}, stateStatus:"active"}`,
  session echo round-trip with the marker reaching the model
  continuation (`modelCalls` 2). Unit test loads/calls a temp-dir plugin
  (161 passed). Neighbors identical: `--plugin-inventory`,
  `--plugin-package`, `--plugin-updated`, `--plugin-group`,
  `--plugin-ops`. Gates: fmt clean, tests 161+10, drift clean; one clippy
  false-positive remains on the homonymous JSON conversion in
  `storage.get`.

### Plugin hook firing in the session loop (verified)

- Executed plugins' `execute.before`/`execute.after` hooks now fire in the
  preview's tool execution, both paths TS covers: direct tools (wrapped in
  `preview_tools_async` via `wrap_plugin_hooks`) and Code Mode tools
  (inside `codemode_host`, where TS also fires them with
  `codemode:true`). Callbacks live in the plugin session's JS hook map
  (`callHook` export); payloads carry `tool/codemode/sessionID/agent/
  messageID/id/input` (+ `status`/`result` or `error` for after, matching
  TS `hookEvent`). `before` may rewrite `input` (the mutated input is what
  executes and what the recorder rows) and may reject the call by
  throwing; `after` observes success and error alike. The payload's
  `agent`/`messageID` are empty in the preview (the loop context does not
  expose them at the wrapper layer yet).
- Evidence: `--plugin-hooks` byte-identical (plugin rewrites `read`'s path
  to `sentinel.txt` in `execute.before`, writes storage in
  `execute.after`: sentinel reached the model, decoy never leaked,
  `modelCalls` 2 both sides). Neighbors identical: `--plugin-exec`,
  `--plugin-inventory`, `--plugin-package`, `--plugin-updated`,
  `--plugin-group`, `--plugin-ops`, `--session-tools`, `--session-events`,
  `--session-machine-tools`. Gates: fmt clean, tests 161+10, drift clean;
  the one remaining clippy note in pluginexec.rs is the known homonymous
  JSON-conversion false positive.

### Real hook context (agent/messageID) in plugin hooks (verified)

- Hook payloads in the preview now carry the real `Call` context instead
  of empty strings: `preview_tools_async` takes the drain's `agent` and a
  shared current-message cell (`Arc<Mutex<String>>`) that the drain and
  the transient generate update with each step's `assistant_id` before
  `run_step`. `wrap_plugin_hooks` (direct tools) and `codemode_host`
  (Code Mode, via `execute_tool`/`apply_codemode_placement` → `HookCtx`)
  fill `sessionID`, `agent`, and `messageID` from it; `id` remains the
  tool call id on the direct path.
- Evidence: `--plugin-hooks` byte-identical with the tighter fixture —
  the plugin mutates `read`'s path only when
  `agent === "build"`, `messageID` starts with `msg_`, and
  `sessionID === "ses_plugin_hooks"` (sentinel still arrives, decoy
  still hidden, both servers). Neighbors identical: `--plugin-exec`,
  `--plugin-inventory`, `--plugin-package`, `--plugin-updated`,
  `--plugin-group`, `--plugin-ops`, `--session-tools`,
  `--session-events`, `--session-title`, `--session-generate`,
  `--session-machine-tools`. Gates: fmt clean, tests 161+10, drift clean.

### Plugin command domain + `session.prompt` host effect (verified)

- Plugins can now register session commands that behave like TS
  `Command` definitions: `ctx.command.transform(editor.add)` captures
  `{name, description}` (executor strips are data-only; the `execute`
  function stays in the plugin session behind `callCommand`), the
  commands appear in `GET /api/command` after config/markdown commands,
  and `POST /api/session/:id/command` dispatches to them when no config
  template matches (unknown names still 404 `CommandNotFoundError`).
  Command failures surface as `CommandExecutionError` 500 like TS.
- `ctx.session.prompt` is a real host effect: the executor's host
  services slot (store/coordinator/bus installed at server start, with
  drain-active fallbacks) admits the prompt through the same durable
  admission as `POST .../prompt`, publishes `session.inbox.enqueued`,
  and wakes the coordinator — so a plugin command can prompt its session
  and the model answers. The remaining `session.*` methods stay inert
  namespaces for now.
- Evidence: `--plugin-command` byte-identical (command `probe-cmd`
  listed with its description among 5, invoked 204, its prompt admitted
  and answered by the fixture model, `modelCalls` 1). Neighbors
  identical: `--plugin-exec`, `--plugin-hooks`, `--plugin-inventory`,
  `--plugin-ops`, `--session-command`; `--catalogs` identical excluding
  the known `poll` rows (commands_for appends plugin commands last).
  Gates: fmt clean, tests 161+10, drift clean; the two clippy notes in
  pluginexec are the known homonymous-JSON false positives (removing the
  conversion does not compile).

### Plugin `session` host domain: create/get/switch (verified)

- The plugin host's `session` domain gains real `create`, `get`,
  `switchAgent`, and `switchModel` over the installed host services,
  reusing the preview's own paths: creation goes through the extracted
  `session::create_from_input` (same validation/adoption/project
  resolution as `POST /api/session`), switches go through
  `Store::update_session` with the routes' no-op semantics (same
  agent/model re-selection returns without recording) and publish
  `session.agent.selected`/`session.model.selected`. `get` returns the
  stored `SessionInfo` JSON or errors like TS. The rest of `session.*`
  (list/remove/command/generate/synthetic/interrupt/update/move/
  context/hook) stays inert for now.
- Evidence: `--plugin-session` byte-identical (plugin command creates a
  child session via the host, switches it to agent `plan` and model
  `fixture-model`, reads it back, prompts it and its parent; the
  recorder observes the child by HTTP list with agent/model set, parent
  prompted). Neighbors identical: `--plugin-command`, `--plugin-exec`,
  `--plugin-hooks`, `--session-admission`, `--session-switch`,
  `--session-command`. Gates: fmt clean, tests 161+10, drift clean; the
  pluginexec clippy notes remain the known homonymous-JSON false
  positives.

### Remaining `session.*` plugin host methods (verified)

- `session.list`, `remove`, `interrupt`, `update`, and `synthetic` are
  now real host effects reusing the preview's HTTP paths: `list` reads
  through `Store::list_sessions` (filters from the TS input, no cursor —
  the plugin-facing list unwraps to rows/paged data like TS); `remove`
  interrupts, awaits idle, settles asks, removes, and publishes
  `session.deleted`; `interrupt` mirrors the route (missing session
  errors, otherwise `{interrupted}`); `update` applies
  title/metadata/permissions/archived in TS order with the same events
  (empty title is a no-op here — title generation needs the AI client,
  not in host services); `synthetic` admits via
  `Store::admit_synthetic` with the resume/revert wake rule. Still inert:
  `generate` (needs AI client/config in host services), `move` (project
  resolution + move bookkeeping), `context` (usage computation),
  `command` (the command route already covers it), and `hook`.
- Evidence: `--plugin-session-ops` byte-identical (plugin lists,
  creates, renames, interrupts (false, idle), removes, and synthetics
  its own tally into the parent: `ops-list:1 ops-after:2
  self:ses_plugin_ops interrupted:false gone:false` — `gone:false`
  matches TS: the removed child still lists within the same turn).
  Neighbors identical: `--plugin-session`, `--plugin-command`,
  `--plugin-exec`, `--plugin-hooks`, `--session-list`,
  `--session-remove`, `--session-synthetic`, `--session-switch`.
  Gates: fmt clean, tests 161+10, drift clean.

### Plugin `session.generate/move/context` host methods (verified)

- The last computed `session.*` host methods are real now: `generate`
  runs one transient model call through `runner::generate` (client and
  config joined `HostServices` at server start); `move` goes through the
  extracted `session::move_session_input` (destination resolution,
  apply-or-admit, child propagation — shared with the HTTP route);
  `context` reads the shared `session::context_usage_info` extraction
  (the HTTP route now delegates to it unchanged). Empty-title `update`
  still skips regeneration (no AI client needed there, deliberately
  left out), and `session.command` stays inert because the command
  route itself is the entry point.
- Load-bearing execution detail, reproduced in a disposable probe
  before fixing: deep tokio work awaited inside a psychoscript host
  future driven by `session.call` from a tokio task deadlocks — the VM
  driver parks the worker and ambient `tokio::spawn` never progresses,
  while the same work on a `spawn_blocking` thread with its own runtime
  completes and wakes the VM. `generate`/`move`/`context` therefore run
  through `run_deep` (blocking thread + current-thread runtime +
  oneshot), the same isolation the script carrier's pump uses.
- Evidence: `--plugin-session-gmc` byte-identical (plugin generates
  text, moves a child session to a new directory, reads context usage,
  and synthetics its tally into the parent). Neighbors identical:
  `--plugin-session`, `--plugin-session-ops`, `--plugin-command`,
  `--plugin-exec`, `--plugin-hooks`, `--session-generate`,
  `--session-move`, `--context-usage`, `--session-tools`. Gates: fmt
  clean, tests 161+10, drift clean.

### Plugin `agent` host domain (verified)

- `ctx.agent.list()` returns the preview's effective agent catalog for
  the plugin's location (`catalogs::agents_for_root`, deep work via
  `run_deep`); `ctx.agent.get({agentID})` returns the catalog entry.
  Verified against TS: an unknown id **throws** `Agent not found: <id>`
  in the host (unlike the editor's `get`, which is `undefined`) — the
  Rust host mirrors the throw. `transform`/`reload` stay inert. The
  plugin ctx's `location.directory` now carries the real root the
  plugin was loaded for instead of `""`.
- Evidence: `--plugin-agent` byte-identical (plugin lists 6 agents
  including build/plan, reads `build`, and captures the
  `Agent not found: no-such-agent` throw as an observable fact).
  Neighbors identical: `--plugin-session`, `--plugin-session-ops`,
  `--plugin-session-gmc`, `--plugin-command`, `--plugin-exec`,
  `--plugin-hooks`, `--session-switch`; `--catalogs` identical
  excluding the known `poll` rows. Gates: fmt clean, tests 161+10,
  drift clean.

### Plugin `model` host domain (verified)

- `ctx.model.list({types?})` returns the preview's effective model
  catalog for the plugin's location (enabled only; chat by default,
  requested types when given) wrapped as `{data}` like the TS client,
  and `ctx.model.default()` returns the location default the same way
  (`{data: null}` when none). Both go through new
  `catalogs::models_for_root`/`default_model_for_root` accessors and
  the deep-work `run_deep` dispatch. There is no `model.get` in the
  client API (it lives on the transform editor, still inert), matching
  TS.
- Evidence: `--plugin-model` byte-identical (plugin lists the catalog
  with and without the `chat` filter, finds the fixture model, and
  reads the fixture as default). Neighbors identical:
  `--plugin-agent`, `--plugin-session`, `--plugin-session-ops`,
  `--plugin-session-gmc`, `--plugin-exec`, `--session-generate`;
  `--catalogs` identical excluding known `poll` rows. Gates: fmt
  clean, tests 161+10, drift clean.

### Plugin `provider` host domain (verified)

- `ctx.provider.list()` returns the preview's available providers for
  the plugin's location (TS `Provider.available` filter) wrapped as
  `{data}`; `ctx.provider.get({providerID})` returns the catalog record
  by id over the full source registry and **throws**
  `Provider not found: <id>` for an unknown id, exactly like the TS
  host. Both go through new `catalogs::available_providers_for_root` /
  `provider_for_root` accessors via `run_deep`; `transform`/`reload`
  stay inert.
- Evidence: `--plugin-provider` byte-identical (plugin lists available
  providers including the fixture, reads `session-fixture` back, and
  captures the `Provider not found: no-such-provider` throw).
  Neighbors identical: `--plugin-model`, `--plugin-agent`,
  `--plugin-session`, `--plugin-exec`; `--catalogs` identical excluding
  known `poll` rows. Gates: fmt clean, tests 161+10, drift clean.

### Plugin `vcs` host domain (verified)

- `ctx.vcs` now exposes the client API shape over the preview's git
  cores: `get` (info or `{branch:{}}` markerless), `status`
  (porcelain rows with numstat), `branch.list` (for-each-ref names with
  search/limit), `base` (review base with the HTTP route's cold rule:
  unbooted location answers `null`), and `diff` (working/branch/
  committed against a ref, errors thrown like the 503 message). The
  cores were extracted from the HTTP handlers without behavior change
  (`vcs_status_rows`, `vcs_branch_names`, `vcs_base_for`,
  `vcs_diff_rows`, `vcs_info_for`); `init`/`transform`/`reload` stay
  inert. `shell` needs nothing: its host domain is hooks-only in TS,
  and shell-command execution already flows through the session's own
  shell tool.
- Evidence: `--plugin-vcs` byte-identical (plugin reads status
  tracked+untracked, lists `feature,main`, and diffs the working tree
  of the fixture repo `vcs-repo`). Neighbors identical:
  `--plugin-provider`, `--plugin-model`, `--plugin-agent`,
  `--plugin-exec`, `--vcs-shells`, `--vcs-init`, `--session-command`;
  `--vcs-diff` differs only in the known `vcs base` timing row. Gates:
  fmt clean, tests 161+10, drift clean.

### Plugin `skill` host domain (verified)

- `ctx.skill.list()` returns the preview's effective skill catalog for
  the plugin's location (`catalogs::skills_for_root`) wrapped as
  `{data}` like the TS client, via `run_deep`. The client API exposes
  only `list` (no `get` — that lives on the transform editor, still
  inert), matching TS. `shell` needed nothing in the previous slice
  (hooks-only domain in TS).
- Evidence: `--plugin-skill` byte-identical (plugin lists the catalog:
  `opencode` and `report` builtins present in both). Neighbors
  identical: `--plugin-vcs`, `--plugin-provider`, `--plugin-model`,
  `--session-skill`, `--session-skill-activate`; `--catalogs` identical
  excluding known `poll` rows. Gates: fmt clean, tests 161+10, drift
  clean.

### Plugin `reference` host domain (verified)

- `ctx.reference.list()` returns the preview's effective reference
  catalog for the plugin's location (`catalogs::references_for_root`)
  wrapped as `{data}` like the TS client, via `run_deep`. The client
  API exposes only `list` (add/remove/get live on the transform
  editor, still inert), matching TS.
- Evidence: `--plugin-reference` byte-identical (plugin lists the
  catalog with the `files` builtin present in both). Neighbors
  identical: `--plugin-skill`, `--plugin-vcs`, `--plugin-provider`;
  `--catalogs` identical excluding known `poll` rows. Gates: fmt
  clean, tests 161+10, drift clean.

### Plugin `integration` host domain (verified)

- `ctx.integration.list()` returns the empty catalog as `{data: []}`
  (the preview registers no plugin integrations yet, matching its
  HTTP route), and `ctx.integration.get({integrationID})` **throws**
  (as an async rejection, like the adapter) `Integration not found:
  <id>` — the TS host's exact failure. Connect/oauth/command subtrees
  and transform/reload stay inert.
- Evidence: `--plugin-integration` byte-identical (plugin lists the
  empty catalog and captures the not-found rejection). Neighbors
  identical: `--plugin-reference`, `--plugin-skill`, `--plugin-agent`,
  `--plugin-exec`, `--integration-group`. Gates: fmt clean, tests
  161+10, drift clean.

### Plugin `permission` host domain (verified)

- `ctx.permission.list/get` return the preview's pending-request
  registry for the session (bare array/request, no `{data}` envelope —
  the TS host returns them directly); `get` on an unknown id rejects
  with `Permission request not found: <id>`. `reply` settles through
  `permission::reply` (including always-saving). `assert` evaluates
  through `permission::ask` (saved approvals as fallback) and waits
  for the interactive reply when the drain context exists, settling as
  declined otherwise — the runner tool gate's exact semantics; a deny
  rejects with `Permission denied: <action>`.
- Evidence: `--plugin-permission` byte-identical (pending list empty,
  allow rule passes, deny rule rejects with its message, unknown
  request id rejects with its message — all four facts true in both).
  Neighbors identical: `--plugin-integration`, `--plugin-reference`,
  `--plugin-skill`, `--permission-interactive`, `--session-permission`,
  `--permission-flag-usage`. Gates: fmt clean, tests 161+10, drift
  clean.

### Plugin `rpc` host domain + HTTP dispatch (verified)

- `ctx.rpc.register(definition, handlers)` stores the handlers in the
  plugin's JS session (functions never cross to Rust) and registers
  only the definition's id+method names in a process registry;
  `ctx.rpc(definition)` builds a client over the registry. Declared
  errors (`ctx.error(type, message, data)` thrown by handlers) cross
  back tagged and map to `RpcError` 400; handler defects map to
  `rpc.internal` 500; unavailable ids to `rpc.unavailable` and unknown
  methods to `rpc.method_not_found`, like TS `Rpc.call`. The HTTP
  route `POST /api/rpc/:id/:method` now dispatches to the same
  registry (activating the location's plugins first) instead of the
  fixed unavailable reply, with the handler's 400/500 split.
  `AbortController` does not exist in psychoscript's globals here, so
  the handler ctx carries a minimal signal stub.
- Evidence: `--plugin-rpc` byte-identical (client call sum=5 inside
  the plugin, declared `math.boom` error with data via HTTP 400,
  unavailable id 400 `rpc.unavailable`). Neighbors identical:
  `--plugin-permission`, `--plugin-integration`, `--plugin-reference`,
  `--plugin-exec`, `--pairing`, `--misc-groups`. Gates: fmt clean,
  tests 161+10, drift clean.

### Plugin `mcp` host domain (verified)

- `ctx.mcp.list()` returns the preview's listed server snapshots
  (same rows as `GET /api/mcp`, client attaches excluded) wrapped as
  `{data}` like the TS client, via `run_deep` over the new
  `mcp::listed_servers` snapshot. `transform`/`reload` stay inert
  (the client API exposes only `list`).
- Evidence: `--plugin-mcp` byte-identical (plugin lists the servers
  visible in the isolated probe environment in both). Neighbors
  identical: `--plugin-rpc`, `--plugin-permission`,
  `--plugin-integration`, `--mcp-group`, `--mcp-runtime`. Gates: fmt
  clean, tests 161+10, drift clean.

### npm package plugins: cache resolution + execution (verified)

- Bare registry specs declared in config now resolve against the npm
  cache exactly like TS `Npm.resolve` (offline subset): spec parsing
  (bare/`name@spec`/alias `npm:`), cache key `name@spec` under
  `<cache>/opencode/npm/<key>/<generation>/node_modules/<name>` with
  the current (max numeric, non-rejected) generation. An installed
  package executes its entrypoint and inventories as `package` with
  target + installed version; its commands dispatch from the session
  command route too. Without an install the spec stays pending (never
  listed), as before. Installing from the network (Arborist reify,
  generations/staging, update/check) is still out of scope.
- Evidence: `--plugin-npm` byte-identical (cache seeded pre-boot by a
  real `npm install` of a local fixture package; inventory row
  `{id:"fixture.npm-pkg", target:"fixture-pkg@1.0.0", version:"1.0.0",
  active}`, command invoked 204 and run). Finding along the way: TS
  only picks the spec up from the on-disk workspace config in this
  harness alignment, not the env inline content. Neighbors identical:
  `--plugin-package`, `--plugin-ops`, `--plugin-inventory`,
  `--plugin-exec`, `--session-command`. Gates: fmt clean, tests
  161+10, drift clean.

### Plugin `websearch` host domain + HTTP dispatch (verified)

- `ctx.websearch.transform(editor.add)` registers providers (execute
  stays in the plugin session; only id+name cross to a process
  registry). `ctx.websearch.providers()` returns `{data}` sorted by
  name like TS; `ctx.websearch.query` executes in-session (re-entering
  the session lock from inside the plugin would deadlock — the bridge
  calls the registered execute directly, as the carrier's pump does).
  The HTTP routes now dispatch to the same registry: `/api/websearch/provider`
  lists registered providers (activating the location's plugins
  first) and `POST /api/websearch` runs the named (or sole/default)
  provider, keeping the previous selection errors when none exists.
- Evidence: `--plugin-websearch` byte-identical (provider listed by
  HTTP with its name, queried by HTTP with a result row, and queried
  from inside the plugin via the host). Neighbors identical:
  `--plugin-mcp`, `--plugin-rpc`, `--plugin-exec`, `--websearch`.
  Gates: fmt clean, tests 161+10, drift clean.

### Plugin `worktree` host domain (verified via the git default)

- `ctx.worktree` exposes `list/create/remove/refresh` over the
  preview's git cores (extracted from the HTTP handlers without
  behavior change: `worktree::create_for_host`/`remove_for_host`/
  `refresh_for_host`/`list_for_project`), returning bare results like
  the TS host (list is the bare array). Plugin-registered strategies
  are captured (id only crosses to Rust) and executed in-session by
  the bridge, notifying Rust back through `worktree.record` to
  persist/publish — re-entering the session lock from Rust deadlocks,
  the same constraint as websearch. The TS service's full strategy
  ceremony (source-row requirements, canonicalization of the created
  directory) is stricter than a fake strategy can satisfy in the
  probe; the verified path is the git default, which is also what
  the HTTP routes use.
- Evidence: `--plugin-worktree` byte-identical (plugin refreshes,
  lists, creates, and lists again via the host; created directory
  observed in both). Neighbors identical: `--plugin-websearch`,
  `--plugin-mcp`, `--plugin-exec`, `--worktree-group`,
  `--session-command`. Gates: fmt clean, tests 161+10, drift clean
  (one transient drift-oracle failure passed on immediate rerun).
