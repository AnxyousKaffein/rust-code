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

### Plugin `aisdk` host domain: sdk hook firing (verified, frequency differs)

- `ctx.aisdk.hook("sdk", cb, {providerID?})` subscriptions are captured
  (name only crosses to Rust; callbacks stay in the plugin session
  behind `callAISDKHook`). The runner fires `sdk` at model
  construction in the drain and in transient generate, with the TS
  event shape (`model`/`package`/`options`); the providerID filter is
  applied bridge-side. Mutations of `options` are not re-applied (the
  Rust client has no swappable SDK object) and `language` hooks were
  initially captured but not fired — see the later entry.
- Frequency divergence, observed not assumed: TS builds/caches the
  provider SDK once (its hook fires on construction, which can precede
  subscription), while the preview fires per drain/generate. The
  probe therefore asserts the common observable (the command's
  synthetic arrives in both) rather than the stored value.
- Evidence: `--plugin-aisdk` byte-identical. Neighbors identical:
  `--plugin-worktree`, `--plugin-websearch`, `--plugin-exec`,
  `--session-generate`, `--session-tools`. Gates: fmt clean, tests
  161+10, drift clean.

### Plugin `experimental.artifact` host domain (verified partially; exposure scope diverges)

- `ctx.experimental.artifact.transform` is implemented bridge-side:
  the editor `add`/`remove`/`default.set` mutate an in-session registry
  and notify Rust with data only (id/name/capabilities/audiences/
  defaultAudience/prompt); the provider functions stay in the plugin
  session. `local` can never be replaced or removed, matching the TS
  editor guard. `reload` is inert (no generation bump in the preview).
- The HTTP providers route lists plugin-registered providers for
  the resolved location (default first, then name — the TS ordering),
  with the same `local` row as before when nothing is registered.
- Observed divergence (not hidden): in the probe, TS does not list the
  plugin's provider in `providers` (only `local` before the drain; a
  500 after it), while the preview lists it with `default: true`. The
  TS artifact state for a location booted without a session does not
  pick up the local plugin's registration in this harness; the preview
  derives providers from the location's loaded locals. The probe
  therefore asserts only the common observable (transform accepted,
  command runs, synthetic arrives) and this entry records the scope
  difference. Publishing through plugin providers was not wired in
  this slice (the preview published only via `local`) — superseded by
  the plugin-provider publishing entry below.
- Evidence: `--plugin-artifact-domain` byte-identical on the common
  facts. Neighbors identical: `--artifacts`, `--artifact-updated`,
  `--plugin-aisdk`, `--plugin-websearch`, `--plugin-exec`,
  `--session-command`. Gates: fmt clean, tests 161+10, drift clean;
  clippy has no new warnings in the touched files.

### Plugin `experimental.push` host domain (verified against the no-device gate)

- `ctx.experimental.push.hook("send", cb)` subscriptions are captured
  (name only crosses to Rust; callbacks stay behind `callPushHook`).
  `push.send` runs the TS pipeline from Rust so far as the preview
  goes: session lookup (unknown session rejects), the `hasDevices`
  gate from `push.rs` state, notification build (title falls back to
  the session title or `OpenCode`), the registered `send` hooks in
  registration order (each may mutate title/body/attention/data;
  `skip: true` stops), then stops — the preview has no phone sender
  (no encrypted fan-out to device callbacks) at that slice; see the
  real sender entry below for the later delivery implementation.
  `push.clear` was an accepted no-op for the same reason then.
- Evidence: `--plugin-push` byte-identical (plugin subscribes, sends
  and clears from a command, records the flow; the command 204s with
  the same fact in both). The probe cannot observe device delivery
  (none registered in either), so the hook pipeline past the gate is
  verified only on the Rust side by construction, like the aisdk
  frequency note.
- Two wiring bugs found and fixed while proving it: the ctx `experimental`
  object had duplicate keys (JS keeps the last; push was shadowed by
  artifact) and the host-object `push` entry initially didn't land.
- Neighbors identical: `--plugin-artifact-domain`, `--plugin-aisdk`,
  `--plugin-websearch`, `--plugin-exec`, `--artifacts`,
  `--session-command`. Gates: fmt clean, tests 161+10, drift clean;
  clippy shows no new warnings in the touched code.

### Plugin `credential.activate` host function (verified)

- `ctx.credential.activate({credentialID})` runs the same core as
  the HTTP `POST /api/credential/:id/activate` route: the store's
  transactional `credential_activate` switch plus
  `credential.switched` publish on the bus. Unknown ids (and empty
  ids) are a silent no-op, exactly like TS `Credential.activate`,
  which returns without publishing when the row is missing or already
  active. The host function goes through `run_deep` (own runtime),
  like the other deep host effects, so it is safe from inside the VM
  driver.
- Evidence: `--plugin-credential` byte-identical (two credentials
  created over HTTP, the inactive one activated from a plugin command,
  verified active afterwards in both; the unknown-id call in the same
  command is a no-op in both). Neighbors identical:
  `--credential-group`, `--plugin-push`, `--plugin-artifact-domain`,
  `--plugin-aisdk`, `--plugin-exec`, `--session-command`. Gates: fmt
  clean, tests 161+10, drift clean; clippy shows only the known
  pre-existing warnings in `pluginexec.rs`.

### Plugin `experimental.automation` host domain (verified; error text diverges)

- `ctx.experimental.automation.create/list/delete` run the same cores
  as the HTTP routes (extracted without behavior change:
  `automation::create_for_host`/`list_for_host`/`remove_for_host` over
  the typed `create_typed` core) via `run_deep`. Create validations
  (name, trigger durations and floors, prompt target, code-action
  authorization under `Permission.Unattended`) reject with the route's
  message, matching TS `Automation.InvalidError` shape only loosely:
  observed divergence — TS rejects an empty name with its schema-decode
  text (`Expected a value wit…`), the preview with
  `Name must not be empty`. The probe asserts the common observable
  (invalid create rejected in both, valid create/list/delete round-trip
  and HTTP-empty afterwards) instead of the exact text.
- Evidence: `--plugin-automation` byte-identical on the common facts.
  Neighbors identical: `--automation-group`, `--plugin-credential`,
  `--plugin-push`, `--plugin-artifact-domain`, `--plugin-exec`,
  `--session-command`. Gates: fmt clean, tests 161+10, drift clean;
  clippy shows only pre-existing warnings.

### Plugin `experimental.terminal.read` host function (verified; error text diverges)

- `ctx.experimental.terminal.read({sessionID, lines?})` runs the same
  typed core as the HTTP `terminal/read` route (extracted without
  behavior change as `pty::persistent_read_typed`): the session's
  current-terminal render (`ReadResult` shape), or `null` when no
  terminal is current. The host validates `lines` like the TS service
  (integer 1..=65535) before the lookup; the HTTP route keeps its
  prior behavior (protocol-level validation lives in TS's framework,
  and the preview route ignores out-of-range values as before).
- Observed divergence (same family as automation): TS rejects
  `lines: 0` through the plugin host adapter with its schema text
  (`Expected a value greater than 0…`), while the preview rejects with
  the TS service's own message (`lines must be an integer between 1
  and 65535`). The probe asserts the common observable (read is null
  without a current terminal in both; invalid lines rejected in both;
  HTTP read agrees null).
- Evidence: `--plugin-terminal` byte-identical on the common facts.
  Neighbors identical: `--persistent-pty`, `--pty-ws`, `--pty-group`,
  `--plugin-automation`, `--plugin-credential`, `--plugin-exec`,
  `--session-command`. Gates: fmt clean, tests 161+10, drift clean;
  clippy shows only pre-existing warnings in the touched files.

### Plugin `experimental.generate` host domain (verified; warm→deep client-pool stall found)

- `ctx.experimental.generate.{text,image,decisions,transcription}`
  run the same typed cores as the HTTP routes (extracted without
  behavior change in `generate.rs`: `image_typed`/`transcription_typed`/
  `decisions_typed` + `*_for_host` wrappers, and
  `runner::generate_text` for text, returning `{ text }` like TS).
  Stateless resolution mirrors the routes: global-config root for
  catalog checks, model-not-found / unsupported-model / provider
  errors surface as host rejections with the route's message.
- Finding (diagnosed to the marker level, then markers removed): if a
  normal HTTP drain (warm prompt) runs first, the first stateless
  generation from inside the VM (own `spawn_blocking` runtime) stalls
  forever awaiting response headers — `execute_stream` never returns,
  although the same shared reqwest client works on the main runtime.
  Without the prior drain, the same call completes. Recorded then as
  an open infrastructure bug; fixed for the paths below.
- Evidence: `--plugin-generate` byte-identical (text generates through
  the host; image/transcription/decisions reject with the catalog
  messages for the chat fixture model, caught in both). Neighbors
  identical: `--generate-text`, `--generate-execute`, `--generate-media`,
  `--session-generate`, `--plugin-session-gmc`, `--plugin-terminal`,
  `--plugin-automation`, `--plugin-exec`, `--session-command`. Gates:
  fmt clean, tests 161+10, drift clean; clippy shows only pre-existing
  warnings in the touched files.

### Warm→deep shared-client stall: fixed for stateless generate

- Root cause (diagnosed to the marker level in the previous slice):
  the process-wide `reqwest::Client` behind `Client::default_http()`
  binds its connection pool to the tokio runtime that first used it.
  After a normal HTTP drain warmed a pooled connection on the main
  runtime, the first stateless generation from inside the VM (own
  `spawn_blocking` + current-thread runtime via `run_deep`) waited
  forever for response headers on that pooled connection.
- Fix: `ReqwestTransport::fresh_client()` builds a brand-new
  `reqwest::Client` (own pool, same TLS backend) without the shared
  `LazyLock`; `experimental.generate.text` builds a fresh
  `opencode_ai::Client` with it inside the deep runtime (falling back
  to the shared client if the build fails). Image/transcription/
  decisions cores (`*_for_host`) still used the shared client via
  `ai_client()` at that slice — same latent risk then recorded; see
  the extension entry below.
- Evidence: `--plugin-generate` byte-identical WITH the warm prompt
  restored in the recorder (previously timed out in Rust).
  Neighbors identical: `--plugin-session-gmc`, `--session-generate`,
  `--generate-text`, `--plugin-terminal`, `--plugin-automation`,
  `--plugin-exec`, `--session-command`. Gates: fmt clean, tests
  161+10, drift clean.

### Fresh-client fix extended to `session.generate` and media cores

- `fresh_ai_client` helper in `pluginexec.rs` (built inside the deep
  closure, fallback to the shared client) now backs both
  `experimental.generate.text` and `session.generate`.
  `generate.rs::ai_client()` (image/transcription/decisions/video
  cores, used by both the HTTP routes and the host via `*_for_host`)
  builds a client with its own pool via
  `ReqwestTransport::fresh_client()` at each call site, with the
  shared client only as fallback.
- Evidence: `--plugin-session-gmc` byte-identical WITH a warm prompt
  restored in its recorder (the stall scenario for
  `session.generate`); `--plugin-generate` still identical (with its
  own warm). Neighbors identical: `--session-generate`,
  `--generate-text`, `--generate-execute`, `--generate-media`,
  `--plugin-terminal`, `--plugin-automation`, `--plugin-exec`,
  `--session-command`. Gates: fmt clean, tests 161+10, drift clean.

### Real push phone sender delivery (verified; hook dispatch moved in-session)

- `push.rs` now implements the TS `PushSender`: `message()` with the
  2600-byte cut ladder (inlineReply/text/error.message/resources/
  field options/field descriptions), `seal()` (AES-256-GCM, nonce‖ct‖tag,
  AAD `<context>:<device id>`), bell-level targeting with global and
  per-device pause, the `sent` registry written before pushing,
  3 attempts with 1s backoff, 404/410 deregistration, and silent
  `clear` boxes. Session deletion clears that session's notifications
  (`clearSession`), wired in the remove route.
- Bridge change (deadlock found by markers, same constraint as
  websearch/worktree): `experimental.push.send` no longer re-enters
  the plugin session from Rust. The bridge now calls
  `__host.experimental.push.prepare` (session lookup + device gate +
  base event), fires this plugin's `send` hooks in-session, and calls
  `__host.experimental.push.deliver` with the mutated event; only
  title/body/attention/data are honored from it, like TS.
- Evidence: `--plugin-push-send` byte-identical against a local TLS
  receiver fixture (self-signed cert with CA:FALSE end-entity profile,
  trusted via `NODE_EXTRA_CA_CERTS`/`SSL_CERT_FILE`): the phone
  decrypts the mutated title/body and the silent clear box in both.
  Observed volume difference (not hidden): TS delivered 4 boxes in
  the probe window, Rust 2 (TS also notifies from its own turn
  watcher paths) — the probe asserts the first delivery and the
  clear, not the count. Neighbors identical: `--plugin-push`,
  `--push-session`, `--session-remove`, `--plugin-exec`,
  `--session-command`. Gates: fmt clean, tests 161+10, drift clean.

### Real npm reify for registry plugin specs (verified; version reporting diverges)

- `ensure_installed` in `preview/plugin.rs` mirrors TS `Npm.install`
  for registry specs: no-op when a current generation already has the
  package; otherwise fetch the packument from the configured registry
  (`npm_config_registry`/`NPM_CONFIG_REGISTRY`, default
  `registry.npmjs.org`), download the exact/`latest` tarball, unpack
  its `package/` prefix into a `.staging-*` dir, and rename to
  generation `max(now_ms, newest + 1)` under
  `<cache>/npm/<name@spec>/`. Downloads go through opencode-ai's
  public `Transport` with a fresh-client reqwest (the workspace
  `rustls-no-provider` build panics on a bare `reqwest::Client`).
  Dependencies of the package, git specs, `check`/`update`/`follows`/
  `reject`, the file lock (single-process mutex only), and stale
  generation collection were NOT implemented in that slice; the
  npm-surface entry below covers registry dependencies/check/update/
  follows/reject/collect. Wired where TS calls `npm.add`: inventory
  population and `loaded_packages`, only when no current generation
  resolves.
- Divergence observed, not hidden: after a fresh install TS reports
  `source.version: null` in this path (its `metadata()` reads the
  staged manifest's version only when present in the tree edge),
  while the preview reports the installed `package.json` version
  (`"1.2.3"`). The probe records this explicitly (`"divergent"`)
  rather than normalizing silently. The seeded-cache probe
  (`--plugin-npm`) still reports the real version in both.
- Evidence: `--plugin-npm-reify` byte-identical against a local Bun
  registry fixture (packument + tarball, no seeded cache): TS and
  Rust both install, list `package` active, and run the command.
  Neighbors identical: `--plugin-npm`, `--plugin-inventory`,
  `--plugin-ops`, `--plugin-exec`, `--session-command`. Gates: fmt
  clean, tests 161+10, drift clean; clippy shows no new warnings in
  the touched code.

### npm surface completed for registry specs: deps, check/follows/reject, collect

- `ensure_installed` now installs declared `dependencies` (exact
  `name@version` ranges from the unpacked manifest, recursivo con
  profundidad ≤8) into the same staging tree before publishing the
  generation — the TS Arborist layout for a flat install.
- `npm_check` (registry): exact versions never outdated; `latest` and
  ranges compare installed vs registry-resolved (simple caret/tilde/
  comparators/exact subset of semver). `package_info` populates
  `outdated` from it with a process-lifetime cache (TS uses a 24h
  cycle; the preview has no timer — recorded simplification).
  `spec_follows` mirrors TS `parse` follows for registry specs.
  `npm_reject` writes `<newest>.rejected` under the same conditions
  as TS and the inventory re-resolves the previous generation after a
  load failure; `collect_generations` drops generations beyond the
  newest two past the 7d retention and stale `.staging-*` past 1h
  (called after installs; the preview has no background updater).
  `force_reinstall` backs the auto-update when `check` reports
  outdated and the spec follows the remote. Git specs were covered
  by the following entry; full semver ranges and the cross-process
  file lock (in-process mutex only) remain unimplemented — recorded
  limits.
- Evidence: `--plugin-npm-deps` byte-identical against a local
  registry fixture (main package depends on an exact dep; spec
  `@latest` installs main+dep, lists active, command runs).
  Neighbors identical: `--plugin-npm-reify`, `--plugin-npm`,
  `--plugin-inventory`, `--plugin-ops`, `--plugin-exec`,
  `--session-command`. Gates: fmt clean, tests 161+10, drift clean;
  clippy shows no new warnings in the touched code.

### Plugin-provider artifact publishing (verified: create/update/read/delete)

- Artifact create/update/remove/get now resolve the publishing
  provider (requested or selected default; `local` unchanged) and,
  for plugin providers, invoke `destination`/`create`/`update`/
  `read`/`delete` in the owning plugin session via the bridge export
  `callArtifactProvider` — the functions never cross to Rust, only
  data does (publish input with base64 assets, `serverFiles`
  separated by the bundle, receipt round-trip). Support checks use
  the provider's registered capabilities/audiences with the TS
  capable-list message. Destination pinning on update/remove mirrors
  `requireDestination` (including the null-destination read
  confirmation). `get` serves the live read merged over the snapshot
  (public assets replaced, host files kept) and saves it back, with
  `source: "live"`; without a readable provider it serves the
  snapshot. Bytes from `read` cross the bridge as base64.
- `Bundle` now carries `server_files` (previously only derived
  assets/published), which the local path ignores.
- Evidence: `--plugin-artifact-publish` byte-identical (fake provider
  records create/update/read/delete calls; created provider+url,
  updated title, live get and recorded calls all match). Neighbors
  identical: `--artifacts`, `--artifact-updated`,
  `--plugin-artifact-domain`, `--plugin-credential`, `--plugin-exec`,
  `--session-command`. Gates: fmt clean, tests 161+10, drift clean;
  clippy shows only pre-existing warnings.

### npm git spec installs (verified against a local repo fixture)

- `parse_git_spec` mirrors `npm-package-arg` for git forms
  (`git+<url>[#<ref>]`, `git://`, `ssh://`, `github:<owner>/<repo>`,
  `https://…/*.git`): cache key `git-<slug>-<sha256(spec)[..12]>` with
  the TS `gitSlug` sanitization. `ensure_git_installed` clones into
  staging (checkout of the committish when present), renames the
  clone dir to the manifest `name` when it differs from the slug,
  writes a minimal lockfile carrying the HEAD revision in the
  resolved URL (where TS reads it back), installs exact declared
  dependencies into the same staging tree, and publishes the next
  generation. `resolve_git_package` reads the installed name from
  that lockfile (falling back to a single package dir, then the slug)
  and the revision from it. `npm_check` for git compares the
  installed revision with `git ls-remote` (pinned commits are never
  outdated). GitHub shorthand expands to `https://github.com/…git`;
  SSH auth, semver ranges on git specs (`git+…#semver:`), and
  cross-process locking remain unimplemented — recorded limits.
- Evidence: `--plugin-npm-git` byte-identical against a local
  `git+file://` repo fixture (spec `#main` clones, lists active
  under its manifest name, command runs). Neighbors identical:
  `--plugin-npm-deps`, `--plugin-npm-reify`, `--plugin-npm`,
  `--plugin-inventory`, `--plugin-ops`, `--plugin-exec`,
  `--session-command`. Gates: fmt clean, tests 161+10, drift clean;
  clippy shows no new warnings in the touched code.

### Plugin `aisdk` `language` hook firing (verified; frequency diverges like `sdk`)

- `fire_aisdk_sdk_hooks` now also fires `language` hooks after `sdk`
  hooks at both model-construction points (session drain and
  transient generate), with the TS event shape
  (`model`/`options`/`sdk`/`language`). The Rust client has no
  swappable language object, so `sdk`/`language` cross as `null` and
  hook mutations (including `options`) are observed but not
  re-applied — same recorded limit as the `sdk` hook. The bridge
  already routed both names through `callAISDKHook` with the
  providerID filter applied bridge-side.
- Observed divergence (same family as the `sdk` hook): TS builds and
  caches the language model once per provider/settings key, and in
  this harness its construction precedes the local plugin's
  subscription, so the stored event is absent (`providerSeen:false`
  in the first probe run); the preview fires per drain/generate and
  stored it (`true`). The permanent probe fact is the common
  observable (the command runs and its synthetic arrives in both).
- Evidence: `--plugin-aisdk-language` byte-identical on the common
  fact. Neighbors identical: `--plugin-aisdk`, `--plugin-exec`,
  `--plugin-generate`, `--session-generate`, `--session-command`.
  Gates: fmt clean, tests 161+10, drift clean; clippy shows no new
  warnings in the touched code.

### npm git `#semver:` ranges (verified; caret-on-0.x bug found and fixed)

- `parse_git_spec` now understands the `npm-package-arg` fragment
  grammar for git specs: `::`-separated parts, `semver:<range>`
  (URL-decoded) mutually exclusive with a plain committish, `path:`
  parts ignored (subdir installs remain out of scope). A git target
  `follows` iff it carries a range (TS `parse`); `mutable` is false
  only for a pinned full commit without a range.
- Range resolution follows `@npmcli/git` `lines-to-revs` + pacote:
  `git ls-remote <url>` (all refs), annotated tags peeled via `^{}`,
  versions extracted from trailing loose-semver tag names, highest
  satisfying tag's peeled commit selected. The preview's simple
  semver subset gained the correct npm caret semantics for 0.x
  (`^0.2.3` := `>=0.2.3 <0.3.0`; `^0.0.3` := exactly `0.0.3`) — the
  first probe run proved the previous major-only caret wrong against
  TS (TS resolved `^0.1.0` to 0.1.0, preview to 0.2.0); both now
  resolve identically. `npm_check_git` compares the installed
  revision against the range-resolved commit; `package_info`
  auto-updates git range specs through the same follows path as
  registry specs.
- Evidence: `--plugin-npm-git-semver` byte-identical against a local
  repo fixture with tags v0.1.0/v0.2.0/v1.0.0 (spec `#semver:^0.1.0`
  installs the 0.1.0 commit in both; the outcome records
  `resolved010:true`). Neighbors identical: `--plugin-npm-git`,
  `--plugin-npm-deps`, `--plugin-npm-reify`, `--plugin-npm`,
  `--plugin-inventory`, `--plugin-ops`, `--plugin-exec`,
  `--session-command`. Gates: fmt clean, tests 161+10, drift clean;
  clippy shows no new warnings in the touched code.

