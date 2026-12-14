# HTTP transport for the native startup slice

Recommendation: enable the HTTP/1 server features of Hyper in the existing native CLI workspace. Reuse the generated `ServerInfo` types from `opencode-api-types`. Use the library's connection handling rather than the raw TCP response fixture in `crates/service/tests/discover.rs`.

- `hyper`, `hyper-util`, and `http-body-util` were already locked and on the production dependency allowlist in `packages/cli-rs`. The preview adds direct dependencies managed by the workspace. [Hyper's server feature](https://github.com/hyperium/hyper/blob/v1.12.0/Cargo.toml#L83-L90) adds `httpdate`; see [ADR-002](DECISIONS.md) for approval and scope.
- A graceful drain can wait on open connections. The TypeScript server closes its connections during teardown (`packages/server/src/process.ts:113`), so the preview closes its listener and cancels its connection tasks on stdin EOF. The probe checks shutdown with an idle HTTP connection.
- Axum adds a router and uses Hyper underneath. For one route it adds more new crates without removing the need to define stdin lease and authentication behavior. Revisit router choice before a large set of routes, not for this probe.
