# Migration decisions

## ADR-001: Use the existing native CLI as the entry point

Status: accepted (2026-12-12)

Decision: Build the migration around `opencode-native` in `packages/cli-rs` rather than scaffolding a second CLI. Start by recording the local server startup contract: `serve --stdio --port 0`, `GET /api/info`, and shutdown on stdin EOF.

Consequences: The existing TypeScript server stays available as the reference and to serve unported flows. A migrated path must not retry in TypeScript on failure. Do not redirect `--standalone` to an info-only implementation: it needs more than the startup route.

## ADR-002: Use Hyper HTTP/1 for the local startup preview

Status: accepted (2026-12-12)

Decision: Use the locked Hyper, Hyper Util and HTTP Body Util crates. Adding `httpdate`, pulled in by Hyper's server feature, was approved for the non-default dependency graph. See [transport research](standalone-http-research.md).

Consequences: The `native-stdio-preview` Cargo feature enables only the loopback server on an ephemeral port with a stdin lease, on Unix. It does not delegate `serve` to TypeScript. Normal service and client startup are unchanged. EOF closes the listener and open connections rather than waiting for clients to disconnect.