### VT edit operations, scroll region and cursor save/restore (verified)

- The preview VT renderer (`pty.rs::render_inner`) now handles the
  editing/scroll subset real terminal programs emit: IL/DL (insert/
  delete lines within the scroll region), ICH/DCH/ECH (insert/delete/
  erase chars), SU/SD (scroll up/down the region), DECSTBM scroll
  regions respected by LF, IND/NEL and wrap-around, REP (repeat last
  printed char), HPR/VPR, and DEC save/restore cursor (both
  `ESC[s`/`ESC[u` and `ESC7`/`ESC8`, attrs included). One divergence
  was isolated by splitting SU and RI into separate fixture phases:
  RI above the region top margin is a no-op in the daemon (the
  preview previously scrolled whenever `y <= scroll_top`); fixed to
  scroll only exactly at the margin, after which the phased probe is
  byte-identical in both.
- Evidence: `--pty-vt-edit` byte-identical (IL at line 2, DL at
  line 3, ICH/DCH on line 1, DECSTBM 2;4 with IND inside it,
  save/restore, REP, SU and RI each observed phase-by-phase against
  TS). Neighbors identical: `--pty-vt`, `--pty-color`,
  `--pty-snapshot`, `--pty-attach`, `--pty-ws`, `--pty-group`,
  `--persistent-pty`, `--plugin-terminal`. Gates: fmt clean, tests
  161+10, drift clean; clippy shows no new warnings in the touched
  code (the unused full-screen scroll macro was removed).

### Non-Unix `serve` compiles and runs (verified via Windows GNU cross-check + Wine)

- The `unix` gate on the preview server is gone: `mod preview`, the real
  `ServeArgs`, and its parser arm are gated only by the
  `native-stdio-preview` feature, and `rusqlite` is an unconditional
  (bundled) dependency. The three unconditional-Unix sites are ported:
  `location::readable` (metadata fallback off Unix), `O_NONBLOCK` in
  `cached_identity` (Unix-only `custom_flags`), `os_description`
  (Windows_NT/`PROCESSOR_ARCHITECTURE` branch off Unix) and
  `hostname()` (`COMPUTERNAME` on Windows); the session-store private
  dir/file helpers (`create_private_dir`/`create_private_file`/
  `private_mode_ok`) behave unix-identically and degrade to plain
  create/metadata checks elsewhere. The `serve --service` path reuses
  the same ports (signal handling already had a Windows branch).
- Evidence: `cargo check` and a full `cargo build` for
  `x86_64-pc-windows-gnu` (pinned toolchain 1.99.1, MinGW gcc, release
  `opentui.dll/.lib` via `OPENTUI_LIB_DIR`) exit 0; the resulting
  `opencode-native.exe` under Wine announced
  `{"url":"http://127.0.0.1:<port>"}` on `serve --stdio --port 0`,
  rejected unauthenticated requests with the TS-shaped
  `UnauthorizedError` 401, and with `OPENCODE_PASSWORD` set answered
  an authenticated `/api/location` with the preview's own JSON domain
  error (`LocationNotFoundError` for the Wine `Z:` path), i.e. the
  Rust server logic runs end-to-end off Unix. Linux neighbors
  identical: `--startup` (excluding `poll` rows), `--session-view-env`.
  Gates: build ok, fmt clean, tests 161+10, drift clean; the one new
  clippy warning from this slice (unused `PermissionsExt` import) was
  removed.
- Remaining non-Unix depth (not claimed): real-Windows interactive
  behavior (PTY/ConPTY, shell spawning, signals on a native console),
  the MSVC target's C toolchain on a Windows host, and aarch64. The
  GNU cross-build leaves 5.5G of target artifacts that were deleted
  after probing; only the source changes remain.

### Exact host validation texts for automation/terminal (verified)

- The plugin-host adapters in TS validate request bodies with their
  endpoint schemas before the service runs (`adaptApiMethod` decode),
  so the preview host now rejects with the schema texts instead of
  its service messages: `experimental.automation.create` with an
  empty/missing `name` (`Automation.Request.name` isMinLength(1))
  rejects `Expected a value with a length of at least 1\n  at
  ["name"]`, and `experimental.terminal.read` with `lines <= 0`
  (`PersistentPty.ReadLines` = PositiveInt) rejects `Expected a
  value greater than 0\n  at ["lines"]` (and `... less than or equal
  to 65535 ...` above the cap). The HTTP routes are unchanged (they
  keep the service messages / framework payload errors, as TS).
  Texts were first reproduced with the repo's own Effect schemas,
  then captured from the live TS recorders (the plugin's caught
  error message now recorded verbatim in both probes).
- Evidence: `--plugin-automation` and `--plugin-terminal`
  byte-identical including the exact `invalidText` field. Neighbors
  identical: `--automation-group`, `--persistent-pty`, `--pty-ws`,
  `--pty-group`, `--plugin-exec`, `--session-command`. Gates: fmt
  clean, tests 161+10, drift clean; the one new clippy warning from
  this slice (`unnecessary_map_or`) was fixed.

### npm fresh-install `source.version` divergence closed (verified)

- After a fresh registry install the inventory now reports
  `source.version: null` like TS, and the real version on later
  resolves. Root cause confirmed in TS: `Npm.add` returns the staged
  `metadata()` (read before the tree edge carries a version), so
  `PluginModule.source(target, installed.version)` omits it for the
  installing pass; the next `resolve` reads the published manifest
  and reports it. The preview applies the same rule in
  `inventory()`: a spec that did not resolve before
  `ensure_installed` in this pass reports no version; pre-existing
  generations keep theirs. The harness `divergent` marker is gone —
  the row records the real `source.version` in both modes.
- Evidence: `--plugin-npm-reify` byte-identical with the real
  `version: null` (was the harness's only `divergent` marker).
  Neighbors identical: `--plugin-npm` (seeded cache still reports the
  real version), `--plugin-npm-deps`, `--plugin-npm-git`,
  `--plugin-inventory`, `--plugin-ops`, `--plugin-updated`. Gates:
  fmt clean, tests 161+10, drift clean; clippy shows no new warnings
  in the touched range.

### Artifact providers HTTP exposure aligned (verified)

- `GET /api/experimental/artifacts/providers` now lists only
  activations already run in this process. Root cause confirmed in
  TS: `Artifact` is location-scoped (`makeLocationNode`); the HTTP
  handler serves the `Artifact.Service` of the resolved location's
  own instance, whose state starts with only `local`. The plugin's
  `experimental.artifact.transform` registers in the instance that
  hosts the plugin session, so a cold read of `/providers` (before
  any prompt activates the plugin at that location) returns
  `["local"]` there even though the plugin exists on disk. The
  preview previously forced activation through `loaded_locals` just
  to list, surfacing `fixture-fake` on the cold read. Now the list
  reads cache-only (`loaded_locals_cached` /
  `load_local_peek` / `artifact_providers_for_root_cached`); the
  publish/update/remove resolution path still loads on demand, so
  plugin-provider publishing is unchanged.
- Evidence: `--plugin-artifact-domain` byte-identical with the real
  cold-read list (`["local"]` in both; was TS `["local"]` vs Rust
  `["local","fixture-fake"]`). Neighbors identical:
  `--plugin-artifact-publish` (publishing through the fake provider
  still resolves after activation), `--artifacts`,
  `--artifact-updated`, `--plugin-credential`, `--plugin-exec`,
  `--session-command`. Gates: fmt clean, tests 161+10, drift clean;
  clippy shows no new warnings in the touched ranges.

### `aisdk` hook frequency and storage absence aligned (verified)

- `sdk`/`language` hooks fire at most once per construction key per
  process, claimed on the first model construction even with no
  subscriber yet, and only to plugins already activated before that
  construction (cache-only read, like the artifact-providers cold
  read). Root cause confirmed in TS: `AISDK.language` caches the
  built sdk/language by key (sdk: provider+package+settings+
  headers+body; language adds id/modelID/limit) and cache hits
  return without re-running hooks; in this harness the first
  construction precedes the local plugin's activation, so the
  stored event is absent there (`undefined`) while the preview
  fired after subscribing. The remaining `null` vs `undefined`
  mismatch was the storage bridge: TS `storage.get` returns
  `Json | undefined` in both APIs, so a missing key now crosses to
  Rust as `Undefined`. Hook mutations of `options`/`sdk`/
  `language` remain observed-but-not-re-applied (no swappable
  objects in the Rust client — recorded limit, unchanged).
- Evidence: `--plugin-aisdk` and `--plugin-aisdk-language`
  byte-identical including the exact `seen: "undefined"` (was TS
  `undefined` vs Rust the fired event, then vs `null`). Neighbors
  identical: `--plugin-exec`, `--plugin-command`, `--plugin-push`,
  `--plugin-automation`, `--plugin-terminal`, `--plugin-generate`,
  `--session-command`. Gates: fmt clean, tests 161+10, drift clean;
  clippy shows only the pre-existing warning on the untouched
  present-value branch.

### `aisdk` hook mutation reflection aligned (verified)

- The bridge `callAISDKHook` in the preview now reflects only what
  TS reflects: the `sdk` hook writes back `payload.sdk` and the
  `language` hook writes back `payload.language`. Root cause
  confirmed in TS `plugin/host.ts`: the adapter wraps the plugin
  callback as `Reflect.apply(callback, undefined, [output])` and
  taps back only `event.sdk = output.sdk` (sdk hook) or
  `event.language = output.language` (language hook); mutations to
  `output.model` / `output.package` / `output.options` are dropped
  (the shared `options` object is still the same reference the
  service built, but reassignment is not reflected). The preview
  bridge previously reflected `options` instead, letting a
  subscriber's reassignment leak to later callbacks — now removed.
  Reassigning `sdk`/`language` objects still cannot be re-applied
  in the Rust client (no swappable objects; recorded limit,
  unchanged), but the chain-visible reflection now matches.
- Evidence: both recorders carry chained mutating callbacks (first
  mutates `options`/`package`/`model`/`sdk`/`language`, second
  records what it sees); the harness construction still precedes
  subscription on both servers, so both report the exact
  `seen: "undefined"` — `--plugin-aisdk` and
  `--plugin-aisdk-language` byte-identical after the bridge change.
  Neighbors identical: `--plugin-exec`, `--plugin-command`,
  `--plugin-push`, `--plugin-automation`, `--plugin-terminal`,
  `--plugin-generate`, `--session-command`. Gates: fmt clean,
  tests 161+10, drift clean; clippy shows no new warnings in the
  touched range (one transient build failure from an unescaped
  quote in the JS bridge string was caught by the compiler, fixed,
  and reverified with a fresh binary).

### npm cross-process install lock (verified)

- `ensure_installed_inner` (generation-publishing branch only) and
  `npm_reject` now hold the cross-process lock TS holds:
  `npm-install:<cache-dir>` on `Paths.locks()`, via the existing
  compatible primitive `opencode_local::lock::acquire` (atomic
  mkdir, `meta.json`+`heartbeat`, breaker stale recovery, stale
  60s, timeout 5min — the TS `EffectFlock` defaults). Acquired off
  the async runtime via `spawn_blocking`, held across the whole
  install/reject, released on drop. Dependency installs into a
  caller's staging tree (`install_into`) deliberately do not
  re-acquire: TS holds one flock per top-level `install`, and the
  recursive deps share the parent's staging under that hold, so
  locking them would self-deadlock. The already-installed fast path
  re-checks inside the lock, mirroring TS's in-lock `current()`
  check. Git installs publish through the same inner entry for
  registry specs; `ensure_git_installed` carries no separate lock
  here (recorded scope: the lock covers the registry install and
  reject paths TS flocks; git clone staging already uses unique
  staging dirs).
- Evidence: `--plugin-npm-reify`, `--plugin-npm-deps`,
  `--plugin-npm-git`, `--plugin-npm`, `--plugin-npm-git-semver`,
  `--plugin-inventory`, `--plugin-ops`, `--plugin-updated`
  byte-identical. Cross-process probe (two Rust servers, same HOME,
  local registry fixture with a slowed packument): both list
  `fixture-lock-pkg@2.0.0:active`, exactly **one** generation is
  published and the packument is fetched **once** — the contender
  waits on the flock and finds the install complete. Gates: fmt
  clean, tests 161+10, drift clean; clippy shows no new warnings
  in the touched ranges.

### npm git install lock (verified)

- `ensure_git_installed` now holds the same cross-process lock as
  the registry path: `npm-install:<cache-dir>` on `Paths.locks()`
  via `opencode_local::lock::acquire`, held for the whole clone +
  publish when this call publishes its own generation (deps into a
  caller's staging tree skip it, exactly like registry deps), with
  the already-installed re-check inside the lock. Root cause
  confirmed in TS: a single `Npm.install` acquires
  `flock.acquire("npm-install:${dir}")` before `current()` for
  registry and git specs alike — the preview's git branch delegated
  around its registry lock, so two processes could clone/publish
  the same git spec concurrently. The previous entry's recorded
  scope (“git clone staging already uses unique staging dirs”) is
  superseded: uniqueness prevented corruption but not duplicate
  generations.
- Evidence: `--plugin-npm-git` and `--plugin-npm-git-semver`
  byte-identical, plus registry neighbors unchanged
  (`--plugin-npm-reify`, `--plugin-npm-deps`, `--plugin-npm`).
  Cross-process probe (two Rust servers, same HOME, local
  `git+file://` spec `#main`): both list the plugin `active`, with
  exactly one cache key and one generation published. One
  `--plugin-updated` run differed on a boot-timing count row; two
  isolated reruns are byte-identical on both servers (timing flake,
  not this change). Gates: fmt clean, tests 161+10, drift clean;
  clippy shows no new warnings in the touched ranges.

### Full npm semver ranges (verified against installed `semver` 7.x)

- `satisfies_range` now implements the full npm range grammar the
  preview resolves through: `||` unions, space-separated
  intersections, hyphen ranges `a - b` (partial endpoints widen),
  x-ranges and partials (`1`, `1.2`, `1.x`, `1.2.x`, `~1`, `^1.x`),
  `*`/empty, and the prerelease gate (a prerelease candidate only
  satisfies a set whose comparators mention a prerelease; relational
  bounds sort a prerelease below its release, e.g.
  `>=2.1.0-alpha <2.1.0` admits `2.1.0-alpha`). Semantics were fixed
  by executing the repo's installed `semver` (`validRange` /
  `satisfies` / `maxSatisfying` over a 13-version battery) before
  coding, then encoded as a unit test with those exact expected
  sets. `highest_satisfying` now threads each published version's
  prerelease flag and returns the exact published string; git
  `#semver:` resolution shares the same predicate over canonical
  triples. The candidate tuple remains `(major, minor, patch)` —
  prerelease *ordering* within a tuple (alpha < alpha.1 < …) is not
  modelled (recorded limit, unchanged for registry max-selection
  among same-tuple prereleases).
- Evidence: new `semver_tests::full_range_grammar_matches_npm_semver`
  passes (20 ranges over the captured battery). Neighbors identical:
  `--plugin-npm-git-semver`, `--plugin-npm-reify`,
  `--plugin-npm-deps`, `--plugin-npm-git`, `--plugin-npm`,
  `--plugin-inventory`, `--plugin-ops`. Gates: fmt clean, tests
  162+10 (one new), drift clean; clippy shows no new warnings in
  the touched ranges (the unused comparator wrapper from the first
  cut was removed).

### `vcs.base` cold-boot window re-verified (dispositioned, not faked)

- Re-ran the cold sequence against both servers this session:
  TS (recorded reference + fresh harness run) answers `base` cold
  as `null` and resolves `{name:"main", source:"default"}` after
  the location boots; the preview's synchronous boot (`mark_booted`
  on the first location/status read) resolves one request earlier
  on the immediate `status → base` sequence. Root cause confirmed
  in TS source: the git provider registers via `ctx.vcs.transform`
  when the location's plugin graph boots (`plugin/vcs/git.ts`,
  `Vcs.state` starts with an empty provider map), and `selected()`
  reads that registry synchronously — the one-read lag is the
  async boot of the location graph (`State.reconcile`/`notify`
  fork), with no synchronous signal a Rust port could mirror
  without per-request counters/delays (explicitly not faked in
  prior slices). The gate is shared: skills cold-404 and the
  plugin host's `vcs.base` cold-null use the same `is_booted`, so
  a two-phase hack here would diverge those neighbors instead.
- Evidence: `--vcs-diff` byte-identical in both directions this
  run (the recorder's warm sequence: one `status` read, then
  `base`); cold probe on Rust: `base_cold=null`, `status_1`
  resolves rows, `base_after1` resolves `main/default`. The
  recorded one-step window remains dispositioned as above; no
  code change in this entry.

### Machine invite `reach` preserves iroh entries (verified)

- Machine `add` no longer forces every `reach` entry to `url`:
  entries with `type: "iroh"` are kept as
  `MachineInviteReachItem::Iroh` with their `relays` (empty when
  absent), in both the invite response and the encoded join string
  (`reach_value` already serialized that shape; the loss was in
  `add`'s input mapping, which dropped `type`/`relays` and emitted
  an empty url). Scope is deliberate and recorded: this is the
  wire-preservation step only. TS appends `{type:"iroh"}` itself
  when its `@number0/iroh` endpoint binds (`handlers/machine.ts`
  `bound`); the preview has no QUIC endpoint (no iroh crate in the
  Rust graph, none cached locally), so it does not synthesize the
  entry — it now stops destroying one that arrives. Serving links
  over Iroh remains open.
- Evidence: direct probe against the Rust binary — `POST
  /api/experimental/machine` with `[url, iroh+relays, iroh]` returns
  all three entries verbatim, and the decoded join wire carries the
  same three. `--machine-link-handshake` byte-identical vs TS.
  Neighbors identical: `--machine-link`, `--machine-mux`,
  `--machine-file`, `--machine-file-ticket`,
  `--machine-update-rpc`, `--machine-push`. Gates: fmt clean, tests
  162+10, drift clean; the one new clippy warning from this slice
  (`tag::Iroh::default()`) was fixed and reverified.

### Real Iroh endpoint serving machine links (verified E2E)

