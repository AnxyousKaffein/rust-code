# Migration glossary

- **Native CLI** — The `opencode-native` binary in `packages/cli-rs`, the migration entry point.
- **Standalone server** — A private child server for one client, started with `serve --stdio`; not the shared background service.
- **Stdin lease** — The client keeps the child's stdin open while it owns the server. EOF ends the server and closes its HTTP listener.
- **Ready line** — The first stdout line of the standalone server: a JSON object with the bound `url` after startup completes.
- **Server info** — The `ServerInfo` response of `GET /api/info`: version, process identity, URLs, temp path, and capabilities.
