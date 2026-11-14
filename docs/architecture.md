# Architecture

## Module map and data flow

`src/main.rs` parses argv and dispatches to one of: the static help pages, a CLI
subcommand, the MCP server (`mx mcp`), or the dashboard event loop. The dashboard
loop is `render -> draw -> read_input -> handle_key` against `/dev/tty`
(`src/tui.rs` + `src/term.rs`); opening a worker suspends the terminal and runs
`tmux attach`.

Worker lifecycle verbs live in `src/worker.rs` and are the only code that computes a
status transition. They read and write records through `src/registry.rs`, which owns
the JSON store, the flock, and the tree order. Every tmux call goes through
`src/tmux.rs`. `src/config.rs` loads the layered config and builds harness commands.

The MCP server (`src/mcp.rs`) is a line-framed stdio JSON-RPC server exposing eight
worker tools. `src/mcpconfig.rs` wires those tools into each harness's own config
(`mx install`) and writes the shared instructions block into AGENTS.md / CLAUDE.md.
`src/prime.rs` bridges the Prime Agent daemon; `src/sandbox.rs` builds bubblewrap
profiles; `src/policy.rs` is the mx-tools allowlist; `src/inbox.rs` reads the JSONL
outbox a sandboxed worker writes and persists its cursor; `src/util.rs` holds the
stateless helpers. `tools/mx-omp.ts` and `tools/mx-pi.ts` are extension templates
embedded in the binary with `include_str!`.

## State, config, identity

- Worker records live in `<root>/.multiplexeur/workers/<slug>-<16-hex-fnv1a>.json`, one
  JSON object per worker, written atomically under an flock on
  `.multiplexeur/workers.lock`. The filename is derived but not authoritative:
  listing also matches by content, and legacy records under `.multiplexeur/agents/` are
  still read. In this repository the records are tracked in git (`.gitignore` covers
  only `agents/`, `mcp/`, `omp/` and `ORCHESTRATOR.md`).
- `mx worker list --json` and MCP `list_workers` share the same one-line record shape;
  change the two surfaces together.
- Persistable statuses: running, waiting, done, error, paused, killed. `exited` is
  synthesized by refresh when the session is gone or every pane is dead; a plain
  listing does not write it back (Prime identity adoption is the one write a refresh
  can perform).
- Session names are `session_prefix` plus the first 36 slug characters, with a
  `-<4 hex>` suffix appended when the slug was truncated or when slugify could only fall
  back to `agent` (so two names that slugify alike still get distinct sessions).
- Config layering is per key: compiled defaults < global
  `$XDG_CONFIG_HOME/multiplexeur/config.toml` < project `<root>/.multiplexeur/config.toml`.
  `args = []` in a project file overrides non-empty built-in args.
- Root resolution: `--root` > `MX_PROJECT` > walk up to the nearest
  `.multiplexeur/config.toml`, `.git` or `.multiplexeur`. Socket: `--socket` >
  `general.socket` > `MX_TMUX_SOCKET` > `mx-<dir>-<hash8>`.
- Workers receive MX_AGENT, MX_WORKER, MX_AGENT_SESSION, MX_ORCHESTRATOR, MX_PROJECT,
  MX_PARENT, MX_DEPTH, MX_BRIEF, MX_BIN, MX_TMUX_SOCKET and MX_TOOLS in their session
  environment.
- `mx --version` and the MCP `serverInfo` report `MX_VERSION`, composed by `build.rs` from
  the Cargo version plus the git commit count and short hash
  (for example `0.1.0+15.c9fb147d`, with a `.dirty` suffix on an unclean
  tree); without git it is the bare Cargo version.

## Sessions and isolation

Each worker is a detached tmux session named `<session_prefix><slug>`, started in the
chosen directory with the MX_* environment above. `MX_PARENT` is the mx agent that
created it and is what draws the dashboard tree. The command runs through the tmux
server's shell, so the harness gets a real terminal; `remain-on-exit` keeps the final
output visible, and `mx worker restart` replaces it.

Workers live in the tmux server, not in the `mx` process. Quitting the dashboard with
`q` leaves every worker running; only the dashboard disappears.

| Event | Session | Record on disk |
|---|---|---|
| quit `mx` | keeps running | yes |
| close the terminal | keeps running | yes |
| reboot | gone | yes |

Isolation profiles (`[sandboxes.NAME]`, bubblewrap) and tool policies
(`--mx-tools all|parent-only|LIST`) are documented in README.md. A worker can narrow a
child's policy but never widen it. See `docs/prime-sessions.md` for the Prime session
model.