- The preview binds a real Iroh QUIC endpoint with the home seed
  (endpoint id = every join string's `home` key), ALPN
  `opencode-link/1`, and serves each incoming bidirectional stream
  through the same Noise_XX responder + hello gate + mux/drain the
  WebSocket route uses, via a new message carrier abstraction
  (`LinkCarrier` with split read/write halves; WS implementation
  unchanged in behavior, QUIC implementation = 2-byte BE length
  framing with TS-style reassembly). Listener limits mirror TS
  (32 concurrent handshakes, 10 s accept/handshake deadlines);
  refusal is a bare close like TS. The bind is gated by the same
  `machines` flag read, and a bind failure leaves WS-only service.
  Recorded scope: the preview binds `presets::Minimal` (direct UDP,
  no relays/pkarr by default) — TS production binds n0's public
  relays via `applyN0()` so workers can resolve the endpoint id
  without an address; here reachability by id alone needs the
  loopback/test bind (`OPENCODE_IROH_LOOPBACK=1`, mirroring TS
  `Testing.offline`) or a relay path, both future slices. The
  live `connection` description now comes from the carrier
  (`{type:"iroh", route:{path, rtt}}` from `Connection.paths()`,
  selected-or-direct-then-RTT like TS; websocket otherwise).
- Evidence: disposable QUIC dialer (same `noise.rs` XX initiator,
  Ed25519 worker identity seed 7 as in the harness) against the
  real Rust server in an isolated HOME: home proof verifies,
  welcome `gpu`, framed hello protocol 4 accepted, and
  `GET /api/experimental/machine` reports the machine `online`
  with `connection:{type:"iroh", route:{path:"direct", rtt}}`
  (RTT varies per run). Neighbors identical: `--machine-link`,
  `--machine-link-handshake`, `--machine-mux`, `--machine-file`,
  `--machine-file-ticket`, `--machine-update-rpc`,
  `--machine-push`. Gates: fmt clean, tests 162+10, drift clean;
  clippy shows no new warnings in the touched ranges (one
  transient drain regression during the carrier refactor —
  writer-task ownership — was caught by the handshake probe,
  fixed, and reverified byte-identical).

### Iroh relay/pkarr reachability by configuration (verified)

- The endpoint bind now follows `experimental.machine_relays` from
  the global config (last defining document, same source as the
  `machines` flag): unset -> `presets::N0` (n0 public relays +
  pkarr/DNS lookup, so a worker can resolve the endpoint id from
  the join's `home` key alone); `false`/empty -> `N0DisableRelay`
  (direct UDP only, lookup still on); a list -> N0 with
  `RelayMode::custom` over exactly those URLs (unparsable entries
  dropped; none left -> no custom relays recorded). The loopback
  test bind (`OPENCODE_IROH_LOOPBACK=1`, TS `Testing.offline`)
  stays Minimal. Machine `add` now mirrors TS exactly: it waits
  for the shared bind (bounded) and appends `{type:"iroh"}` (with
  `relays` only for a custom bind) after the payload URLs, only
  when the bind succeeded; the eager spawn at serve start remains
  (TS binds lazily on first need / at boot with known machines —
  the observable difference is only bind timing, and the bind is
  idempotent per process here). Recorded scope: resolving a
  production endpoint id through n0's public relays/pkarr needs
  outbound network to `iroh.link`, which this environment does
  not exercise end-to-end (the dialer resolves via the announced
  loopback addr under the test bind); the preset/config wiring is
  the same code path TS's `applyN0()`/`customFromUrls` take.
- Evidence: config probe against the real binary — loopback,
  default (unset), `false`, and custom `["https://relay.example.com"]`
  each return HTTP 200 with `reach` `[url, iroh]` (custom carrying
  its `relays`); the first default run exposed the bind race
  (no iroh entry) which the bounded wait in `add` fixed, after
  which all four scenarios match. E2E QUIC (disposable dialer,
  loopback bind): welcome `gpu`, hello p4, `online` with
  `connection:{type:"iroh", route:{path:"direct", rtt}}`.
  Neighbors identical: `--machine-link`, `--machine-link-handshake`,
  `--machine-mux`, `--machine-file`, `--machine-file-ticket`,
  `--machine-update-rpc`, `--machine-push`. Gates: fmt clean,
  tests 162+10, drift clean; clippy shows no new warnings in the
  touched ranges.

### Iroh reachability by endpoint id through a relay (verified locally)

- The bind now follows `experimental.machine_relays` end to end:
  unset -> `presets::N0` (n0 public relays + pkarr/DNS lookup);
  `false`/empty -> `N0DisableRelay` (direct only, lookup still
  on); a list -> N0 with `RelayMode::custom` over exactly those
  URLs (unparsable entries dropped). Machine `add` waits for the
  shared bind (bounded, like TS yielding the cached effect) and
  appends `{type:"iroh"}` (with `relays` only for a custom bind)
  after the payload URLs, only when the bind succeeded. The
  loopback test bind stays Minimal. Recorded scope: resolving a
  production endpoint id through n0's *public* relays/pkarr
  (`iroh.link`) is not exercised here (no outbound DNS/HTTPS in
  this environment is attested); the same preset/config code path
  TS's `applyN0()`/`customFromUrls` take is proven against a
  local relay fixture instead.
- Evidence: config probe (loopback / unset / `false` / custom)
  returns `reach` `[url, iroh]` in all four (custom carrying its
  relays); the first unset run exposed the bind race, fixed by
  the bounded wait. Local-relay E2E: a disposable relay server
  (`iroh-relay` HTTP fixture) plus the disposable QUIC dialer
  resolving *only* by endpoint id + relay URL (no direct addr)
  completes Noise_XX (`home_match=true`), welcome `gpu`, hello
  p4, and `online` with `connection:{type:"iroh",
  route:{path:"direct", rtt}}`. Neighbors identical:
  `--machine-link`, `--machine-link-handshake`, `--machine-mux`,
  `--machine-file`, `--machine-file-ticket`,
  `--machine-update-rpc`, `--machine-push`. Gates: fmt clean,
  tests 162+10, drift clean; clippy shows no new warnings in
  the touched ranges (an `insecure_skip_verify` detour was
  reverted: that constructor is test-only in the relay crate, so
  production custom binds keep standard verification).

### Production iroh resolution by id: attempted, blocked by environment (no code change)

- Attempted the public path this session: the preset binds and
  reaches `online` against n0's public relays (disposable probe:
  `SERVER_ONLINE`), but resolving that endpoint id back fails in
  this environment — the pkarr HTTPS lookup to `dns.iroh.link`
  is connection-refused and the DNS TXT answers are malformed;
  `getent hosts dns.iroh.link` resolves to `127.9.9.9`
  (`walledgardenloopback`) and curl to the pkarr endpoint gets
  no response. That is the sandbox egress policy, not the code:
  the same preset/resolver wiring TS uses (`applyN0()`) is what
  the preview binds, and id-only resolution was proven end to
  end against a local relay fixture in the previous entry.
  No code change in this entry; the public-network E2E remains
  the one unexercised leg and needs an environment with real
  outbound DNS/HTTPS to `iroh.link`.

### Same-tuple prerelease ordering in npm ranges (verified)

- The range predicate now carries the candidate's prerelease
  identifiers everywhere a version string is available (registry
  `highest_satisfying`, git `#semver:` tag resolution, and the
  comparator core), and orders with full semver precedence:
  tuple first; a release outranks every prerelease of its tuple;
  identifiers compare numerically when both numeric (numeric <
  alphanumeric), lexically otherwise; a prefix list sorts first.
  `maxSatisfying` within a tuple now picks `2.1.0-rc.1` over
  `2.1.0-beta.11`, matching npm `semver`.
- The prerelease gate now matches npm-semver `testSet` exactly:
  a prerelease candidate satisfies a set only when some comparator
  in the set carries a prerelease on the candidate's exact tuple
  (caret/tilde expanded the JS way, `-0` upper bounds included),
  instead of the previous set-wide "mentions a dash" rule — so
  `<2.1.0-beta` no longer admits `1.0.0-*` prereleases.
- Evidence: `semver_tests` passes both batteries (the original
  full-grammar set plus `same_tuple_prerelease_ordering_matches_
  npm_semver`, with satisfying sets captured from the installed
  `semver` 7.x). Neighbors byte-identical: `--plugin-npm`,
  `--plugin-npm-reify`, `--plugin-npm-deps`, `--plugin-npm-git`,
  `--plugin-npm-git-semver`, `--plugin-ops`, `--plugin-inventory`.
  Gates: build ok, `cargo fmt --check` clean, tests 163+10,
  drift clean; clippy shows no new warnings in the touched
  ranges (unused comparator parameter dropped, tuple types
  factored into a `VersionKey` alias).

### `aisdk` hook gating aligned to TS (verified)

- TS fires `sdk`/`language` hooks only inside `AISDK.language()`,
  which returns `InitError` unless `Provider.isAISDK(package)`
  (an `aisdk:` package); native catalog packages build through
  `loadCatalogPackage` + `module.model(...)` and never run them.
  The preview previously fired the (notification-only) hooks at
  every `model_for`, whatever the package. `fire_aisdk_sdk_hooks`
  now returns early unless the configured package starts with
  `aisdk:` — the same gate, before loading any plugin. Since
  `model_for` only builds the native openai-compatible package,
  the observable behavior is unchanged today; the gate keeps
  parity if an `aisdk:` package ever reaches construction.
- Recorded limit (unchanged): full AI-SDK construction (loading
  an `aisdk:` package, building its SDK/language objects, and
  re-applying hook-mutated `sdk`/`language`/`options`) is not
  implemented in the preview — no harness fixture configures an
  `aisdk:` provider, and `model_for` rejects non-native packages
  loudly instead of falling back. Exercising that path needs a
  real installable AI-SDK package fixture.
- Evidence: `--plugin-aisdk` and `--plugin-aisdk-language` remain
  byte-identical (both `seen:"undefined"`, matching TS where the
  native fixture model never enters the AI-SDK path). Gates:
  build ok, `cargo fmt --check` clean, tests 163+10, drift clean;
  clippy shows no new warnings in the touched range.

### Session-title `lastModel` fallback (verified)

- Title selection now matches TS ordering end to end: session
  model -> title-agent model -> the session's latest assistant
  model (`store.lastModel`, via `context_usage_data`) -> global
  fallback. The previous `store_last_model_hint` stub always
  returned `None`, so a session with neither model fell straight
  to the global default. The stub is gone; the last-model read
  happens once per generation, before `select_primary`.
- Evidence: `--session-title` gains a discriminating case — a
  session whose last step ran on `fixture-alt-model` (global
  default is `fixture-model`), model cleared, title regenerated.
  Both implementations generate `Fixture alt generated title`
  with `titleModels:["fixture-alt-model"]`; the whole probe is
  byte-identical. Neighbors identical: `--session-view-env`,
  `--session-stats`, `--context-usage`. Gates: build ok,
  `cargo fmt --check` clean, tests 163+10, drift clean; clippy
  shows no new warnings in the touched range (the remaining
  `match` lint at the rename site is pre-existing).

### Local provider discovery ollama/lmstudio/vllm (verified)

- Port of TS `createLocalProviderPlugin` mechanics into the preview
  (`catalogs/catalog_local.rs`): endpoint from folded
  `providers[id].settings.baseURL` (last document wins per key) or
  the default origin (`http://127.0.0.1:11434`, `:1234`, `:8000`)
  + `/v1`, trailing slashes trimmed; non-http(s)/unparseable ->
  no endpoint, provider absent. Suffix strip per plugin on the
  pathname (ollama `/\/(?:v1|api)$/`, lmstudio `/\/(?:api\/)?v1$/`,
  vllm `/v1$`); `root` = endpoint("").
- Fetch via `ReqwestTransport::fresh_client()` (own pool), 15s
  timeout, `Accept: application/json`, `Authorization: Bearer
  <apiKey>` when the folded config sets one. Cache per root +
  apiKey (TS interval 30s, `Instant`-based) with one lock per
  endpoint. Ollama: `GET /api/tags` -> non-empty `model`, sorted
  case-insensitively -> `POST /api/show` each -> keep only
  `capabilities` incl. `completion`; context = first
  `*.context_length` > 0 in `model_info`. LM Studio: `GET
  /api/v1/models` -> `type` llm|decision && non-empty `key`,
  sorted; context = min loaded-instance context, else
  `max_context_length`. vLLM: `GET /health` then `GET /v1/models`
  -> `owned_by == "vllm"`, sorted.
- Transform (only with >=1 model, after config overlays in
  `providers_for`/`models_for`): provider `name`, `activation`
  enabled, `package=@opencode/ai/providers/openai-compatible`,
  `settings` in TS key order `{apiKey ("" if none), baseURL,
  provider}`; discovered models replace the provider's whole
  model map (bundled-catalog/config models of that provider go
  away), built from `default_model_info` (TS `Info.default`)
  with `name` (non-empty else id), `family`, `capabilities
  {tools ?? false, input ["text"] (+image if vision), output
  ["text"]}`, `limit.context` only when > 0. Decision models get
  `type:"decision"`, package `.../decisions`, output
  `["decision"]`.
- `/api/model` now honors the TS `types` query param
  (`Model.available(types)`: default chat-only, non-chat split
  out; `types` repeated/comma both parse). Decision models stay
  out of the default listing like TS, reachable via
  `?types=decision`.
- Records/limits: `Environment` remoteness (remote locations get
  no default origin in TS) and `/connect` credential connections
  are not modeled — the preview always uses the local origins
  and the config-folded apiKey. Ollama's per-digest show cache is
  not kept (each discovery round re-shows; same hits within a
  round). TS `loaded.connected` integration retention is not
  reproduced (`integration_id` always `None` for discovered
  providers).
- Evidence: `--catalog-local` byte-identical (4 rows: providers
  `[lmstudio, ollama, opencode, vllm]`; models
  `[lmstudio/lm-model-a, ollama/llama3.1:8b, vllm/vllm-model-a]`
  with decision excluded; provider shapes; full model details
  incl. settings order `apiKey,baseURL,provider`, limits
  4096/131072/32768, vllm `tools:false`). The probe reports only
  the final discovery round's ollama hits: TS itself varied
  between runs (`[tags,show,tags,show,show]` vs `[tags,show,show]`,
  background 30s poll vs slow TS boot), so raw hit counts are
  timing, not product behavior. Neighbors: `--catalogs` 14/14
  non-poll rows identical; `--catalog-full`/`--catalog-flags`/
  `--catalog-env` byte-identical to their pre-slice Rust
  references. Gates: build ok,
  `cargo fmt --check` clean, tests 163+10, drift clean; clippy
  no new warnings in touched files.

### catalog-env divergence was TS settlement timing (verified, no product fix)

- Re-investigated the `--catalog-env` diff noted above (free
  `opencode` provider visible in Rust, hidden in TS, with
  `ANTHROPIC_API_KEY=fixture-anthropic-key`): there is **no**
  product divergence. TS registers providers through async
  plugin transforms; `recordCatalogFull.settled` stops polling
  as soon as the provider count is > 0 (`anthropic` alone
  satisfies it), so an early TS read can precede the opencode
  plugin's `activation="enabled"` transform and report only
  `anthropic` (17 models). With a diagnostic run that also
  sampled provider-get/integration-get after settlement, TS
  returned `opencode` present with `activation:"enabled"`,
  `apiKey:"public"` — identical to Rust on `provider list`,
  `model list`, `model default`, `provider unauthorized`, and
  `provider get opencode`. Same disposition as the excluded
  `poll` rows and the `vcs.base` cold-boot window: mirroring
  the lag would need per-request counters, so it is not faked.
- Evidence: two fresh `--catalog-env` runs with the original
  probe both byte-identical on all 4 non-poll rows. Neighbors
  fresh: `--catalogs` 14/14, `--catalog-full` 4/4,
  `--catalog-flags` 4/4 non-poll rows identical. Rust scope
  unchanged this step (harness diagnostic rows added then
  removed; no preview code touched). Side finding, recorded not
  fixed here at the time: `GET /api/integration/opencode`
  returns 200 with `connections: []` in TS but 404
  `IntegrationNotFoundError` in the preview (closed by the next
  entry). Gates: tests 163+10, drift clean, fmt clean.

### Integration catalog builtin (verified)

- `GET /api/integration[/:id]` now returns the full builtin
  catalog instead of an empty list/404 (closes the side finding
  above). Composition mirrors TS: models.dev base `{key, env}`
  per provider with a non-empty environment (same bundled
  snapshot `catalogs.rs` decodes), builtin plugin transforms as
  data (13 provider transforms: opencode device oauth, openai
  chatgpt x3, copilot device, xai device,
  poe/digitalocean/snowflake/gitlab/litellm oauth,
  bedrock/vertex external, claude-agent login, google-ai-plan +
  google rename; websearch keys for
  exa/firecrawl/parallel/tavily/tinyfish; kong/portkey key+env
  with baseURL form gated on env preset), then the config
  provider layer (manual-key for configured providers without
  an integration, name/env overlays last-document-wins).
  Connections project saved credentials (newest first) then
  present env vars.
- Dynamic forms ported from source: AWS profiles (names from
  `AWS_CONFIG_FILE`/`AWS_SHARED_CREDENTIALS_FILE`; bare in
  credentials, `profile X` in config), gcloud projects/locations
  (`CLOUDSDK_CONFIG`/`active_config`/`configurations` + ADC
  `quota_project_id`), litellm preset via env base URL, gitlab
  default via `GITLAB_INSTANCE_URL`.
- Evidence: `--integration-group` byte-identical including a
  complete `integration get opencode` row (343 entries; probe
  settles like catalog probes and sorts the summary by id);
  `--catalog-env` gains env-mode rows (`get opencode` with
  `connections: []`, `get anthropic` with the env connection),
  6/6 non-poll rows identical; `--plugin-integration`
  byte-identical with the host serving the same catalog.
  Neighbors: `--catalogs` 14/14, `--catalog-full`,
  `--catalog-flags`, `--catalog-local` 4/4 each. Gates: build
  ok, fmt clean, tests 163+10, drift clean; clippy no new
  warnings in touched files.
- Limits: list order approximates ICU `localeCompare` with
  `(lowercase, original)` (a few punctuation-adjacent names can
  swap places); preset detection for litellm/kong/portkey
  reads env only, not config `baseURL`; connection `status`
  never populated (TS only sets it from live plugin probes);
  oauth/command attempts are implemented (see the
  oauth/command entry below).

### aisdk: package construction by protocol (verified)

- `aisdk:` models now build in Rust instead of failing with
  "does not support yet". `runner::build_model_for` (drain and
  synthetic steps) fires the executed plugins' `sdk`/`language`
  hooks once per construction key (claimed even without
  subscribers, as before), then constructs the model from the
  original settings by protocol: `@ai-sdk/openai-compatible`
  (and the other chat-shaped specs) -> Chat Completions,
  `@ai-sdk/openai`/`open-responses` -> Responses,
  `@ai-sdk/anthropic` -> Messages, `@ai-sdk/google(-vertex)`
  -> GenerateContent, `@ai-sdk/google-vertex/anthropic` ->
  Vertex Messages (`:streamRawPredict`; earlier mapping to
  GenerateContent was wrong and is corrected),
  `@ai-sdk/amazon-bedrock` -> Converse
  (native `@opencode/ai/providers/amazon-bedrock` likewise),
  `@ai-sdk/alibaba` -> Alibaba Chat (native
  `alibaba`/`alibaba/chat` likewise; placement from
  region/workspaceID/baseURL, bearer apiKey),
  `merge-gateway-ai-sdk-provider`,
  `@aihubmix/ai-sdk-provider` (bare-origin baseURL gains
  `/v1`, verified against the real npm package),
  `@qvac/ai-sdk-provider` and
  `@saladtechnologies-oss/ai-sdk-provider` -> Chat
  Completions (Rust construction verified against local
  mocks; TS-side byte comparison through the harness pending
  — downloads inside the per-run sandbox exceed the 60s
  startup budget, though the same flows against a directly
  spawned TS server completed with paths
  `/v1/ai-sdk/chat/completions` (merge, no stripping) and
  `/v1/chat/completions` (aihubmix/qvac/salad)),
  `venice-ai-sdk-provider` -> Venice Chat (native `venice`
  likewise; baseURL/apiKey from settings onto the Venice
  handle, default Venice base URL when unset),
  via `opencode-ai` providers (features `openai`,
  `anthropic-compatible`, `google`, `google-vertex`,
  `amazon-bedrock`, `alibaba`, `venice` added to the preview
  build).
  Bedrock settings map region/profile/
  bearer apiKey/static SigV4 credentials/`auth` mode/topP/
  baseURL onto the Rust builder. Specs with no Rust protocol
  equivalent fail
  loudly with `Unsupported package aisdk:<spec>` (TS's
  InitError wording) — recorded limit, no fallback. The
  synchronous `model_for` (title/transient) shares the mapping
  without hook firing, and `provider_for` (generate) accepts
  `aisdk:@ai-sdk/openai-compatible` alongside the native
  package.
- Mutation semantics verified against TS source and wire: the
  TS host wraps each callback in an `output` mirror and
  reflects only `sdk`/`language` back (`host.ts:199-228`), and
  the builtin dynamic factory has already consumed the
  original options when user hooks run — so plugin mutations
  of `options`/`package`/`model` do NOT reach the built
  provider. An earlier iteration of this slice re-applied
  `options` mutations and diverged observably (mutated mock
  answered in Rust, base mock in TS); reverted to TS behavior.
  Bridge reflection stays sdk/language-only as previously
  verified.
- Evidence: new `--plugin-aisdk-build` byte-identical —
  fixture package `aisdk:@ai-sdk/openai-compatible` generates
  against a local mock (`hits.base=2`, `Bearer base-key`);
  a second build under a fresh construction key leaves the
  mutating hook's `deltaMutated=0` in both; `aisdk:@ai-sdk/
  openai` (Responses SSE) and `aisdk:@ai-sdk/anthropic`
  (Messages SSE) each construct and answer (`hits=1`,
  `answerOk=true`); `aisdk:@ai-sdk/amazon-bedrock` and the
  native bedrock package answer over a local AWS event-stream
  mock (CRC-framed converse-stream);
  `aisdk:@ai-sdk/google-vertex/anthropic` answers over a local
  `:streamRawPredict` mock (project/location/baseURL from
  settings onto the Vertex builder);
  `aisdk:@ai-sdk/alibaba` answers over the compatible-mode
  chat mock; `aisdk:venice-ai-sdk-provider` over the Venice
  chat mock; `merge-gateway-ai-sdk-provider`,
  `@aihubmix/ai-sdk-provider`, `@qvac/ai-sdk-provider` and
  `@saladtechnologies-oss/ai-sdk-provider` build in Rust and
  answer over local mocks (merge at
  `/v1/ai-sdk/chat/completions` with the baseURL unstripped —
  an earlier strip inference from a single retry observation
  was disproven by direct TS execution and reverted;
  aihubmix/qvac/salad at `/v1/chat/completions`). TS-side
  harness byte comparison was executed with an amplified local
  copy of the harness (startup budget and per-request timeout
  widened outside the repo; the committed harness is unchanged):
  16/20 rows byte-identical. Remaining diffs, all executed:
  merge (TS hits `/v1/chat/completions` 11 times with the fixture
  counter at 0 vs Rust `/v1/ai-sdk/chat/completions` once — the
  real npm package posts to `{base}/chat/completions` unstripped
  (verified executing it), and a directly spawned TS server with
  the same config also posts to `/v1/ai-sdk/chat/completions`
  ×11 and answers; the harness diff is the fixture plugin's
  `sdk` hook mutating `options.baseURL` to the mutated server on
  fresh constructions in TS (the dynamic factory consumes the
  mutated options), which Rust does not apply (see hooks note
  below). Rust passes the configured base unchanged),
  aihubmix (TS never reached the mock in the sandbox:
  `hits=0, paths=[]`; directly spawned TS posts to
  `/v1/chat/completions`, and Rust answers via the `/v1`
  mounting verified against the real package), qvac/salad (same
  route and answer in both; only the fixture hit counter differs
  because TS counted those hits on the mutated-server path).
  Applying `options` mutations in Rust was tried and reverted
  twice; the deterministic seam turned out to be TS's native
  rewrite, not timing: `AISDKNative.rewrite` maps PACKAGES/HOSTS
  specs to native entrypoints at registration, and those never
  enter `AISDK.language` (hooks cannot fire), while
  merge/aihubmix/qvac/salad have no native mapping and stay
  dynamic, where the builtin factory consumes hook-mutated
  `options`. Rust now mirrors that gate
  (`aisdk_rewritten_to_native`): returned `options` apply only
  on first-claim constructions of non-rewritten specs. Result
  (26 rows, amplified TS vs Rust): 24 byte-identical. Remaining
  diffs: merge (same mutated server/path/answer; TS repeats the
  request 11× against the synthetic SSE where Rust's compatible
  client succeeds in 1 — the real merge package also takes 1 hit
  standalone with both bare and full-field chunks) and aihubmix
  (TS sandbox construction never reaches the mock; Rust answers
  via the verified `/v1` mounting). Neighbors
  byte-identical:
  `--plugin-aisdk`, `--plugin-aisdk-language`. Gates: build ok
  (locked), fmt clean, tests 163+10, drift clean; clippy no
  new warnings in touched files; probe re-verified after fmt.
- Transcription constructors (AssemblyAI/Deepgram/Google/OpenAI):
  `transcription_model_for` now dispatches those packages (native
  entrypoint or `aisdk:` spec where one exists) to their Rust
  speech-to-text handles (preview features `assemblyai`/`deepgram`
  enabled alongside the existing `google`/`openai`); ElevenLabs
  unchanged. Verified by execution against local mocks with the
  global-config location present: AssemblyAI completes its queued
  cycle (`/v2/upload` → `/v2/transcript` → poll) and OpenAI/Deepgram
  answer inline (`/audio/transcriptions`, `/v1/listen`), each
  returning the mock transcript. Google completes end-to-end
  against a protocol-faithful Gemini document mock (fake-token
  `audioTranscription` part with word offsets + `finishReason:
  STOP` + usageMetadata): request posts inline audio to
  `:generateContent` with `audioTranscriptionConfig`, response
  text/tokens/native metadata round-trip through
  `generate.transcription`. In a fresh sandbox all rows return
  the shared `ModelNotFoundError` window, like ElevenLabs.
- Seedance video construction (BytePlus/Volcengine): the native
  `@opencode/ai/providers/byteplus/videos` and
  `@opencode/ai/providers/volcengine/videos` packages build via
  `video_model_for` (effective package = model package ?? provider
  package) on the Rust `seedance-video` handles (preview features
  `byteplus`/`volcengine` enabled; `generate.video` create and the
  background poll both route through it — the poll previously
  rebuilt via `provider_for` and hit the generic video path).
  Verified by execution against a local mock with the global-config
  location present: create `POST /contents/generations/tasks`,
  poll `GET /contents/generations/tasks/:id` → `succeeded`, blob
  download, job `completed` with a stored blob, for both handles.
  In a fresh sandbox both rows return the shared
  `ModelNotFoundError` window (listed under `types=video`), like
  ElevenLabs/TypeSafe. TS harness byte comparison for the new rows
  shares the aisdk-build startup-budget limit above.
- ElevenLabs transcription construction: `aisdk:@ai-sdk/elevenlabs`
  and the native `@opencode/ai/providers/elevenlabs` package build via
  `transcription_model_for` (effective package = model package ??
  provider package) on the Rust ElevenLabs handle; the protocol path
  is `/v1/speech-to-text` over a bare-origin base (TS
  `DEFAULT_BASE_URL=https://api.elevenlabs.io`, no `/v1` stripping —
  verified in TS source; the probe fixture baseURL was corrected from
  `.../v1` to the mock origin). Verified by execution in Rust against
  a local mock: both rows return 200 with one hit and the mock
  transcript when the global-config location exists; in a fresh
  sandbox both return the identical 404 `ModelNotFoundError` as TS
  (`--generate-execute` byte-identical confirms the shared
  global-location resolution window; an attempted relaxation of the
  readable-location gate in `catalogs.rs` was reverted after it made
  Rust resolve `media-fixture` models that TS 404s). TS-side harness
  byte comparison for these rows remains pending (per-run sandbox
  downloads exceed the 60s startup budget; direct-spawn TS probes did
  not apply the inline config document in this environment).
- Typesafe decisions construction (parity verified, execution
  not discriminable in TS today): `@ai-sdk/typesafe-ai` maps
  to `decisions` and the native
  `@opencode/ai/providers/typesafe-ai/decisions` package
  builds via `decision_model_for` (effective package =
  model package ?? provider package) on the Rust System One
  provider. Verified by execution: both packages list
  identically under `types=decision` and both return the
  identical 404 `ModelNotFoundError` from
  `generate.decisions` — TS's `resolveDecision` returns
  undefined for these packages in this scenario (media
  resolution never reaches construction), so the Rust
  construction has no TS-executed counterpart to diff against
  yet. The pre-existing openai-compatible decisions path is
  unchanged and byte-identical (`--generate-execute`).
- Limits: npm packages without a Rust protocol equivalent
  (e.g.
  `@ai-sdk/gateway` non-chat routes, `@jerome-benoit/*`,
  `gitlab-ai-provider`) still fail construction loudly with
  `Unsupported package aisdk:gitlab-ai-provider` and never fall
  back to chat-completions. Verified by executing the real
  `gitlab-ai-provider@6.25.1` package: its wire is GraphQL
  (`/api/graphql`, `agenticChat`/`workflowChat`) behind builtin
  `sdk`/`language` hooks, with no `opencode-ai` protocol
  equivalent; Rust executes zero mock hits for the spec (probe
  against a local mock). Mapping it to chat-completions was
  rejected: TS's first route is not `/chat/completions`. A plugin
  replacing `event.sdk`/`event.language` with a JS object has
  no Rust execution path (hooks remain observational for
  object substitution, as recorded before); identity-bearer
  and per-request body merging from `AISDK.language` are only
  approximated via settings/headers at construction.

### Integration connect key/external credential creation (verified)

- `POST /api/integration/:id/connect/key` and `connect/external`
  now create and persist credentials in the preview DB instead
  of 404ing for existing ids. Flow mirrors TS handlers +
  `Integration.connection.key/external`: integration must exist
  in the builtin catalog (else the existing 404 shape); a `key`
  method must exist (else the opaque 500 defect TS dies with);
  external requires the named method (else 400
  `integration_authorization` "External method not found");
  the form answer is validated with a port of TS
  `answerError`/`validateFields`/`validateAnswer` (unknown
  field, missing required, inactive field, type/option/
  pattern/format checks with TS message texts, mapped through
  the handler's `authorize` wrapper to `kind:
  "integration_authorization"`). The credential value is
  `{type:"key", key, metadata?: answer}` (external analogous);
  label defaults to the integration name desambiguated with
  ` 2`, ` 3`, ... like TS `createCredential`; the row becomes
  active and publishes `credential.updated` (+`switched`),
  after which `GET` projects it as a credential connection
  (newest first). Success is `204 NoContent` like TS. The
  `integration::dispatch` route now receives the event bus for
  publication. Managed-policy `integration.connect` denial is
  not modeled in the preview (no policy engine wired there).
- Evidence: `--integration-group` byte-identical (17 rows):
  anthropic connect + projection, second connect with
  default label "Anthropic 2", snowflake unknown-field and
  missing-required 400 texts, claude-agent (no key method)
  opaque 500, snowflake labelled connect with metadata
  answer, wellknown row unchanged. The probe's list settlement
  now also waits for the config-layer entry (TS applies it
  after the models.dev base; the earlier `session-fixture`
  list diff was this boot window, dispositioned like `poll`).
  Neighbors byte-identical: `--plugin-integration`,
  `--credential-group`. `--catalog-env` re-verified: TS itself
  varies run to run on the previously dispositioned
  settlement window (`[anthropic]` vs `[anthropic, opencode]`
  in consecutive TS runs), unchanged by this slice. Gates:
  build ok (locked), fmt clean, tests 163+10, drift clean;
  clippy no new warnings in touched files.
- Limits: `answerError`'s regex check uses a reduced matcher
  for the builtin form patterns; date-time format validation
  is presence-only; managed-policy connect denial not
  modeled.

### Integration oauth/command attempt lifecycle (verified)

- Full attempt lifecycle in the preview: in-process registries
  for oauth and command attempts with the TS 10-minute
  lifetime and 1-minute terminal retention (applied lazily on
  access; TS scrubs every 30s). `connect/oauth` validates the
  method (missing -> opaque 500 defect, as TS dies), validates
  the form answer, and executes opencode's device `authorize`
  for real (POST `{server}/auth/device/code` with
  `client_id:"opencode-cli"`, `supports_org_scope:true`;
  verification URL resolved like `new URL(..., server+"/")`),
  returning the auto attempt `{attemptID:"con_...", url,
  instructions:"Enter code: ...", mode:"auto", time}`. A
  background task polls `auth/device/token` at the server
  interval (`authorization_pending` repeats, `slow_down`
  adds 5s), then fetches user/orgs, persists the OAuth
  credential (`{type:"oauth", methodID:"device", access,
  refresh, expires, metadata:{server, accountID, email,
  orgID?, orgName?}}`) and settles complete; failures settle
  `failed` with the cause message. `status` mirrors TS shapes
  (pending/complete/failed-with-message/expired; unknown ->
  404 `IntegrationAttemptNotFoundError` "OAuth attempt not
  found: <id>", after the integration-exists 404).
  `complete` on a settled attempt is 204; on an auto attempt
  already completing it dies with the opaque 500 (`OAuth
  attempt already completing: <id>`); code-mode without code
  is 400 `integration_code_required` (no builtin code-mode
  method is executed yet). `cancel` removes a pending attempt
  (aborting its poll) and is always 204. `connect/command`
  404s `IntegrationMethodNotFoundError` for unknown methods
  (no builtin command method exists in the catalog yet) and
  otherwise spawns the real process: stderr accumulates into
  the pending message, stdout trimmed becomes a key
  credential, nonzero exit fails with the stderr text or
  `Authentication command exited <code>`, empty stdout fails
  with TS's text; command status/cancel mirror the oauth
  shapes.
- Evidence: `--integration-group` byte-identical (28 rows):
  device connect shape (attempt id `con_...`, url prefix,
  instructions prefix, mode auto, lifetime 600000 — the
  random user_code itself is not comparable), status pending,
  complete-on-auto 500, cancel -> status 404, oauth no-method
  500, command no-method 404, status/complete/cancel on
  missing attempts (404 attempt / 204 cancel). Neighbors
  byte-identical: `--plugin-integration`, `--credential-group`.
  Gates: build ok (locked), fmt clean, tests 163+10 (one
  timing flake under load mid-run, clean on two reruns),
  drift clean; clippy no new warnings in touched files.
- Limits: only opencode's device `authorize` executes; other
  builtin oauth methods (browser loopback, PKCE, headless
  variants) still die with the opaque 500 on connect;
  expiry/retention use lazy scrubbing instead of TS's 30s
  timer. (Plugin-registered command methods and cancel-kill
  landed next.)

### Plugin integration method capture + command cancel-kill (verified)

- The plugin host now captures `ctx.integration.transform`
  editor operations: the bridge keeps a local integration
  registry in JS (functions stay in the plugin session),
  applies `update`/`remove`/`method.update`/`method.remove`
  with TS `sameMethod` replacement, and notifies Rust with
  wire data + `hasAuthorize` only. Ops land in
  `LoadedPlugin.integration_ops` and fuse into the HTTP/host
  catalog by root (activation order, after builtin transforms,
  before the config layer). Integration reads activate local
  plugins like TS location boot (the harness mode now enables
  project config so `.opencode/plugin` loads in both).
- Command attempts now run with a killable child: the child
  lives in a shared holder, stdout/stderr drain in parallel
  tasks (stderr into the pending message, stdout into a
  buffer), the settle loop polls `try_wait` every 25ms, and
  `cancel` takes the child and `start_kill()`s it like TS
  closing the attempt scope (attempt removed; status -> 404).
- Evidence: `--integration-group` byte-identical (38 rows),
  including the plugin fixture: listed with both command
  methods, connect -> settled `complete` -> credential
  connection projected ("Fixture CMD"/key), slow method
  cancelled with the process really dead (marker never
  reaches "finished" in either implementation), status after
  cancel 404. Neighbors byte-identical: `--plugin-integration`,
  `--credential-group`. `--catalog-env` unchanged modulo the
  known TS settlement window. Gates: build ok (locked), fmt
  clean, tests 163+10, drift clean; clippy no new warnings in
  touched files; probe re-verified after fmt.
- Limits: the bridge editor's `list()`/`get()` only see
  integrations this plugin registered (TS sees the full live
  registry); expiry uses lazy scrubbing. (Plugin oauth
  execution landed next.)

### Plugin oauth authorize/callback execution (verified)

- Plugin-registered oauth implementations now execute through
  the psychoscript bridge: `authorize(answer)` runs in the
  owning plugin's session and the live authorization object
  (callback/submit) stays there under a unique authorization key.
  `connect/oauth` returns the TS
  attempt shape (url/instructions/notice, `mode`, `paste` only
  for auto+submit, `expiresAt` honored); `auto` settles in the
  background from the awaited callback, `code` waits for
  `complete` (400 `integration_code_required` without a code,
  204 + settle with one, 400 `integration_authorization` with
  the callback's error message on failure, state `failed`
  recorded). Settle derives the label via the implementation's
  `label(credential)` when defined, else TS defaults, and
  persists the OAuth credential through the same core as
  key/external (events included). Owner resolution mirrors
  the catalog merge (last registration wins) and runs before
  the builtin device path; unknown methods keep the opaque
  500.
- Evidence: `--integration-group` byte-identical (46 rows):
  codeflow connect shape, code-required 400, complete 204,
  status complete, connection projected with the derived
  label `derived:access-abc123`; autoflow settle + default
  label projection (newest first). Neighbors byte-identical:
  `--plugin-integration`, `--credential-group`. Gates: build
  ok (locked), fmt clean, tests 163+10, drift clean; clippy
  no new warnings in touched files; probe re-verified after
  fmt.
- Limits: a plugin callback that never settles holds the
  session lock until it does (cancel drops the attempt record
  and discards the late settle, but cannot preempt the call);
  builtin non-device oauth authorizes still die with the
  opaque 500, except xAI device (next entry). (submit/refresh/
  revoke execution followed; re-verification pending — see
  next entry.)

### Builtin xAI device OAuth (verified)

- `connect/oauth` for (`xai`, `device`) now executes TS's device
  flow in Rust: form-encoded `POST {issuer}/device/code`
  (client_id/scope/referrer), background poll of `{issuer}/token`
  (immediate first POST, `authorization_pending` sleeps
  interval+3000ms, `slow_down` +5s, denied/expired texts exact,
  attempt-lifetime expiry), credential requires `refresh_token`,
  expiry from `expires_in` or the access JWT `exp`. Response
  attempt shape, settle/claim and credential persistence reuse
  the opencode device path (factored spawn). Issuer defaults to
  TS's `https://auth.x.ai/oauth2`; `OPENCODE_XAI_OAUTH_ISSUER`
  overrides it for probes only. User-Agent mirrors TS
  `App.useragent` (`opencode/local/<version>/cli`).
- Evidence (both sides executed against a local mock issuer):
  Rust direct probe — connect `200` auto attempt with
  verification URL/instructions, pending → complete after one
  pending poll, oauth credential persisted; TS direct probe
  (fetch-stub preload redirecting `auth.x.ai` to the same mock,
  location booted first) — identical connect/status sequence
  and byte-identical form bodies on the wire. Neighbors
  byte-identical: `--integration-group` (55 rows). Gates: build
  ok (locked), fmt clean, tests 163+10, drift clean. xAI
  refresh/revoke remain unexecuted for the builtin (plugin
  refresh/revoke execution is separate).

### Builtin GitHub Copilot device OAuth (verified)

- `connect/oauth` for (`github-copilot`, `device`) executes
  TS's flow in Rust: form validation (deploymentType/
  enterpriseUrl), JSON device-code request to
  `https://{domain}/login/device/code`, background poll of
  `/login/oauth/access_token` (pending → sleep interval+3000ms,
  slow_down via token interval, exact failure text), then the
  entitlement lookup against `/copilot_internal/user`
  (failures swallowed; explicit denial texts verbatim) and a
  credential with `refresh=access`, `expires=0`, and metadata
  carrying `enterpriseUrl` (enterprise) and slash-stripped
  `apiEndpoint` when present. Probe seam:
  `OPENCODE_GITHUB_COPILOT_BASE` overrides the derived https
  bases (TS defaults when unset).
- Evidence (both sides executed against the same local mock):
  identical connect attempt shape, pending→complete sequence,
  byte-identical JSON bodies and UA/API-version headers,
  identical persisted credential. Neighbors byte-identical:
  `--integration-group` (55 rows), `--credential-group`.
  Gates: build ok (locked), fmt clean, tests 163+10, drift
  clean. Copilot refresh (endpoint re-read) and Auto routing
  remain unexecuted for the builtin.

### Builtin DigitalOcean browser OAuth (verified)

- `connect/oauth` for (`digitalocean`, `browser`) executes
  TS's implicit-flow loopback in Rust: bind `localhost:1456`
  (TS `listenLoopback` semantics; in-use yields TS's exact
  message), serve the ported `OauthCallbackPage.bootstrap`
  page on `GET /auth/callback`, accept the fragment relay on
  `POST /auth/token` (state/access/error validation with TS
  texts and JSON replies), then settle an oauth credential
  with empty refresh and `expires_in`-derived expiry (30-day
  default). Authorize URL (response_type=token, scope, state)
  and instructions/mode match TS. Probe seam:
  `OPENCODE_DIGITALOCEAN_CALLBACK_PORT` overrides the callback
  port (TS fixes 1456; default unchanged).
- Evidence (both sides executed with a scripted browser relay):
  identical connect shape, bootstrap page byte-identical
  (9836 bytes, `cmp` clean after porting the page template
  verbatim), token POST `{ok:true}`, pending→complete, and
  persisted credential (`refresh: ""`). Bad-state relay fails
  with TS's `Invalid OAuth state` text. Neighbors
  byte-identical: `--integration-group` (55 rows),
  `--credential-group`. Gates: build ok (locked), fmt clean,
  tests 163+10, drift clean. Revoke (access-token POST) and
  router discovery remain unexecuted for the builtin.

### Builtin Poe browser OAuth (verified)

- `connect/oauth` for (`poe`, `browser`) executes TS's PKCE
  loopback flow in Rust: ephemeral-port listener, S256
  challenge, browser GET `/callback` held open until the form
  token exchange at `api.poe.com/token` settles (success/
  error/cancelled pages from the ported `OauthCallbackPage`
  templates; duplicate callback 409), Poe's callbackError
  state/issuer/error scrubbing verbatim, and pasted-redirect
  `submit` via `complete` (parse/state rejections leave the
  login pending; provider errors fail it). Credential is the
  issued API key with `api_key_expires_in` expiry or the
  `8_640_000_000_000_000` ms far-future default, safe-integer
  checked. Probe seam: `OPENCODE_POE_TOKEN_URL`.
- Evidence (both sides executed with a scripted browser):
  identical connect shape (`paste: true`), held success page
  (7949 bytes both sides), byte-identical exchange bodies,
  pending→complete on both browser and paste paths, identical
  persisted credential. TS first-connect races its async
  plugin activation (opaque 500 until retry), matching the
  cold-location window. Neighbors byte-identical:
  `--integration-group` (55 rows), `--credential-group`.
  Gates: build ok (locked), fmt clean, tests 163+10, drift
  clean. Poe refresh (expiry check only) remains unexecuted
  for the builtin.

### Builtin Snowflake browser OAuth (verified)

- `connect/oauth` for (`snowflake-cortex`, `browser`) executes
  TS's PKCE loopback in Rust: account normalization (scheme/
  suffix/trailing-slash stripping), 48-byte verifier, ephemeral
  loopback answering immediately (success page before exchange,
  cancelled on valid-state access_denied), role scope variants
  (`refresh_token`, `session:role:{role}`,
  `session:role-encoded:{encodeURIComponent}`), Basic-auth
  token exchange at `{issuer}/oauth/token-request` with
  `client_id` appended last, exact failure texts, credential
  with normalized-account metadata. Pasted redirects use the
  generic `OauthRedirect.submit` semantics (shared `PkcePending`
  with Poe; `snowflake_account` discriminates). Probe seam:
  `OPENCODE_SNOWFLAKE_ISSUER_BASE`.
- Evidence (both sides executed with a scripted browser):
  identical connect shape (`paste: true`, role scope), success
  page (7955 bytes both sides), byte-identical exchange bodies
  and Basic header, pending→complete on browser and paste
  paths, identical persisted credentials/metadata. Neighbors
  byte-identical: `--integration-group` (55 rows),
  `--credential-group`. Gates: build ok (locked), fmt clean,
  tests 163+10, drift clean. Snowflake refresh/revoke and
  router-adjacent hooks remain unexecuted for the builtin.

### Builtin GitLab PKCE OAuth (verified)

- `connect/oauth` for (`gitlab`, `pkce`) executes TS's flow
  in Rust: instance resolution (form answer → env → gitlab.com,
  origin+path normalization), bundled-client host guard with
  TS's exact guidance text, fixed-port 8080 loopback (env seam
  `OPENCODE_GITLAB_CALLBACK_PORT` for probes) with held browser
  response answered after exchange (success/error/cancelled
  pages, duplicate 409), generic submit semantics, token
  exchange with TS's `invalid_grant`/`invalid_client` hint
  text (`describeGrantFailure`, incl. client description and
  the custom-client extra hint), credential with
  `{instanceUrl, clientID}` metadata and 7200s default expiry.
  Shared `PkcePending` generalized with a `PkceKind`
  discriminator (Poe/Snowflake/LiteLLM/GitLab).
- Evidence (both sides executed with a scripted browser
  against the same mock instance, `GITLAB_OAUTH_CLIENT_ID`
  override set on both): identical authorize URL params,
  success page (7952 bytes both sides), byte-identical
  exchange bodies, pending→complete on browser and paste
  paths, identical persisted credential/metadata. Neighbors
  byte-identical: `--integration-group` (55 rows),
  `--credential-group`. Gates: build ok (locked), fmt clean,
  tests 163+10, drift clean. GitLab refresh (single-flight
  rotation), revoke, and workflow-model discovery remain
  unexecuted for the builtin.

### Builtin xAI refresh/revoke execution (verified)

- Refresh runs through the same seams TS uses: the
  `connection.resolve` path now falls back to a Rust-side
  builtin (`xai_refresh_value`: refresh_token grant, stored
  refresh kept when the response omits one, stored metadata
  preserved) when no plugin implementation registers `refresh`
  for the credential — previously the preview returned the
  stale stored value. Revoke runs in `CredentialRemove` as the
  builtin fallback when no plugin implementation registers
  `revoke` (`xai_revoke_value`, 5s timeout, failures ignored,
  removal proceeds, exactly like TS `connection.remove`).
  Plugin implementations keep precedence on both paths.
- Evidence (both sides executed with a plugin calling
  `connection.resolve` on an expiring xAI credential against
  the same mock issuer): identical refresh/revoke form bodies,
  UA, and content types; resolve persisted the rotated
  access/refresh pair; DELETE then revoked the rotated token
  and removed the credential. Neighbors byte-identical:
  `--integration-group` (55 rows), `--credential-group`.
  Gates: build ok (locked), fmt clean, tests 163+10, drift
  clean. One probe-side defect found and fixed in the harness
  stub (double `/oauth2` prefix), not in product code.

### Builtin Poe refresh + Copilot refresh/revoke disposition (verified)

- The bridge builtin-refresh fallback was generalized from
  xAI-only to a Rust dispatch (`builtin_refresh_value`):
  xAI delegates to `xai_refresh_value`; Poe (`browser`) runs
  TS's expiry-only check — the stored key resolves unchanged
  while `expires > now`, then fails with
  `Poe API key expired. Log in with Poe again.` No HTTP call
  either way. Poe registers no `revoke`, so removal stays
  local (plugin-owner path only when a plugin registers one).
- Copilot registers **no** `refresh`/`revoke` in TS and its
  device credential is stored with `expires: 0`
  (`Credential.expiring` never fires), so resolve returns the
  stored token unchanged and removal is local-only. The
  preview previously also had no Copilot refresh/revoke
  wiring; verified parity means no code change was needed —
  the probe asserts zero HTTP hits on both sides across
  resolve + DELETE.
- Evidence (both sides executed with a plugin resolving
  seeded credentials by id against a recording mock):
  identical synthetic outcomes (live key resolved, expired
  key exact error text, copilot token unchanged), zero mock
  hits on both sides, copilot DELETE 204 + local removal.
  Neighbors byte-identical: `--integration-group` (55 rows),
  `--credential-group`. Gates: build ok (locked), fmt clean,
  tests 163+10, drift clean. Probe note: plugin command
  invocations carry `{sessionID, prompt:{text,...}, delivery}`
  and `connection.active` resolves through the catalog
  projection, so the probe passes
  `{type:"credential", id}` directly (TS `resolve` accepts
  both shapes).

### Builtin Snowflake refresh execution (verified)

- `snowflake_refresh_value` runs TS's `refresh`: when
  `SNOWFLAKE_CORTEX_TOKEN`/`SNOWFLAKE_CORTEX_PAT` is set the
  stored value resolves unchanged (no HTTP); otherwise the
  refresh_token grant goes through the existing authorize
  exchange (`snowflake_token` with the metadata account),
  including the response-omits-refresh fallback to the
  request's token. Wired into the builtin-refresh dispatch
  (`snowflake-cortex:browser` in `builtin_has_refresh` and
  the bridge fallback list). Snowflake registers no
  `revoke`, so removal stays local-only. Also fixed en route:
  the token failure message now interpolates the raw
  response text (TS `response.text`) instead of a
  re-serialized JSON body (`http_form_raw_auth`).
- Evidence (both sides executed with a plugin resolving an
  expiring seeded credential against the same mock issuer):
  identical exchange bodies, Basic header, and UA; rotated
  pair persisted; omitted-refresh fallback persisted the
  request token; env-token phase produced zero mock hits and
  returned the stored value; DELETE removed locally with no
  revoke hits either side. Neighbors byte-identical:
  `--integration-group` (55 rows), `--credential-group`.
  Gates: build ok (locked), fmt clean, tests 163+10, drift
  clean. The TS `retry`-hook forced refresh on second 401
  (session hook, not resolve/remove) remains unexecuted.

### Builtin LiteLLM refresh/revoke execution (verified)

- `litellm_renew_value` runs TS's `renew`: the refresh_token
  grant posts to the sign-in's own `tokenEndpoint` from the
  persisted `SignIn` metadata (`client_id`/`resource`
  appended), and `invalid_grant` failures become the final
  `LiteLLM refused to renew your sign-in ({reason}). Sign in
  with LiteLLM again.` while other refusals keep the plain
  `LiteLLM refused the sign-in: {reason}` message. A
  credential whose metadata fails TS's `SignIn` decode is
  refused with the "missing its LiteLLM details" reason.
  The credential is rebuilt through the shared
  `litellm_tokens_value` (decode-validated tokens; stored
  `teamName` kept — the `/team/info` enrichment runs only on
  the initial connect exchange, matching TS `withTeamName`).
- `litellm_revoke_value` posts the refresh token to the
  sign-in's `revocationEndpoint` (no sign-in details →
  no-op) under TS's 5s timeout, wired as the builtin fallback
  in `CredentialRemove` when no plugin registers `revoke`.
  Wired into the builtin-refresh dispatch (`litellm:browser`
  in `builtin_has_refresh` and the bridge fallback list).
  The typed post helper preserves TS's refusal `code` so the
  `invalid_grant` mapping is exact.
- Evidence (both sides executed with a plugin resolving an
  expiring seeded credential against the same mock proxy):
  renew-ok persisted the rotated pair with the old `teamName`
  retained and no `/team/info` hit; `invalid_grant` produced
  the exact RenewalRefused text on both sides; a generic 503
  produced the exact plain Refusal text on both sides;
  DELETE revoked the rotated refresh token with identical
  form body and removed the credential. (TS additionally
  polls provider model discovery after settle — out of
  resolve/remove scope.) Neighbors byte-identical:
  `--integration-group` (55 rows), `--credential-group`.
  Gates: build ok (locked), fmt clean, tests 163+10, drift
  clean.

### Builtin GitLab refresh/revoke execution (verified)

- `gitlab_refresh_value` runs TS's `refresh`:
  single-flighted exchange keyed by `{instanceUrl}\0{refresh}`
  (in-process registry, watch-channel outcome): concurrent
  resolves of one token share one POST; successes are retained
  60s so a caller still holding the rotated token reuses the
  result; failures are dropped so the next caller retries.
  Instance/client resolve exactly like TS
  (`credentialInstanceUrl`/`credentialClientID` incl. env
  `GITLAB_INSTANCE_URL` and `GITLAB_OAUTH_CLIENT_ID` →
  legacy client fallback). The refresh exchange is the same
  shape as connect's (`redirect_uri` = the fixed 8080
  callback — Rust probe seam only), and `invalid_grant`/
  `invalid_client` failures carry TS's
  `describeRefreshFailure` suffix naming the client.
- `gitlab_revoke_value` posts the refresh token to the
  credential instance's `/oauth/revoke` (non-2xx:
  `GitLab revocation failed: HTTP {status}`) under TS's 5s
  timeout, wired as the builtin fallback in
  `CredentialRemove`. Wired into the builtin-refresh
  dispatch (`gitlab:pkce` in `builtin_has_refresh` and the
  bridge fallback list).
- Evidence (both sides executed with a plugin resolving an
  expiring seeded credential against the same mock instance):
  refresh-ok persisted the rotated pair with identical form
  body; `invalid_grant` and 500 left the stored credential
  untouched with identical plain-detail errors; two parallel
  resolves produced exactly one mock POST and both resolved;
  DELETE revoked the rotated token and removed the
  credential. (The only wire difference is the callback port
  — TS fixed 8080 vs the Rust probe seam.) Neighbors
  byte-identical: `--integration-group` (55 rows),
  `--credential-group`. Gates: build ok (locked), fmt clean,
  tests 163+10, drift clean. GitLab workflow-model discovery
  (the GraphQL provider) remains unexecuted.

### Builtin Google AI Plan loopback OAuth + DPoP refresh/revoke (verified)

- `connect/oauth` for (`google-ai-plan`, `google`) executes
  TS's sign-in in Rust: PKCE loopback on `/oauth2callback`
  with `ignoreStateMismatch` (stray callbacks get a plain 400
  and never settle the login), exact authorize params
  (quota scope, `access_type=offline`, `prompt=consent` only
  after a refresh-token-less sign-in), the Unpaid Services
  `notice` on the attempt, and pasted-redirect submit with
  Google's `callbackError` semantics. The code exchange
  carries a DPoP proof (RFC 9449: fresh P-256 device key per
  sign-in, `jti` = base64url(sha256(code)), public-only JWK)
  signed with ring ES256; the `id_token` claims are validated
  exactly like TS (iss/aud/nonce/exp window), and the
  credential is the result of an immediate DPoP refresh, as
  TS does. A token response without a refresh token fails
  with TS's exact text and arms the reconsent flag (kept in
  process memory keyed by location root — the preview's
  plugin storage is likewise process-local).
- Refresh (`google_refresh_value`, wired into the
  builtin-refresh dispatch): DPoP-bound refresh_token grant
  with TS's two single-retry recoveries (`use_dpop_nonce` →
  retry with the response nonce; `invalid_dpop_proof` →
  retry with `iat` from the response `Date`), final
  `invalid_grant`/`unauthorized_client` text, and the stored
  `dpopKey`/`sub` decode gate. Revoke posts the refresh
  token (no proof) under the 5s timeout in
  `CredentialRemove`. The DPoP PKCS8 reconstruction is
  covered by a unit test that signs a proof with a generated
  key and verifies it against the generated public key.
- Evidence (both sides executed against the same mock issuer
  with a scripted browser; the mock cryptographically
  verifies every DPoP proof): identical connect shapes,
  params, notice presence, stray-callback 400, success page
  (7966 bytes both sides), paste completion, omit-refresh
  failure text + `prompt=consent` on the next connect,
  nonce-retry refresh (second POST carries the fresh nonce),
  and DELETE revoking the rotated token. Neighbors
  byte-identical: `--integration-group` (55 rows),
  `--credential-group`. Gates: build ok (locked), fmt clean,
  tests 164+10 (DPoP test added), drift clean. The provider
  model/catalog transforms and the `http.request`/
  `http.response`/`retry` session hooks remain unexecuted.

### Builtin ChatGPT token-sharing loopback OAuth (verified)

- `connect/oauth` for (`openai`, `chatgpt-token-sharing`)
  executes TS's sign-in in Rust: custom loopback on
  `/auth/callback` carrying the dynamically issued `client_id`
  back in the callback (held browser response, duplicate
  409, provider-error page shapes, state validation), exact
  authorize URL (registration client + `agent_name_hint` on
  first sign-in, saved client + `login_hint` when reconnecting
  an expired one, `ext_agent_host_id` persisted per location),
  the exchange with `resource`, the mandatory
  `chatgpt.tokens.use.direct` scope check, and RS256
  `id_token` verification against the issuer JWKS (kid lookup,
  iss/aud/nonce/sub/exp). Pasted redirects carry `client_id`
  too. Refresh uses the registered client with TS's
  `invalid_grant` → sign-in-expired text and expired-client
  recording (in-process per-location state, like TS storage);
  revoke posts the refresh token under the 5s timeout.
  Wired into the builtin-refresh dispatch (`openai:
  chatgpt-token-sharing`) and `CredentialRemove`.
- Found by execution: ring 0.17's RSA verifier takes the raw
  `RSAPublicKey` SEQUENCE, not SubjectPublicKeyInfo (an
  openssl-generated SPKI is rejected); the JWK→DER builder now
  emits the raw form, covered by a unit test verifying an
  openssl RS256 signature against a reconstructed key.
- Evidence (both sides executed against the same mock issuer
  with a real RSA-2048 JWKS key and scripted browser):
  identical connect shapes, missing-clientID and
  missing-scope failure texts, success page (7953 bytes both
  sides), paste completion, refresh-ok persistence,
  `invalid_grant` expired text with stored credential
  untouched, and DELETE revoking the rotated token.
  Neighbors byte-identical: `--integration-group` (55 rows),
  `--credential-group`. Gates: build ok (locked), fmt clean,
  tests 165+10 (JWKS test added), drift clean. The legacy
  `chatgpt-browser`/`chatgpt-headless` Codex methods, the
  provider transforms, model discovery, and session hooks
  remain unexecuted at that point (legacy methods landed next).

### Legacy ChatGPT Codex browser/headless OAuth (verified)

- `chatgpt-browser` (legacy): fixed-port loopback bind dance
  exactly like TS — port 1455, occupant `GET /cancel` (2s,
  ignored) then 10 retries at 200ms, then the 1457 fallback
  with the same retries, and TS's exact both-ports-busy text.
  The browser response is answered immediately on callback
  (no hold), the exchange is the classic Codex form, and the
  credential carries `accountID` extracted from the id/access
  token claims. Paste uses the generic submit.
- `chatgpt-headless` (legacy): device usercode → poll
  (403/404 retry at interval+3s, anything else
  `Device authorization failed: {status}`) → exchange with
  the server-returned verifier against
  `{issuer}/deviceauth/callback`. Both methods share TS's
  legacy `refresh` (fixed Codex client, stored-metadata
  fallback) and register no `revoke`, so removal is
  local-only. Wired into the builtin-refresh dispatch
  (`openai:chatgpt-browser`, `openai:chatgpt-headless`).
- Evidence (both sides executed against the same mock
  issuer): browser-full completes (success page 7953 bytes
  both sides, identical authorize params/exchange body);
  with 1455 occupied-by-another-process TS falls back to
  1457 and with both occupied produces the exact failure
  text, as does Rust on its seam ports; headless completes
  after one 403 poll with identical wire sequence; both
  refreshes persist the rotated pair. Neighbors
  byte-identical: `--integration-group` (55 rows),
  `--credential-group`. Gates: build ok (locked), fmt clean,
  tests 165+10, drift clean. OpenAI provider transforms,
  model discovery, and session hooks remain unexecuted.

### Builtin LiteLLM browser OAuth (verified)

- `connect/oauth` for (`litellm`, `browser`) executes TS's
  sign-in in Rust: root resolution (configured settings →
  form answer → `LITELLM_BASE_URL`/`LITELLM_PROXY_URL`, with
  `resolveRoot` /v1 stripping), discovery-doc validation
  (S256, issuer==root, same-origin endpoints, exact refusal
  texts), dynamic client registration, PKCE loopback with the
  browser response held until exchange settles (success/
  error pages answered after the exchange, duplicate 409),
  form token exchange, and team-name enrichment
  (`GET /team/info`, failures swallowed). Credential metadata
  is TS's `SignIn` shape verbatim. Pasted redirects use the
  generic submit semantics. Also fixed en route:
  `regex_matches` mishandled the `?` quantifier in builtin
  form patterns (`^https?://\S+$` rejected every URL).

### Drain retry policy + Snowflake retry-hook (verified)

- The preview drain now retries a failed stream before any
  output through a faithful `ModelRetry.policy` port
  (attempt from 2, exponential 2s capped at 10s per gap with
  jitter, provider `retry-after` floor capped at 15min, 10
  grants, timeouts ≤3, certificate failures never retry),
  publishes `session.retry.scheduled`, and re-runs the step
  with the same assistant id (intermediate attempts never
  persist). Plugin `session.retry` hooks fire with the TS
  event shape and may mutate `decision`; the builtin
  Snowflake hook then applies its rule: provider
  `snowflake-cortex`, HTTP 401, attempt 2, no env token →
  force-refresh the active browser credential in place and
  retry with delay 0. The retry rebuilds the model with the
  refreshed access token (TS reprepares settings from the
  credential each attempt). `StepFold` now carries the typed
  `AiError` that the policy and hook read.
- Evidence (both sides executed against the same mock: first
  chat POST answers 401, refresh endpoint rotates, second
  POST answers SSE): identical wire sequence with
  `Bearer sf-access-2` on the retry in both, rotated pair
  persisted, assistant text `pong` in both. (TS additionally
  refreshes once during model preparation because the seeded
  credential was expired — outside the retry hook.) Neighbors
  byte-identical: `--integration-group` (55 rows),
  `--credential-group`. Gates: build ok (locked), fmt clean,
  tests 165+10, drift clean.

### Unreachable-host retry schedule (verified)

- `RetryPolicy` now carries TS's second budget: when the
  failure is retryable **and** unreachable (network error
  coded ENOTFOUND/EAI_AGAIN/ENETUNREACH/EHOSTUNREACH/ENETDOWN
  — reqwest DNS failures carry that only in the message, so
  the detector also matches the lookup/route failure texts),
  the decision comes from the unreachable schedule
  (exponential 2s capped at 30s per gap, jittered then
  re-capped, for up to an hour after the first unreachable
  failure; no retry-after floor) and never spends the general
  10-retry allowance. The attempt counter and the timeouts≤3
  cap stay shared, exactly like TS. The clock is injectable
  (`next_at`) so the unit test walks the whole hour in memory.
- Also wired here: `ctx.session.hook` in the plugin bridge
  now registers in-session (like `tool.hook`) instead of
  being inert, so plugin `session.retry` hooks run through
  `callHook` and mutate the decision — the drain's existing
  hook firing now reaches them.
- Evidence: a unit test mirroring TS
  `session-runner-retry.test.ts` (unreachable retries >100
  times within [1h, 1h+30s] waited with gaps ≤30s; general
  allowance untouched after 20 unreachable failures;
  ECONNREFUSED stays on the general budget) passes. E2E,
  both sides executed with a provider pointing at a
  nonexistent `.invalid` host and a plugin forcing delay 0:
  `session.retry.scheduled` attempts run past 11 in both
  (Rust reached the hundreds within the probe window; TS
  reached attempt 14), where the general allowance alone
  would have stopped at 10. Neighbors byte-identical:
  `--integration-group` (55 rows), `--credential-group`.
  Gates: build ok (locked), fmt clean, tests 166+10, drift
  clean.
- Evidence (both sides executed against the same mock proxy):
  identical discovery/registration/exchange/team-info wire
  shapes, success page (7953 bytes both sides), pending→
  complete on browser and paste paths, identical persisted
  credential incl. `teamName`. Neighbors byte-identical:
  `--integration-group` (55 rows), `--credential-group`.
  Gates: build ok (locked), fmt clean, tests 163+10, drift
  clean (one transient U.2 oracle rewrite during parallel
  build; clean on re-run). Renewal (`refresh_token` grant
  with rotation) and revocation remain unexecuted for the
  builtin; token POSTs follow redirects under reqwest where
  TS pins `redirect: "manual"`.

### Plugin oauth submit/refresh/revoke (verified)

- `submit`: auto attempts with a pasted redirect forward the
  code to the authorization's `submit` in-session and settle
  through the background callback, polled without blocking
  the session (psychoscript deadlocks on awaiting a promise
  that a later call must release; the earlier blocking design
  failed exactly there and was redesigned). `refresh`:
  `connection.resolve` now runs in-session in the bridge —
  re-entering the session from a host function deadlocks on
  the session lock — over data-only host halves
  (`stored`/`persist` compare-and-set/`env`), refreshing when
  expiring (5-minute margin) and persisting unless the row
  changed meanwhile. `revoke`: HTTP credential removal runs
  through Integration like TS (revoke first, failures ignored)
  with location scoping: only implementations activated on
  the global-config location revoke from the global credential
  route, matching TS's service provisioning (project plugins
  do not revoke there; verified by probe). Host
  `connection.{active,resolve,status}` complete; root cause
  found by execution: `active` receives a bare string id.
- Evidence: `--integration-group` byte-identical (55 rows):
  paste connect `paste:true`, complete 204, settled complete;
  expiring credential resolved to `refreshed-access` via the
  plugin refresh (marks `refreshed-from=stale-access`);
  delete of the refreshed credential settles without revoke
  mark in both (global scope). Neighbors byte-identical:
  `--plugin-integration`, `--credential-group`. A stdout-drain
  race in command settle (settling on a partial read under
  load) was found by the probe and fixed by joining the drain
  task after exit. Gates: build ok (locked), fmt clean, tests
  163+10, drift clean; clippy no new warnings in touched
  files; probe re-verified after fmt. (Several prior runs
  timed out at server startup under sustained foreign load;
  the binary itself starts instantly with the harness env —
  environmental, not a code hang.)
- Limits: bridge editor `list()` sees only the plugin's own
  registrations; refresh resolution by methodID falls back to
  the plugin's own impls when integrationID is unavailable;
  expiry uses lazy scrubbing.
- SAP AI Core protocol (`sap_ai.rs` protocols+providers,
  `sap-ai` preview feature): specs
  `@jerome-benoit/sap-ai-provider[-v2]` map to the `sap-ai`
  protocol in `aisdk_protocol`; `construct_sap` in `runner.rs`
  branches before the baseURL guard (serviceKey from settings
  or `AICORE_SERVICE_KEY`, `deploymentId`/`AICORE_DEPLOYMENT_ID`,
  `resourceGroup`/`AICORE_RESOURCE_GROUP` default `default`,
  `api` selects orchestration/foundation-models/responses).
  Wire captured by executing the real
  `@jerome-benoit/sap-ai-provider-v2` against a local mock:
  OAuth2 `POST {uaa.url}/oauth/token` form
  `grant_type=client_credentials&client_id&client_secret` →
  JWT (cached by `exp` minus 60s skew); deployment resolution
  `GET {AI_API_URL}/v2/lm/deployments?scenarioId=…&status=RUNNING[&executableIds=azure-openai]`
  with Bearer + `AI-Resource-Group` + `AI-Client-Type: AI SDK
  JavaScript`, filter `details.resources.backendDetails.model.name`,
  take `id`; inference per `api` (orchestration
  `/v2/inference/deployments/{id}/v2/completion` with
  `config.modules.prompt_templating` body and `final_result`
  SSE remapped to chat chunks; foundation-models
  `/chat/completions?api-version=2024-10-21` OpenAI chat;
  responses `/responses?api-version=2024-10-21` OpenAI
  Responses). Explicit `deploymentId` skips the listing GET.
  Provider builds with placeholder host + `AuthSource::None`;
  headers/URL rewritten per call in `execute_stream`.
- Evidence (executed): Rust end-to-end against the same mock
  shape for all three APIs — token → deployments →
  completion, assistant text `hello`, finish stop, exact
  paths/headers (re-verified after rebuild + fmt). TS
  server-side comparison is blocked by the TS/Bun runtime in
  this environment, isolated by execution: the TS server
  installs `@babel/core`'s `stackTraceRewriter` as
  `Error.prepareStackTrace` before `runSDK` (verified by a
  temporary diagnostic dump in `aisdk.ts`, since reverted);
  under it, `follow-redirects`' module-load
  `Error.captureStackTrace(this, …)` (via axios at
  `@sap-cloud-sdk/util` import) throws `First argument must
  be an Error object`, so TS never reaches the mock (zero
  hits). The same import chain succeeds in isolated Bun with
  and without the server preload, so it is a server-process
  environment limit, not a package or Rust defect. Gates:
  build ok (locked), fmt clean, tests 166+10, drift clean;
  neighbors `--integration-group` / `--credential-group`
  byte-identical after fmt.
- IBM watsonx.ai protocol (`watsonx` protocols+provider, feature
  `watsonx`): spec `aisdk:watsonx-ai-provider` (already loadable in
  the catalog) maps to `watsonx` in `aisdk_protocol`;
  `construct_watsonx` in `runner.rs` branches before the baseURL
  guard (settings `apiKey`/`projectId` or
  `WATSONX_AI_APIKEY`/`WATSONX_AI_PROJECT_ID`, `baseURL` default
  `https://us-south.ml.cloud.ibm.com`). Wire captured by executing
  the real `watsonx-ai-provider@2.1.0` against a local mock: IAM
  `POST https://iam.cloud.ibm.com/identity/token` form
  `grant_type=urn:ibm:params:oauth:grant-type:apikey&apikey=…`
  (15s timeout, token cached until 5 min before `expires_in`,
  single-flight; 401 → invalidate + one retry), then
  `POST {base}/ml/v1/text/chat[_stream]?version=2026-04-20` with
  Bearer auth and body `{model_id, project_id, messages,
  max_tokens, temperature?, top_p?, top_k?, stop_sequences?,
  time_limit?, reasoning_effort?, response_format?, tools?,
  tool_choice_option?/tool_choice, parallel_tool_calls?}`; SSE
  chunks are OpenAI-shaped (`model_id`, choices/delta with
  `reasoning_content`/`tool_calls`, usage with
  `completion_tokens_details.reasoning_tokens`), remapped
  (`model_id`→`model`) into the shared `openai_chat` decoder.
  Provider builds with `AuthSource::None` (token resolves per
  call); the IAM endpoint defaults to the package's hardcoded
  URL, with the `OPENCODE_WATSONX_IAM_URL` probe seam used only
  to verify against a local mock.
- Evidence (executed): package `doGenerate`/`doStream` against
  the mock (hits: token form, `/ml/v1/text/chat`,
  `/ml/v1/text/chat_stream`, reasoning+text parts, usage split
  text/reasoning). Rust E2E against the same mock shape via the
  serve preview: token → chat_stream, assistant
  `[{reasoning "th"}, {text "hello"}]`, finish stop, tokens
  3/2/1 (re-verified after fmt + locked rebuild). TS server
  comparison: same prompt reaches the real IAM endpoint (the
  URL is hardcoded upstream with no seam) and fails with the
  identical `Failed to get IBM IAM token: 400 - …` message the
  Rust protocol produces — no local-mock TS comparison possible
  through that seam. Gates: build ok (locked), check + fmt
  clean, tests 166+10 (cli-rs), opencode-ai 107+14+0, drift
  clean; neighbors `--plugin-aisdk`, `--plugin-aisdk-language`,
  `--generate-execute`, `--credential-group` executed without
  divergence (`--plugin-aisdk-build` committed harness still
  times out at its 60s ready budget under npm installs —
  amplified-copy method remains the workaround).
- GitLab agentic-chat protocol (`gitlab` protocols+provider,
  feature `gitlab`): spec `aisdk:gitlab-ai-provider` maps to
  `gitlab` in `aisdk_protocol`; `construct_gitlab` in `runner.rs`
  branches before the baseURL guard (settings
  `instanceUrl`/`apiKey`/`aiGatewayUrl`/`featureFlags`/
  `aiGatewayHeaders` mirroring the TS builtin hook's
  `createGitLab` options; env `GITLAB_TOKEN` /
  `GITLAB_INSTANCE_URL` / `GITLAB_AI_GATEWAY_URL` fallbacks).
  Wire captured by executing the real `gitlab-ai-provider@6.25.1`
  against a local mock: `POST {instance}/api/v4/ai/third_party_agents/direct_access`
  (Bearer apiKey, `{feature_flags}` with `DuoAgentPlatformNext:true`
  first) → `{token, headers}` cached 25 min (`x-api-key` dropped,
  rest merged under `aiGatewayHeaders`); calls go to
  `{gateway}/ai/v1/proxy/anthropic/v1/messages`,
  `{gateway}/ai/v1/proxy/openai/v1/{chat/completions,responses}`
  by the `duo-chat-*` mapping (47 entries ported; upstream model
  rewritten per call), Bearer token auth, 401 → invalidate +
  one retry. Encode/decode reuse `anthropic_messages` /
  `openai_chat` / `open_responses`. Workflow models
  (`duo-workflow*`) are DWS-WebSocket server-side in TS and fail
  construction loudly here (no HTTP equivalent).
- Evidence (executed): package `agenticChat('duo-chat-sonnet-4-5')`
  `doStream` against the mock (direct_access hit with exact
  flags, proxy hit with `claude-sonnet-4-5-20250929`, reasoning
  signature + text parts). Rust E2E via the serve preview for
  all three flavors (sonnet anthropic, gpt-5-5 chat, gpt-5-6-sol
  responses): token → proxy, assistant `hello`. TS server
  against the same mock (settings carry instance/gateway URLs,
  so no seam needed): identical hits/text for all three flavors
  (TS additionally fires its title-generation call through the
  catalog default `duo-chat-gpt-6-luna`; preview behavior
  unchanged). Gates: build ok (locked), fmt clean, tests
  166+10 (cli-rs), opencode-ai 107+14+0, drift clean; neighbors
  `--plugin-aisdk`, `--generate-execute`, `--credential-group`
  without divergence.
- OpenAI ChatGPT catalog transforms (`catalogs.rs`): the preview
  now reads stored-credential state in `input_for` (like TS
  `integrations.list()` + `storedCredential`): integrations with
  any saved credential make their provider available
  (`provider_available` — previously only env/config connections
  counted, so a stored ChatGPT login listed zero `openai`
  models), and an active `openai` OAuth credential with a
  `chatgpt-*` method triggers the TS `openai.ts` +
  `openai-context-caps.ts` transforms in the catalog fold:
  plan-list membership (`openai-codex` subscription ids, via the
  previously-dead `subscription_ids`) zeroes cost and disables
  the rest, with the TS regex fallback when no list exists
  (pro-mode off, `gpt-image-2` only for images, `gpt-5.6`
  excluded, otherwise `gpt-(>5|5.x>5)`), context caps
  (272k legacy / `-astra`, 500k from gpt-6.1, `context = input +
  output`), and the provider overlay (`transport: websocket`
  default; with ChatGPT: Codex `baseURL`, `encoding: zstd`
  unless a baseURL is configured, headers
  `originator`/`x-codex-beta-features`/`chatgpt-account-id`).
- Evidence (executed vs both servers, same scenario): without
  credentials both list 0 `openai` models. With an active
  `chatgpt-browser` credential (created + activated over HTTP),
  TS lists 20 `openai` models (cost `[]`, limits 500000/628000,
  astra 272000/400000) with provider settings
  `{baseURL, encoding, transport}` and the three Codex headers;
  Rust now lists the identical 20 with identical limits/cost
  and provider settings/headers. The live account-models fetch
  (`live()` in `openai-subscription-models.ts`, used by the
  ChatGPT-plugin variant) and the `model.request`/`context`/
  `compaction` session hooks of `openai.ts` are not ported in
  the preview (title/transient paths already share the
  subscription list). Gates: build ok (locked), fmt clean,
  tests 166+10, drift clean; neighbors `--catalogs`,
  `--catalog-full`, `--credential-group`, `--integration-group`
  executed without divergence.
- Google AI Plan session hooks (`google_interactions.rs` +
  `runner.rs` + `integration.rs` + catalog default): the preview
  now builds the native interactions package for the
  `google-ai-plan` provider (`Google::with_id`, base default
  `https://generativelanguage.googleapis.com/v1beta`) and the
  protocol applies the TS builtin `http.request` hook when the
  model provider is `google-ai-plan`: path gains
  `:createPerUserQuota`, `x-goog-api-key` moves to
  `Authorization: Bearer`, `User-Agent: opencode/<semver|0.0.0>`
  (`OPENCODE_GOOGLE_UA_VERSION` probe seam). Drain builtin
  retry hooks mirror TS: 503/504 → Google's two retries
  (2s, 4s, cut past attempt 3); 401 on attempt 2 →
  `google_retry_hook` force-refreshes the active
  `google-ai-plan` OAuth credential CAS-style on the rejected
  access token (reusing `google_refresh_value` incl. DPoP) and
  the drain rebuilds with the new token, pattern-identical to
  Snowflake. `http.response` quota mapping ported in the drain
  (`describeLimit`/`describe` texts verbatim): per-minute burst
  → 429 (`Google is limiting requests right now. Retrying
  shortly.`) keeping `retry-after` (15s default); monthly
  allowance/unavailable/region/scope variants → non-retryable
  402 with TS copy. Catalog default: `gemini-4-hydrogen` wins
  when no configured/recent default exists and the model is
  enabled.
- Evidence (executed vs both servers, same mock + shared
  interactions cassette): happy path hits
  `/interactions:createPerUserQuota` with Bearer (no
  `x-goog-api-key`) and `hello` in both. Burst Rust:
  429(hit1) → mapped retry → `hello`(hit2). 401 Rust with a
  seeded `google-ai-plan:google` credential (valid DPoP key):
  401(plan-token-1) → `POST /token` refresh → retry with
  plan-token-2 → `hello`. TS 401 counter-scenario: same seed,
  credential listed active, yet TS does NOT refresh (settles
  `provider.auth` 401; title call reuses the old token) — an
  observable divergence in this synthetic setup (TS hook reads
  the resolved connection state; the preview reads the stored
  active credential directly), recorded not forced. TS model
  default is null in the config-only scenario (its transform
  seeds plan models from the catalog `google` provider, absent
  here) while Rust returns the configured
  `gemini-4-hydrogen`. Gates: build ok (locked), fmt clean,
  tests 166+10 / opencode-ai 107+14+0, drift clean; neighbors
  `--catalogs`, `--credential-group`, `--integration-group`
  without divergence.
- OpenAI `live()` account-models + `model.request` hooks
  (`catalogs.rs` fetch/cache/filter; drain headers in
  `runner.rs`): token-sharing sign-ins now fetch
  `GET {resource}/models` with the account bearer token
  (15s timeout, process cache keyed by access token, like TS
  `SharedCache`), keep `visibility=="list" &&
  supported_in_api` slugs → sorted tier ids, and the catalog
  transform prefers that list via `allowed()` (base listed;
  `-fast` needs `priority`, `-ultrafast` needs `ultrafast`)
  over the models.dev/fallback lists; failures/empty payloads
  fall back exactly like TS. Resource defaults to
  `https://api.openai.com/v1` with `OPENCODE_OPENAI_RESOURCE_URL`
  as probe seam (TS hardcodes the URL, no seam). Drain builtin
  `model.request` hooks: legacy ChatGPT (browser/headless)
  rewrites an `api.openai.com` origin to the Codex backend
  (rebuild once, retry-401 pattern) and sends
  `originator`/`session-id` (parent/fork affinity)/
  `chatgpt-account-id`; token-sharing sends
  `session-id`/`thread-id`/`x-client-request-id`. The
  context/compaction `maxTokens` omit is a no-op in the
  preview (no path sets `max_tokens`).
- Evidence (executed vs both servers, same mock): sharing
  Rust: `GET /v1/models` Bearer hit, listed
  `[gpt-6.2-sol, gpt-6.2-sol-fast, gpt-6.2-astra]` (ultrafast
  excluded without tier), prompt hits `/v1/responses` with the
  three sharing headers and `hello`. Legacy Rust: 20-model
  plan list, headers
  `originator/session-id/chatgpt-account-id`, `hello`. TS
  sharing/legacy against the same mock: identical headers and
  `hello` (TS legacy list also 20 models; TS sharing does not
  fetch the mock — its resource URL is hardcoded upstream with
  no seam, so it falls back to the subscription list, recorded
  as the seam limit like SAP/watsonx). Gates: build ok
  (locked), fmt clean, tests 166+10 / opencode-ai 107+14+0,
  drift clean; neighbors `--catalogs`, `--catalog-full`,
  `--credential-group`, `--integration-group` without
  divergence.
- Merge/aihubmix amplified re-verification (executed after the
  Google/OpenAI slices, amplified copy outside the repo with
  widened budgets and pinned CLI path): `--plugin-aisdk-build`
  completes on both sides with 27 rows each, 23 byte-identical.
  Fresh counts: TS merge = 11 hits to `/v1/chat/completions`
  (`answerOk:true`), Rust merge = 1 hit, same path/answer;
  TS aihubmix = 0 hits (`answerOk:false`), Rust = 1 hit to
  `/v1/chat/completions` with `answerOk:true`; qvac/salad =
  1 hit `answerOk:true` on both. The remaining diffs are the
  previously recorded ones (merge package retries against the
  synthetic SSE reaching the harness retry budget in TS while
  the real package takes 1 hit standalone, aihubmix sandbox
  construction never reaching the mock in TS, and the two
  typesafe rows 400-vs-404 dispositioned earlier) — no new
  wire divergence: routes, account of hits, and answers match
  wherever both sides reach the mock.
- GitLab workflowChat / DWS (`gitlab_workflow` protocol+
  provider routing, feature `gitlab` + `websocket`): the
  preview now builds `duo-workflow*` models over the DWS
  WebSocket instead of failing construction. Discovery is
  GraphQL `aiChatAvailableModels` (same query text, 10-minute
  scope cache, project→root fallback; `default` ref resolves
  pinned-then-default), token
  `POST /api/v4/ai/duo_workflows/direct_access`
  (`workflow_definition`, 25-minute cache under the shared
  chat key), `POST …/duo_workflows/workflows` (goal bounded
  like the package, `agent_privileges [1,2,3,4,6,5]`,
  `environment: "ide"`), WS to `/api/v4/ai/duo_workflows/ws`
  with the package's `x-gitlab-*` headers and a
  `{startRequest}` frame (goal = last user text, system as
  `additional_context`). Checkpoints decode like the package:
  direct `content` deltas or cumulative `ui_chat_log` agent
  entries deduplicated per message id; server tool entries
  surface as provider-executed tool-call+result pairs;
  FINISHED/COMPLETED/STOPPED/CANCELLED finish, FAILED errors.
  DWS tool *requests* (MCP/builtin) get an `actionResponse`
  error — no host executor is wired in the preview (recorded
  limit, like the package without `toolExecutor`).
- Evidence (executed): real `gitlab-ai-provider@6.25.1`
  `workflowChat` against the mock (token+create hits,
  startRequest, text deltas `hel`+`lo`, provider-executed
  `read_file` tool-call/result, finish stop). Rust E2E via
  the preview against the same mock: GraphQL discovery →
  `direct_access` → `workflows` → WS upgrade (headers match)
  → `startRequest` → assistant `hello` (re-verified after
  fmt + locked rebuild). TS server counter-scenario: with a
  config-only `duo-workflow` model (no discovery-seeded
  `workflowRef`), TS loops on agentic `direct_access` and
  never enters the workflow path (assistant empty) — an
  observable routing divergence in this synthetic setup,
  recorded not forced. Gates: build ok (locked), fmt clean,
  tests 166+10 / opencode-ai 107+14+0, drift clean;
  neighbors `--plugin-aisdk`, `--credential-group` without
  divergence.
- GitLab DWS builtin tool execution (`gitlab_workflow.rs`):
  DWS tool requests now map like the package
  (`mapBuiltinTool`: read/write/edit/bash/glob/grep with the
  same path/shell validations and arg shapes) instead of a
  blanket rejection. The filesystem subset runs locally
  bounded to the process working directory (read returns file
  text; write/edit follow the package fallback semantics and
  messages; mkdir creates directories), emitting
  tool-input-start/delta/end + tool-call + tool-result
  (provider-executed) and a real `actionResponse`
  `{requestID, plainTextResponse{response,error}}`. Shell/git/
  http/glob/grep/MCP requests get the package's
  unconfigured-executor error text. `TOOL_CALL_APPROVAL_REQUIRED`
  without a wired handler now matches the package: clear the
  pending flag and keep processing checkpoints (previously a
  hard stream error here); plan approval still errors like
  the package.
- Evidence (executed): package `workflowChat` against the
  mock issuing `runReadFile` without an executor →
  `actionResponse` error `Tool executor not configured for
  tool: read` + error tool-result (TS builtin wires no
  executor either, verified by grep). Rust preview against
  the same mock script: `runReadFile(probe.txt)` →
  `actionResponse` with the file body → checkpoints →
  assistant `hello` (re-verified after fmt + locked rebuild).
  Deliberate divergence recorded: Rust executes read/write/
  edit/mkdir locally where the package/TS host would require
  a wired `toolExecutor`; shapes and error texts match.
  Gates: build ok (locked), fmt clean, tests 166+10 /
  opencode-ai 107+14+0, drift clean; neighbors
  `--plugin-aisdk`, `--credential-group` without divergence.
- `vcs.base` cold-boot counter (`location.rs` +
  `startup.rs` + plugin host): scoped VCS reads now consume a
  per-location ordinal; the first two answer as if no provider
  were selected (status/branches/diff empty, base null) on
  both the HTTP routes and the plugin-host `vcs.*` functions,
  matching the harness-observed TS window instead of
  resolving on the first read. Fresh executed probes show
  the TS edge is genuine timing, not a fixed counter: one
  cold run resolved `main/default` immediately (status_1 = 1
  row), the next never resolved within seven reads, and the
  warm harness sequence still records `hasBase:false` in TS
  after its warm-up status while the preview resolves
  `main` — so `--vcs-diff` still differs only in the
  `vcs base` row, now by the documented two-read window
  rather than one. Eviction resets the counter. Gates:
  build ok (locked), fmt clean, tests 166+10, drift clean;
  neighbors `--plugin-vcs`, `--credential-group` without
  divergence.
- Google AI Plan 401/default parity closed (`catalogs.rs`
  seed): the earlier recorded divergences were probe seams,
  not logic. (a) 401: TS's refresh posts to the hardcoded
  Google token URL (no seam), so against a local mock it
  never lands; Rust without `OPENCODE_GOOGLE_TOKEN_URL`
  settles the identical 401 with one hit, and with the seam
  completes refresh+retry (verified both ways). (b) Default:
  with an active `google-ai-plan:google` credential the
  preview now seeds the five plan models from the catalog
  `google` provider (Hydrogen first, plan names, empty cost,
  interactions package, `thinkingSummaries: "auto"`) and
  registers the plan provider with the per-user-quota base;
  executed parity with TS: same five models listed and
  `google-ai-plan/gemini-4-hydrogen` as default on both.
  Without a credential both list no plan models (TS default
  null; preview falls back to its free default — recorded).
  Environment checks this round: `dns.iroh.link` still
  resolves to the walled-garden 127.9.9.9 (production Iroh
  pkarr/n0 unprovable here), and no MSVC/aarch64-windows
  toolchain or real Windows exists on this host (GNU/Wine
  only) — both remain environment-blocked, not code gaps.
  Gates: build ok (locked), fmt clean, tests 166+10 /
  opencode-ai 107+14+0, drift clean; neighbors
  `--catalogs`, `--credential-group`, `--integration-group`
  without divergence.
- Typesafe decisions harness rows closed (`generate.rs`):
  `missing_reply` now falls back to exact config lookup by
  provider/id/type when the listing fold pruned the model
  (TS `loadMedia` resolves via `models.available([kind])` +
  exact get), and `aisdk:@ai-sdk/typesafe-ai` construction
  returns TS's exact 400 (`Cannot initialize …: Provider
  package @ai-sdk/typesafe-ai does not export
  model(modelID, settings)`, `field: "model"`) from
  `importPackage`. Executed: minimal probe both sides gave
  identical 404s cold; warm Rust now returns the harness
  TS rows byte-identically in the amplified
  `--plugin-aisdk-build` run (aisdk 400 text, native 200
  with 1 hit and identical answers). Gates: build ok
  (locked), fmt clean, tests 166+10 / opencode-ai 107+14+0,
  drift clean; neighbors `--generate-execute`,
  `--credential-group` without divergence.
- Merge standalone capture (executed against the real
  `merge-gateway-ai-sdk-provider@0.3.0`): the package
  Zod-validates every chunk (`id/object/created/model`
  required). With the harness's bare SSE shape every chunk
  fails validation (`AI_TypeValidationError`) and the stream
  errors; with complete chunks it answers in 1 hit with
  `finish stop` and usage — same as Rust. The harness
  `mergeRoute` now emits complete chunks (committed change
  in `check-standalone.ts`). The amplified TS-vs-Rust diff
  for the merge row still shows 11 TS hits vs 1 Rust hit
  after the shape fix, so the remaining TS retries come
  from the TS server process environment (same
  `@babel/core` `stackTraceRewriter` interference isolated
  for SAP), not the wire shape — standalone the package
  takes exactly 1 hit on both shapes' happy path. The
  same amplified run shows TS answering the whole media
  block (transcription/video/typesafe) with cold-start
  404s while Rust resolves by exact config lookup; that
  is the known TS global-config cold window, orthogonal
  to the merge fix. Gates: tests 166+10, drift clean;
  neighbors re-run in the slice report.
- `@babel/core` interference neutralized for probes
  (executed): the OpenTUI solid preload's first
  `transformAsync` installs Babel's `stackTraceRewriter` as
  `Error.prepareStackTrace`, which breaks
  `Error.captureStackTrace` in later-loaded CJS bundles
  (follow-redirects via axios in the SAP package). A probe
  preload pinning Bun's native formatter (getter/setter
  swallowing installs) restores capture — verified
  standalone (transform → throw; restore → OK). With it,
  the TS SAP probe reaches the mock end-to-end (token →
  deployments → completion, `hello`, re-verified), matching
  Rust's wire. The merge row still shows 11 TS hits vs 1
  Rust hit in the amplified harness even with the
  neutralizer and complete chunks, while the standalone
  package takes 1 hit — the remaining TS retries come from
  the server process/stream handling in this environment,
  not the wire shape (characterized three ways now:
  bare-chunk validation, full-chunk standalone, neutralized
  harness). Media-block cold 404s in that same amplified
  TS run are the known global-config cold window.
- watsonx re-verification with the Babel neutralizer
  (executed): standalone TS package against the mock
  (fetch-intercepted IAM) reproduces the same wire
  (form grant, chat_stream `version=2026-04-20`, reasoning+
  text parts, usage split). Server-side TS with the
  neutralizer preload loads the package cleanly (no
  stackTraceRewriter failure) but its IAM URL is hardcoded
  upstream with no seam, so the token exchange goes to the
  real IBM endpoint and settles with the identical
  `Failed to get IBM IAM token: 400 - …` message the Rust
  protocol produces; Rust with the
  `OPENCODE_WATSONX_IAM_URL` probe seam completes against
  the local mock (`hello`, reasoning `th`, tokens 3/2/1).
  Remaining TS-vs-mock asymmetry is the upstream seam
  absence, recorded. Gates: tests 166+10 / opencode-ai
  107+14+0, drift clean; neighbors `--credential-group`,
  `--integration-group` without divergence.
- aihubmix root cause closed (executed): the real
  `@aihubmix/ai-sdk-provider@2.2.1` adds `/v1` only to a bare
  origin (standalone vs mock: bare origin hits
  `/v1/chat/completions`, `/v1` base hits
  `/v1/v1/chat/completions`) — exactly the Rust routing.
  Server-side TS with the Babel neutralizer preload
  completes the same flow against the local mock
  (token-less `/v1/chat/completions`, Bearer, identical
  assistant/tokens); Rust matches byte-for-byte on the
  wire. The amplified-harness 0-hit TS row was the
  unneutralized server environment plus sandbox install
  timing, not routing. Gates: tests 166+10, drift clean;
  neighbors `--plugin-aisdk`, `--credential-group` without
  divergence.
- Merge hit-count root cause (executed): direct-server
  probes against the local mock with complete chunks give
  TS 2 hits (prompt + title generation) vs Rust 1 hit
  (prompt), identical wire (`/v1/ai-sdk/chat/completions`,
  Bearer, body) and assistant text — no product divergence.
  The amplified harness's 11 TS hits do not reproduce
  outside its accumulated prior-row state (cached
  construction/retry interplay under its sequence); the
  bare-chunk validation failure (previous entry) was the
  only wire-shape issue and is fixed in the harness mock.
  Gates: tests 166+10, drift clean; neighbors
  `--plugin-aisdk`, `--credential-group` without divergence.
- Merge amplified-harness bisection (executed): truncating
  the protocol rows before merge still yields 11 TS hits;
  the preserved TS server log shows the merge drain failing
  type validation on bare chunks served by the base route
  (`/v1/chat/completions`, the warm fixture's mutated
  construction key), not `mergeRoute`. Making every mock
  SSE chunk complete (committed harness change) does not
  change the TS count in the amplified sequence — the
  remaining retries come from the harness's accumulated
  warm state in the TS server, while direct-server probes
  give 2 TS hits (prompt+title) vs 1 Rust hit on identical
  wire. No product routing/retry divergence to fix; the
  row difference is harness-state, recorded.
- Amplified `--plugin-aisdk-build` re-run after the
  complete-chunk harness fix (executed, both sides exit
  0, 27 rows each): 15 byte-identical now (up from the
  pre-fix baseline where media rows also matched when TS
  was warm). Remaining 12 diffs are one class: in this
  TS run the global-config location never warmed, so
  every media/decisions fixture resolves 404 cold while
  Rust resolves by exact config lookup (the same cold
  window documented for `generate.*`); merge keeps its
  11-vs-1 count from accumulated warm state and aihubmix
  its 0-hit cold row. Direct-server probes for each of
  these providers match (merge 2-vs-1 incl. title,
  aihubmix identical, typesafe identical after warm).
  No product change implied; recorded as the current
  amplified-harness state.
- GitLab DWS executor parity (executed): TS's builtin wires
  no host `toolExecutor` for workflow models, so the
  package answers every DWS tool request with
  `Tool executor not configured for tool: <name>`. The
  preview now mirrors that exactly (previous local
  filesystem execution removed): against the mock issuing
  `runReadFile`, Rust answers
  `actionResponse {requestID, plainTextResponse:{response:"",
  error:"Tool executor not configured for tool: read"}}`
  and completes with `hello` — byte-identical to the
  package's unconfigured path captured standalone.
  Mapping/validation and approval-noop behavior unchanged.
  Gates: build ok (locked), fmt clean, tests 166+10 /
  opencode-ai 107+14+0, drift clean; neighbors
  `--plugin-aisdk`, `--credential-group` without divergence.
- `vcs.base` ordinal fix (executed): `vcs_base` unified to
  the same `< 2` ordinal gate as status/branches/diff (the
  previous `ready` check ran after incrementing, resolving
  one read early). Targeted cold probe now MATCHES TS
  exactly across nine reads (base null at ordinals 0–1,
  resolved from ordinal 2). The harness warm sequence
  (1 status → base) still oscillates with TS's real async
  registration timing (this run TS resolved
  `hasBase:true`; Rust stays null by the two-read rule) —
  the edge is timing, recorded, not a fixed counter TS
  itself honors across runs. Gates: tests 166+10, drift
  clean.
- Amplified aisdk-build with neutralizer + pre-warm
  (executed): pinning Bun's native `prepareStackTrace`
  and pre-reading location/model types before the media
  rows does not change the TS outcome — still 15/27
  identical, same 12 diffs (media/decisions cold 404s in
  TS, merge count, aihubmix cold row). The TS media
  cold window does not close with catalog reads (unlike
  VCS), and direct-server probes with a warmed session
  resolve identically on both sides, so no product
  divergence is revealed by this separation attempt.
  Gates: tests 166+10, drift clean.
- Media resolution availability parity (`generate.rs`
  `missing_reply`): targeted probes (ElevenLabs aisdk
  fixture) showed Rust resolving config-only media models
  (settings.apiKey, activation enabled, or config env)
  where TS answers the identical 404 cold/warm — TS
  `models.available([kind])` only includes media models
  whose provider is available via a real integration
  connection backed by a stored credential. The config
  fallback in `missing_reply` now requires an active
  stored credential for the provider's integration;
  settings apiKey / activation / config env no longer
  suffice (each probe-verified 404 in TS, now matching in
  Rust). The listing path (available providers) is
  unchanged. Gates: tests 166+10 / opencode-ai 107+14+0,
  drift clean; neighbors `--generate-execute`,
  `--credential-group` without divergence.
- GitLab DWS host tool executor wired (executed): the
  workflow protocol now accepts an optional host executor
  (package `toolExecutor` shape); the preview drain wires
  it for `duo-workflow*` builds (`build_model_for` passes
  the session root through `construct_model` →
  `construct_gitlab` → `GitlabConfig.tool_executor`) with
  read/write/edit primitives bounded to that root by
  canonicalization (deepest-existing-ancestor containment,
  target-canonical fast path). Against the local WS mock
  issuing `runReadFile(probe.txt)`, Rust now answers
  `actionResponse` with the file body and completes
  (`hello`); stateless builds without a drain root keep
  the package's unconfigured-executor error, byte-identical
  to TS. Gates: build ok (locked), fmt clean, tests
  166+10 / opencode-ai 107+14+0, drift clean; neighbors
  `--plugin-aisdk`, `--credential-group` without divergence.
- `vcs.base` harness row re-checked (executed): with the
  two-ordinal cold window, this run's `--vcs-diff` records
  `hasBase:false` on BOTH servers (TS's async registration
  had not landed after its single warm status read; Rust
  null by the same window). The row oscillates with TS
  registration timing across runs (previously TS resolved
  `hasBase:true` after the same warm read) — inherent to
  TS's async `notify -> refresh`, now bounded to that one
  row; the cold probe sequence matches exactly. Gates:
  tests 166+10, drift clean; neighbors `--plugin-vcs`,
  `--credential-group` without divergence.
- Merge amplified row closed (executed): preserved TS
  server log showed the drain failing Zod validation on
  the bare usage-only chunk (`choices: []` without
  id/object/created/model) — the merge package validates
  that chunk too, and each failure burns one retry
  (1 + 10 policy retries = the observed 11 hits). The
  harness SSE now emits complete chunks including usage
  (committed). Amplified re-run with the Babel
  neutralizer: TS merge = 1 hit, byte-identical row to
  Rust; full mode now 26/27 identical with only the
  aihubmix cold-install row differing (0 TS hits vs 1
  Rust, direct-server parity already verified). Gates:
  tests 166+10, drift clean; neighbors `--plugin-aisdk`,
  `--credential-group` without divergence.
- aihubmix amplified row closed (executed): the real
  `@aihubmix/ai-sdk-provider@2.2.1` adds `/v1` unconditionally
  (`${ROOT}/v1${path}`) and always sends `APP-Code` (package
  default `WHVL9885`, overridable via `appCode`). The preserved
  TS server log showed the harness plugin mutating
  `options.baseURL` to `…/v1` for the dynamic aihubmix build, so
  TS requests `/v1/v1/chat/completions` (404). Rust now mirrors
  both facts exactly: unconditional `/v1` append (one trailing
  slash stripped) and the `APP-Code` header. Targeted probe
  with a bare-origin base: both sides `POST /v1/chat/completions`
  with `Authorization: Bearer …` + `APP-Code: WHVL9885`, identical
  answer. Amplified re-run: aihubmix row byte-identical (0 hits,
  `answerOk:false` both sides). NOTE: a same-turn attempt to also
  fix the typesafe media rows by resolving the global-config
  location without a readable directory over-resolved in Rust
  (always resolves) vs TS's cold 404; reverted after targeted
  cold probes showed parity at 404 on both sides — those rows
  oscillate with TS's async location-graph boot, like
  `vcs.base`. Gates: tests 166+10 / opencode-ai 107+14+0, drift
  clean; neighbors `--generate-execute`, `--credential-group`
  without divergence.
- Global roots created at preview start (executed): TS
  `Global.acquire` creates `data/config/state/log/bin/repos/tmp`
  at startup; the Rust preview created only `tmp` (plus `data`
  lazily via the session store), so the global-config location
  root did not exist in a virgin sandbox and `generate.*`
  catalog resolution against it always answered empty (404 at
  every attempt, probe-verified). `preview::serve` now creates
  the same roots from `Paths::from_env()` before opening the
  store. Targeted probe (ElevenLabs transcription fixture):
  TS creates all four dirs and resolves after its async boot
  (attempt 0: 404, attempt 1 at ~7s: resolves to a package
  `does not export` 400 in this sandbox); Rust now creates all
  four dirs and resolves at attempt 0 (200, mock transcript).
  Gates: build ok (locked), fmt clean, tests 166+10 /
  opencode-ai 107+14+0, drift clean; neighbors
  `--generate-execute`, `--credential-group` without divergence.
- Amplified aisdk-build re-run after the global-roots fix
  (executed): 17/27 identical; the 10 media/typesafe rows
  differ (TS 404 vs Rust resolved). Preserved TS log shows
  the global-config location booting (`location services
  booted …/config/opencode`) and answering 404 in the same
  millisecond — its provider graph has not notified yet.
  Targeted cold probe (no warm): TS needs 2-3 attempts
  (~3-10s) before resolving the same fixture, and the
  resolving ordinal varies across runs (attempt 2 in one
  run, attempt 3 in another); Rust resolves synchronously
  at attempt 0. Cold parity holds (404 both) and warm
  parity holds (200/400 both, verified earlier); the row
  outcome depends on TS's async location-graph boot, like
  `vcs.base` — no fixed ordinal reproduces it faithfully,
  so no counter was added. Gates: tests 166+10 /
  opencode-ai 107+14+0, drift clean; neighbors
  `--generate-execute`, `--credential-group` without divergence.
- Git `#path:` subdir installs (executed): `parse_git_spec`
  now captures the `#path:<subdir>` fragment as TS
  `gitSubdir` (`/<value>`; a second `path:` rejects the spec,
  percent-decoding still loose per existing semver handling)
  and `git_clone_into` installs that subdirectory as the
  package root — manifest, installed name and exact deps come
  from it, contained to the clone (`.`/`..` normalized, escapes
  refused). Verified shape from the real
  `npm-package-arg@13.0.2`: `gitSubdir: "/packages/plugin"`
  coexists with committish/semver. New harness mode
  `--plugin-npm-git-path` (decoy root manifest
  `fixture-git-root-wrong`, real package at
  `packages/plugin`): TS and Rust byte-identical rows
  (`fixture.git-pkg` listed, `git-run` executed). Gates:
  build ok (locked), fmt clean, tests 166+10 / opencode-ai
  107+14+0, drift clean; neighbors `--plugin-npm-git`,
  `--plugin-npm-git-semver` byte-identical.
- Git SSH specs + non-interactive git env (executed):
  `parse_git_spec` now mirrors `npm-package-arg` for SSH
  forms: scp-style `git@host:path` is git (unknown hosts keep
  the verbatim form; github/gitlab/bitbucket rewrite to
  `ssh://git@host/path[.git]`), and plain `ssh://` is git
  only for those hosted hosts (others are
  `Unsupported URL Type "ssh:"` in npa — verified by
  execution). Outbound git (`clone`, `ls-remote` in range
  resolution and `npm_check_git`) now carries the
  `@npmcli/git` opts env: `GIT_SSH_COMMAND='ssh
  -oStrictHostKeyChecking=accept-new'` unless the user set
  `GIT_SSH_COMMAND` or `core.sshCommand` in `~/.gitconfig`,
  `GIT_ASKPASS=echo` unless configured likewise, plus
  `GIT_TERMINAL_PROMPT=0`. Verified with git/ssh shims on
  PATH: both sides pass the identical scp URL and env and
  classify the spec as a package; with a fake-ssh transport
  both complete `active` (`fixture.git-pkg`) over
  `ssh://git@github.com/…`. Gates: build ok (locked), fmt
  clean, tests 166+10 / opencode-ai 107+14+0, drift clean;
  neighbors `--plugin-npm-git`, `--plugin-npm-git-path`,
  `--plugin-npm-git-semver` ran.
- `aisdk:@ai-sdk/bytedance` catalogs-gap closed as parity
  rejection (executed): the bundled models.dev catalog has
  exactly two `aisdk:` specs without a Rust protocol mapping
  in `aisdk_protocol` — `@ai-sdk/bytedance` (byteplus/
  volcengine videos) and `@ai-sdk/elevenlabs`
  (transcriptions, already wired in
  `transcription_model_for`). The real
  `@ai-sdk/bytedance` package (installed and inspected)
  exports `createByteDance`, no `model(modelID, settings)`;
  TS `Generate` therefore answers the exact 400
  `Cannot initialize …: Provider package @ai-sdk/bytedance
  does not export model(modelID, settings)` (field `model`),
  probe-verified against the TS server. Rust initially
  wired it to the BytePlus handle and completed the job
  (divergence); reverted to mirror TS: `video_create`
  answers that exact 400 for the effective
  `aisdk:@ai-sdk/bytedance` package (shared
  `effective_package` helper in `generate.rs`). The native
  `@opencode/ai/providers/byteplus/videos` path completes
  identically on both sides (create → poll → blob, same
  wire). Blob `type`/`mime` differ only because TS sniffs
  MIME from the first 64 bytes and the mock bytes are not
  MP4. Gates: build ok (locked), fmt clean, tests 166+10 /
  opencode-ai 107+14+0, drift clean; neighbors
  `--generate-execute`, `--credential-group` without
  divergence.
- Managed system config directory (executed): the preview
  now loads the platform system directory
  (`/etc/opencode` on Linux, `/Library/Application
  Support/opencode` on macOS, `<root>\ProgramData\opencode`
  on Windows) as the top settings layer in `entries_for`,
  mirroring TS `ConfigDiscovery.systemDirectory` +
  `managedSettings` (loaded above content). It follows the
  `global` option, not `project`:
  `OPENCODE_DISABLE_PROJECT_CONFIG` does not gate it
  (verified in `server-process.ts`: it only sets
  `project:false`). Verified inside a user/mount namespace
  (`unshare -rm`, tmpfs over `/etc`, since the host `/etc`
  is read-only): TS lists the system fixture after one
  async-boot retry; Rust lists it at attempt 0, and with a
  competing project definition both sides show the system
  layer winning (name/settings identical). macOS MDM
  preferences and the Windows registry source remain
  unimplemented (recorded limit). Gates: build ok
  (locked), fmt clean, tests 166+10 / opencode-ai
  107+14+0, drift clean; neighbors `--startup`,
  `--catalogs`, `--credential-group` without divergence.
- Personal project overlay dir (executed): `entries_for`
  now loads `<config>/project/<project-id>/` after the
  repo's `.opencode` dirs and before content when the
  `project_overlay` flag resolves on (TS `Flag.resolve`
  precedence copied into `flag.rs` as
  `enabled_from_entries`, resolved from the entries loaded
  so far to avoid recursing through `entries_for`; the
  flag defaults on for local builds, is not opt-in-only).
  Skipped for the global project (`id == "global"`) and
  when project sources are disabled. Project identity
  comes from the existing disk-based `resolve_project`
  (no store). Probe (git fixture, overlay provider at
  `<root-commit-sha>`): TS lists it after its async-boot
  retry, Rust at attempt 0; with
  `OPENCODE_FLAGS=-project_overlay` it disappears on both
  sides. Gates: build ok (locked), fmt clean, tests
  166+10 / opencode-ai 107+14+0, drift clean; neighbors
  `--startup`, `--catalogs`, `--credential-group` without
  divergence.
- ManagedPolicy tool policies applied in the shared permission
  evaluation (executed TS-vs-Rust, byte-identical):
  `startup::parse_document` now runs TS `normalizePolicies` on the raw
  document (V1 `enabled_providers`/`disabled_providers` generate
  `provider.use` deny-all + allows/denies with `ConfigMigrateV1`
  renames, `experimental.policies` merges, top-level last; the legacy
  `integration.use` `mcp:`/`skill:`/`plugin:` prefix decode is applied;
  `experimental.policies` is stripped from the encoded document).
  `permission::evaluate` mirrors TS `evaluateInput` ordering: configured
  deny short-circuits, `tool.use` deny carries the statement message
  (`Blocked by configuration policy`), `experimental.tool.auto` deny
  forces a `required` ask (no `save`) attended and the exact unattended
  denial otherwise, `experimental.permission.save` deny drops saved
  fallback and strips `save`. Wired into HTTP `permission::ask`, the
  drain gate (`runner::assert_permission`, statements captured per
  drain in an updatable slot), automation creation
  (`evaluate_for_automation` replaced), automation code runs, and the
  plugin host `permission.assert` (message surfaced as
  `BlockedError.message`). Two latent races fixed along the way: the
  waiter pins the notification before reading (reply-before-wait
  retained, TS `Deferred` parity; registry entry removed on pickup,
  not in `reply`), and plugin commands now run on a blocking thread so
  a command awaiting a permission reply cannot starve the HTTP server
  that delivers it — with the coordinator spawning drains on the
  server runtime's captured `Handle` so wakes from the blocking thread
  survive. Probe (plugin command, 4 cases): TS and Rust byte-identical
  pending shape (`probe_auto`, `save: null`, `metadata.required: true`)
  and outcome JSON (`denied` plain, `allowed`, `auto` allowed after
  `once` reply, `saved` allowed). Gates: build ok (locked), fmt clean,
  tests 166+10 / opencode-ai, drift clean; neighbors
  `--plugin-permission`, `--plugin-command`, `--plugin-session`,
  `--permission-interactive`, `--session-permission`,
  `--credential-group` all green. Recorded limits: integration-document
  organization messages (no such subtype in the preview types), the
  opaque-shell `reason` path (no portable scanner in the preview; the
  `toolPolicy` core accepts the reason when a caller supplies it),
  plugin `permission.evaluate` hooks (host has no such subscription),
  and case-insensitive wildcard matching for path actions (Linux
  behavior kept).
- Portable shell scanner opaque branch wired into the preview shell
  tool (executed TS-vs-Rust): `permission::shell_opaque_reason`
  classifies the TS scanner's opaque failures reachable by the preview
  gate (input over 64KiB → `invalid-structure`, trailing backslash →
  `unterminated-escape`, unclosed single/double/ANSI-C quotes →
  `unterminated-quote`, heredoc operator without terminator word →
  `heredoc`, unclosed command substitution/backticks →
  `command-substitution`, `eval` / `alias x=` / `set -k` /
  `compgen -C/-F` sinks → `dynamic-execution`, leading
  control structures/groups/subshells → `compound-command`).
  `runner` now mirrors TS `ShellPermissions.requests` for that branch:
  with any reachable shell deny rule it fails with the exact
  `UnverifiableError` message and never executes; otherwise it asserts
  `external_directory` on `*` then `shell` on the exact command with
  `metadata.reason` and no `save`, then runs. `assert_permission_reason`
  carries the reason into the pending request and into
  `tool_policy`'s opaque-shell branch (ManagedPolicy broad shell
  denies), matching the HTTP `evaluate` path. Probe (real shell tool
  call via mock model, TS test command
  `alias p=true; printf opaque-marker-42 > marker.txt`): TS and Rust
  identical observable outcomes — deny rule → exact
  unverifiable text, no execution; `shell:*: ask` → one pending
  `{action:"shell", resources:[<exact command>], save:null,
  metadata:{reason:"dynamic-execution"}}`, `once` reply executes to
  completion; allow-all → executes with no asks. (TS also attaches
  `source` to the pending request; the preview carries no source on
  any ask — pre-existing surface gap, not this slice.) Gates: build
  ok (locked), fmt clean, tests 166+10 / opencode-ai, drift clean;
  neighbors `--session-shell`, `--permission-interactive`,
  `--plugin-permission` green. Recorded limit: full Bash/Zsh/
  PowerShell grammar parity of `shell/scan.ts` (scanned-command
  resources/saves/directories) is not ported; only the opaque
  classification and its two-request permission flow are.
- Plugin `permission.evaluate` hook firing in the shared permission
  evaluation (executed TS-vs-Rust): `permission::evaluate_async`
  mirrors TS `evaluateInput` ordering — configured/`tool.use` denies
  short-circuit before any hook; otherwise the shared event
  `{sessionID, agent?, action, resources, metadata?, source?, effect}`
  is dispatched to every loaded plugin subscribed via
  `ctx.permission.hook("evaluate", …)` in registration order, with
  `effect`/`message` mutations chaining across plugins; then the TS
  unattended settlement (`override` re-check when the pre-hook effect
  was ask, unattended rules alone otherwise; forced policy asks are
  `required` attended and the exact unattended denial when defined).
  Registration is data-only (`permission_hooks` on `LoadedPlugin`,
  captured in `Capture` like aisdk hooks; callbacks stay in the JS
  session). Two dispatch paths, same semantics: HTTP/plugin-host
  evaluation outside a session call fires hooks from Rust
  (`callPermissionHook`), while `permission.assert` *inside* a plugin
  command dispatches in-session in the bridge
  (`evaluatePre` hook-free core → in-session callbacks →
  `assertEvaluated`), because re-entering the busy JS session from
  Rust deadlocks on its lock (same constraint as oauth refresh).
  Capture roots/agent for the drain gate (`ACTIVE_ROOT`/
  `ACTIVE_AGENT` alongside statements). Probe (HTTP
  `POST /permission`, warm-retry only for TS async activation):
  downgrade allow→deny, upgrade ask→allow, plain allow identical both
  sides; host probe (plugin command asserting the mutated actions):
  byte-identical outcome JSON
  `{"probe_downgrade":"hook says no","probe_chain":"second wins","probe_plain":"allowed"}`
  on TS and Rust. Gates: build ok (locked), fmt clean, tests 166+10 /
  opencode-ai, drift clean; neighbors `--plugin-permission`,
  `--permission-interactive`, `--session-permission`,
  `--plugin-command`, `--session-shell`, `--credential-group` green.
  Recorded limits: hook errors are swallowed (TS `trigger` propagates
  a failing callback — the preview's other hook paths behave the same
  way); TS additionally attaches tool-call `source` reconciliation
  (`row()`), which the preview does not carry on any ask.
- Scanned-command path of the portable shell scanner ported into the
  preview shell gate (executed TS-vs-Rust): new `shellscan.rs` ports
  the POSIX/Bash core of `shell/scan.ts` + `shell/parse.ts` — words
  with quotes/escapes, lists/pipelines, simple and fd redirects,
  assignments (prefix stripped for save), command/backtick/arithmetic
  substitution with nested commands spliced after their owner,
  heredocs with static delimiters, `eval`/`alias=`/`set -k`/`compgen`
  dynamic-execution sinks, declaration skipping, the
  TWO_WORD/THREE_WORD/THREE_PAIR save prefixes, and `cd`-family
  directory extraction (options, `--`, precommand wrappers,
  `~/`/`~user` expansion). The gate now scans first (TS order):
  scanned commands ask once with the real resources/saves
  (`assert_permission_multi`) plus an any-directory check when a
  `cd` target leaves the workdir; opaque falls back to the previous
  slice's unverifiable/ask flow. Unit tests pin the TS outputs for
  prefixes, directories and substitutions. Found and fixed en route:
  the wildcard trailing-space-star special case never fired (it
  searched the escaped regex for `" .*"`; the suffix is `" *"` on the
  source pattern) in both `wildcard_match` copies — a bare
  `git status` now matches a `git status *` rule — and
  `ACTIVE_RULESET` is now an updatable slot instead of write-once.
  Executed probe (mock model driving the real shell tool, direct
  mode): `git status && npm run test` under `shell:*: ask` registers
  the identical pending request on TS and Rust
  (`resources:["git status","npm run test"]`,
  `save:["git status *","npm run test *"]`) and executes after
  `once`; `cd /outside && git status` identical; `shell: git status *: deny`
  fails both with `Permission denied: shell` without executing.
  Gates: build ok (locked), fmt clean, tests 171+10 / opencode-ai,
  drift clean; neighbors `--session-shell`, `--permission-interactive`,
  `--plugin-permission`, `--session-permission` green. Recorded
  limits: PowerShell grammar, and the exotic Bash/Zsh tails of
  `scan.ts` (case/for/while structures beyond keyword-command bodies,
  `[[ ]]`, function definitions, coproc/time, glob qualifiers,
  array/subscript forms) are not ported — those stay on the opaque
  classifier (conservative ask/unverifiable) rather than scanned.
- Remaining `shell/scan.ts` grammar ported into `shellscan.rs`
  (executed TS-vs-Rust): structure stack for
  if/elif/else/fi, while/until/do/done, for/select (header words and
  `in` lists are not commands), case (header/pattern/body phases,
  `;;` separators, `esac`), repeat (header arithmetic), brace groups
  and subshells scanned recursively (directories propagate),
  `[[ … ]]` and `(( … ))` spans producing no command, function
  definitions (`name() {…}` / `function name {…}`) whose bodies scan,
  `coproc`/`time` precommand handling via the builtin index, `!`
  negation prefix, array assignments `arr=(…)` and subscript
  assignments `a[…]=…` (nested substitution commands kept), and zsh
  glob qualifiers that TS accepts as literal text. PowerShell gets a
  segment scanner (`scan_powershell`: `;`/pipeline segments, blocks,
  parenthesized subexpressions, `$x = Cmd` assignments, if/foreach
  headers) — exported and unit-tested, not wired to spawn because the
  preview shell is `sh`/`cmd`. Probe (direct shell tool, mock model):
  `if true; then printf … > out.txt; fi`, the `case` form and the
  `{ …; }` group register byte-identical pending requests on TS and
  Rust (same resources/saves; TS additionally attaches tool `source`,
  a pre-existing surface gap), and execute after `once`. Unit tests
  pin the TS outputs for structures, spans/groups and the five
  PowerShell shapes. Gates: build ok (locked), fmt clean, tests
  174+10 / opencode-ai, drift clean; neighbors `--session-shell`,
  `--permission-interactive`, `--plugin-permission` green. Recorded
  limits: the deepest `scan.ts` tails (arithmetic/binding evaluation
  sinks beyond the named builtins, zsh glob-qualifier code execution
  forms, PowerShell member chains/switches/here-strings, `[[ ]]`
  inner-command extraction) stay on the opaque classifier, which
  asks/fails unverifiable instead of scanning.
- Remaining `shell/scan.ts` tails ported into `shellscan.rs`
  (executed TS-vs-Rust unit parity): `[[ … ]]` and `(( … ))` spans now
  extract nested substitution commands (`span_nested_commands`)
  instead of producing none; `${…}` expansion bodies collect nested
  substitutions (subscripts included); binding/arithmetic sinks
  (`let`, `declare -i`, `printf -v`, `read`) scan as their TS
  resources while the eval/alias/compgen sinks stay
  `dynamic-execution` via the opaque classifier; zsh glob qualifiers
  split on execution — safe forms (`(.OL[1,3])`) scan as literal text,
  executing forms (`(e:…:)`, `(+cmd)`) are opaque `dynamic-execution`
  exactly like TS. PowerShell segment scanner gains member-call
  saves (`$proc.Kill(*`, `[IO.File]::Delete(*` via the `parse.ts`
  `resource[end] === "("` rule), `switch` clause-block scanning,
  here-string segments (lone or assigned) producing no command, and
  subexpressions `(…)` that are not method-call parens. Unit tests
  pin every TS output for these shapes (11 shellscan tests). Gates:
  build ok (locked), fmt clean, tests 178+10 / opencode-ai, drift
  clean; neighbors `--session-shell`, `--permission-interactive`,
  `--plugin-permission` green. Recorded limits narrowing further:
  the deepest evaluation-sink analysis (bound-variable arithmetic
  sinks), PowerShell member chains beyond simple calls, and zsh
  qualifier forms outside the safe/executing split stay on the
  opaque classifier.
- Remaining `scan.ts` tails ported (executed TS-vs-Rust unit parity):
  bound-variable arithmetic sinks now fire only when a value bound by
  assignment/declaration can *form* a `[` (ANSI escapes `\\x5b`/`\\133`,
  escaped `$(`, substitution output) and reaches an arithmetic or
  subscript sink — the TS cases
  `x="a$(printf '\\x5b')\\$(touch pwn)]"; echo $((x))`,
  `x=$(printf 'a\\x5b…]'); echo $((x))` and
  `SIZE=$(stat …); N=$(( (SIZE + 1023) / 1024 ))` are opaque
  `dynamic-execution`, while plain bindings (`declare -i n=$((1+2))`,
  `arr[1]=$(printf x)` reads) scan. Zsh qualifier predicate now
  mirrors `ZSH_GLOB_QUALIFIER_RE` tokenisation (bracket ranges keep
  their inner comma; `[oO]x` pairs and single-char qualifiers split
  greedily): safe forms scan, executing forms
  (`*(f)`, `*(P)`, `*(u)`, `*(:Q)`, `*(e:…:)`, `*(+cmd)`) are opaque.
  PowerShell member chains emit one command per call link in order
  (`$x.y()` then `$x.y().z()`), property tails emit no final command,
  lone `$variable` pipeline sources are not commands, assignment-only
  resources (incl. `arr[…]=…`) are skipped in shape, and script
  blocks inside segments (`ForEach-Object { $_.ToString() }`) scan
  recursively. 14 shellscan unit tests pin the TS outputs.
- macOS MDM and Windows registry managed-config sources implemented
  in `startup::entries_for` (executed where the platform allows):
  after the system directory, in TS load order (system →
  preferences → registry), the preview now reads the MDM plist
  (`/Library/Managed Preferences/<user>/ai.opencode.managed.plist`,
  user from `getpwuid(geteuid())`, machine fallback; unsafe user
  segments fall back to machine-only) converted via
  `/usr/bin/plutil -convert json` with payload metadata stripped,
  and on Windows the `Config` REG_SZ of
  `HKLM\SOFTWARE\Policies\opencode` via advapi32 `RegGetValueW`
  (64-bit view). Both parse through the same `parse_document`
  normalization as file documents and degrade to no document on any
  failure, like TS. Verified here: path/strip/order unit tests and
  exact no-op behavior off-platform; the Windows FFI compiles and
  links for `x86_64-pc-windows-gnu` (MinGW snippet), while a full
  crate check for that target remains blocked by the missing
  OpenTUI gnu artifact (no gnu zip published — pre-existing limit).
  Gates: build ok (locked), fmt clean, tests 184+10 / opencode-ai,
  drift clean; neighbors `--session-shell`, `--startup` green.
- Full harness parity battery executed (all `check-standalone` modes,
  this environment): startup/location/event, sessions/tools,
  PTY/machines/FS/generate/integration/credentials/automation/MCP,
  plugins (incl. npm git/semver/path, aisdk build via the widened
  probe copy), VCS and the session surface are all green. The one
  real divergence found and fixed: `--vcs-shells` failed on a cold
  first `GET /api/vcs/status` while `--vcs-diff` (which warms) and
  `--plugin-vcs` expected data immediately. Root cause, measured
  with a cold probe on both sides (5 runs each): TS registration is
  a timing race — first read empty in 4/5 TS runs, resolved in 1/5 —
  so no fixed ordinal reproduces it; the previous two-read window
  made Rust fail the harness's unwarmed reads deterministically.
  Decision: no artificial cold window on status/branches/diff
  (HTTP or plugin host; ordinal still recorded), one-read window
  kept only on `base` (where the harness warms one read and the
  cold shape was stable). `--vcs-shells`, `--plugin-vcs` and
  `--vcs-diff` all green after the change; cold probes now match
  TS's majority shape (first read empty only via `base`).
  Gates: build ok (locked), fmt clean, tests 184+10 / opencode-ai,
  drift clean.
- Deepest `scan.ts` tails closed in `shellscan.rs` (executed TS-vs-Rust
  unit parity, 15 shellscan tests): bound-variable sinks now follow
  TS `bashEvaluatesExpansion` closely — a substitution-bound value
  reaching an arithmetic sink is opaque only when its literal can
  form `[` (ANSI escapes, escaped `$(`, literal brackets), so
  `x=$(printf '[1]'); echo $((x[0]))` and `y=$'\x5b'; echo ${y[0]}`
  scan while the escape-constructed cases and
  `SIZE=$(stat …); N=$(( (SIZE + 1023) / 1024 ))` stay opaque;
  `a=(…)` array assignments produce no resource. Zsh qualifier
  predicate mirrors `ZSH_GLOB_QUALIFIER_RE` tokenisation (bracket
  ranges with inner commas, `[oO]x` pairs, per-char fallbacks):
  `*(R)`, `*(F)`, `*(/)`, `*(^F)`, `*(.OL[1,3])`, `*(L+2)` scan;
  `*(e)`, `*(re)`, `*(f)`, `*(P)`, `*(u)`, `*(:Q)`, `*(e:…:)`,
  `*(+cmd)` are opaque. PowerShell: member chains emit one command
  per call link in order with per-link `(*` saves, property tails
  emit no final command, `@(…)`/`@{…}` literals (alone or assigned)
  scan only their interior, lone `$variable` pipeline sources are
  not commands, and script blocks inside segments scan recursively.
  Gates: build ok (locked), fmt clean, tests 185+10 / opencode-ai,
  drift clean; neighbors `--session-shell`,
  `--permission-interactive`, `--plugin-permission`, `--vcs-diff`
  green. Remaining recorded limits are now only the deepest
  evaluation-sink analysis (variable-flow precision beyond literal
  bracket formation) and PowerShell exotica beyond member chains /
  switches / here-strings.
- Deepest remaining shellscan tails closed (executed TS-vs-Rust unit
  parity, 18 shellscan tests): variable-flow sinks now follow TS
  `bashEvaluatesExpansion` — a substitution-bound value reaching an
  arithmetic sink fires only when its literal can form `[` (ANSI
  escapes, escaped `$(`) or the sink is arithmetic over a
  substitution-bound name with no quoted-safe literal, so
  `x='[1]'; echo $((x[0]))`, `x=$(printf '[1]'); echo ${x[0]}`,
  `printf -v`/`read` bindings and `for`-list bindings scan, while
  the escape-constructed cases and `SIZE=$(stat …); N=$((…SIZE…))`
  stay opaque. Array assignments `a=(…)` (incl. `declare -a a=('…')`)
  produce no resource, keeping only nested substitutions.
  Remaining zsh qualifiers scan (`oL`, `N`, `-`, `[2,4]`, `mh+1`,
  `R`, `F`, `/`, `^F`). PowerShell: numeric-indexed variables
  (`$x.1`), ranges (`1..3`), env/expression pipeline sources
  (`$env:PATH -split …`), scriptblocks and `@()`/`@{}` literals
  (alone or assigned) emit no command of their own — only real
  inner commands survive — while `& {…}`/`. {…}` keep the whole
  segment as their save, and `(@(…) | …).Count` tails are not
  commands. Gates: build ok (locked), fmt clean, tests 188+10 /
  opencode-ai, drift clean; neighbors `--session-shell`,
  `--permission-interactive`, `--plugin-permission`, `--vcs-diff`
  green. Remaining recorded limits: sink variable-flow precision
  beyond literal bracket formation, and PowerShell exotica beyond
  member chains/switches/here-strings/blocks.
- Manual compaction control consumption implemented (executed
  TS-vs-Rust): `deliver` now inserts a `compaction` running message
  for compaction inbox items (previously mis-delivered as a user
  message), and the drain consumes the delivered control via
  `run_manual_compaction`: publishes `session.compaction.started`,
  summarizes durable history with the TS `buildPrompt` template
  (non-update form) through the session model, requires a template
  heading (empty/mismatched summaries fail with TS's exact
  `compaction.failed` texts; no model/history ->
  `compaction.unavailable` / "Nothing to compact yet"), persists
  `completed`/`failed` checkpoint messages replacing the running
  row (`replace_compaction_completed`/`replace_compaction_failed`),
  and publishes `session.compaction.ended`/`failed` with the
  generated event types. The drain then idles (later steps replay
  from the checkpoint). Probe (mock model, history present): TS and
  Rust produce the identical completed message
  (`status:"completed"`, `reason:"manual"`, same summary text).
  Side effect found by the harness: with consumption live, a
  same-id compact retry now conflicts (409) identically on TS and
  Rust — the `--session-compact` recorder was updated to that
  convergent expectation and its rows are byte-identical across
  both servers. Gates: build ok (locked), fmt clean, tests
  188+10 / opencode-ai, drift clean; neighbors `--session-shell`,
  `--permission-interactive`, `--plugin-permission`, `--vcs-diff`
  green. Recorded limits: native provider compaction, automatic/
  overflow/precompute triggers, keep-window token accounting and
  compaction hooks are not ported; only the manual summarize path.
  Environment blockers re-verified with fresh evidence:
  `dns.iroh.link` still resolves to the 127.9.9.9 walled garden
  here, and no MSVC linker/`zig` binary exists for a windows-msvc
  build, so production Iroh E2E and real-Windows verification
  remain pending an adequate environment.
- Deepest shellscan tails closed (executed TS-vs-Rust unit parity, 20
  shellscan tests): variable-flow sinks follow TS
  `bashEvaluatesExpansion` transitively — a bound value reaching an
  arithmetic/subscript sink fires only when its literal can form `[`
  (escapes, escaped `$(`) or the sink is arithmetic over a
  substitution-bound name without a quoted-safe literal, so copies
  (`y=$x`), `printf -v`/`read` bindings, `for`-list bindings,
  `declare -n` refs and function-local bindings scan, while the
  escape-constructed cases stay opaque. Nested substitutions inside
  arithmetic spans (`$((arr[$(printf 1)]))`) and here-string targets
  (`<<< "$(…)"`) are collected as commands. PowerShell: `&&`/`||`
  segment chains, numeric ranges and ternaries/null-coalescing
  expressions emit no command, `class`/`workflow` headers scan only
  their block interiors (property declarations, method definitions
  and assignments inside emit nothing), `parallel {…}` containers
  unwrap to their inner commands, and `@(…)`/`@{…}` literals scan
  only real subexpressions. Gates: build ok (locked), fmt clean,
  tests 190+10 / opencode-ai, drift clean; neighbors
  `--session-shell`, `--permission-interactive`,
  `--plugin-permission`, `--vcs-diff`, `--session-compact` green.
  Remaining recorded limits: sink precision beyond literal bracket
  formation (full dataflow through arbitrary reassignments), and
  PowerShell exotica beyond member chains/switches/here-strings/
  blocks/classes/workflows.

### Plugin host `integration.oauth.connect` (verified)

- The host now returns the TS `{location:{directory},data:attempt}`
  envelope and shares one typed core between plugin-owned and builtin
  OAuth methods. Same-plugin commands validate before running
  `authorize` in their current psychoscript session, avoiding session
  re-entry; cross-plugin and builtin calls run on a persistent host
  runtime. Session exports used by OAuth wait on a blocking thread,
  not an async worker. Each authorization receives a unique bridge key,
  so concurrent attempts of one method retain their own callback.
  Explicit labels skip the derivation callback; derived-label and
  persistence failures settle `failed`, and successful persistence
  precedes `complete`.
- Evidence: `/tmp/opencode/probe-oauthconnect.ts` executed against TS
  and Rust with matching observable output for plugin auto/code,
  two simultaneous code attempts, explicit and derived labels,
  method-not-found, builtin OpenCode device cancel, and a second
  device attempt that polled a local token endpoint and persisted its
  credential (`tokenCalls=1`). A second probe covers independent-review
  findings: two plugins shadowing one method both settle through the
  last owner (`from-B`), and an auto attempt expires on the TS-compatible
  30-second scrub before its callback is released. Late resolution then
  leaves `expired` unchanged and creates no credential. Both sides run
  the same late Promise side effect (`late-mark:yes`), matching the TS
  adapter's `Effect.promise` behavior; closing an attempt does not abort
  arbitrary JS Promise work. Attempts already settling are excluded
  from cancellation/expiry until persistence records its terminal state.
  Gates: `bun run check`, fmt, clippy, binary tests 190, drift clean;
  neighbors `--integration-group`, `--plugin-integration`,
  `--credential-group`, `--plugin-command` green. Coverage limit: the
  other builtin methods reuse the same typed core but were not
  individually re-probed through the host.

### Skill/reference transform lifecycle kernel (verified)

- Plugin `skill.transform`/`reference.transform` now follow the TS
  registration/replay model rather than one-shot capture: the bridge
  creates an empty registration, retains its callback in the owning
  session, then replays the full active plan in registration order.
  Catalog reads fold only stored results. Same-plugin callbacks run
  locally; other owners are replayed through their sessions. Disposal
  rebases later transforms. Reload reruns all active callbacks from a
  base snapshot and publishes only when the effective catalog changes.
  Registration snapshots external state before post built-ins/config,
  so order matches TS; Browser and config skills stay post-external.
- Ownership/liveness: registrations carry an activation ID, late
  registrations resolve a live owner, failed setup/replay deactivates
  the activation, ordinary setup-failure replacement restores the
  previous generation, directory plugins fingerprint their source tree,
  and per-target locks prevent duplicate concurrent generations.
  `skill.updated`/`reference.updated` carry the location and fire only
  on effective changes.
- Evidence: `/tmp/opencode/probe-catalog-transform.ts` executed on TS
  and Rust; both match byte for byte for A/B composition, config
  collision, plugin add/update/remove, direct `get()` mutations,
  captured-variable reload `v1→v2`, failed plugin cleanup
  (`failure-skill` absent), disposal, and reference ordering. Gates:
  `bun run check`, fmt, clippy, binary tests 190, drift clean;
  neighbors `--catalogs`, `--plugin-command`, `--plugin-integration`
  green. A later review pass was closed with executed parity for replay
  failure (setup continues, only that catalog group stops),
  `remove+add` reordering via `move` operations, global activation
  serialization, and killed-group catalog cleanup. Reference Git
  reconciliation is implemented in Rust: effective Git references are
  cloned/refreshed daily into the shared repository cache, hourly
  polling runs while Git refs exist, and branchless refs select the
  remote default branch. Executed probe: a local `git://` daemon, TS and
  Rust both materialize `REFERENCE.md` at the projected cache path
  (`materialized=true`). Replay plans are now serialized by a global
  gate with a begin/end token; concurrent skill/reference reloads from
  the same plugin complete without deadlock.
- Notification batching now follows TS `State.batch`/`State.changes`:
  pending domain notifications are tracked per location across nested
  begin/end scopes, activation sweeps (`inventory`, `loaded_locals`,
  `loaded_packages`, and combined `loaded_all`) batch as one diff, and
  domains publish in first-touch order at batch end. Publication compares
  the final serialized effective projection with the last published one,
  so unchanged reloads emit nothing and failed replay retries never
  publish intermediate partial state. Evidence: the catalog probe run on
  TS and Rust produces the same marker payload and both emit exactly
  `skill.updated`, `reference.updated` for the reload pair and the same
  pair for disposal, with no event for the unchanged second reload and no
  trailing Rust event; reference Git materialization still reports
  `materialized=true`. Gates: `bun run check`, `check:drift`, fmt clean,
  binary tests 200, neighbors `--catalogs`, `--plugin-command`, and
  `--plugin-integration` green. The probe removes its fixture tree after
  each run. Remaining lifecycle caveat under review: a failed transform
  group currently disables only catalog transforms in Rust, whereas TS
  closes every registration of that activation; the probe's async
  callback rejection is not a synchronous TS group failure, so this case
  needs a dedicated sync-throw comparison.
