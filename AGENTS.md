<!-- mx:begin -->
## mx workers

This project uses `mx` to run workers: isolated tmux sessions, each with its own
harness.

- A subagent is your harness's own helper: the harness runs it for a task
  and hands you the result. Use one for exploration, search, mechanical
  edits and fan-out.
- A worker is an isolated tmux session with its own harness, context window and
  terminal: it keeps running after your turn, mx tracks it and the user can
  watch or steer it in the dashboard, and `--harness` can run a different
  harness. Use one when the work must outlive this turn, when the user should
  watch or steer it, or when it needs its own context window.
- Start one with:
    mx worker spawn --name NAME --harness HARNESS --task "..."
- HARNESS is claude, codex, prime, pi, omp, freepi, freebuff, fx, jcode or
  opencode; NAME is a short role name.
- Add `--sandbox PROFILE` to run it inside bubblewrap, and `--mx-tools
  parent-only` to let it answer you and nothing else.
- Tools available in this session, like the harness's own tools:
  - `spawn_worker(name, task, harness?, model?, sandbox?, mx_tools?, directory?, objective?)` — start one worker in its own tmux session. It keeps running after your turn, so use it for work that must outlive the turn, for a different harness (`--harness`), or for a context window of its own.
  - `spawn_team(workers[], objective?, directory?, sandbox?, mx_tools?)` — start a whole team from one spec: one call, one report naming which members started and which did not. Use it instead of calling `spawn_worker` in a loop when the work is a fan-out.
  - `wait_workers(names?, objective?, parent?, timeout_seconds?)` — block, server-side, until the workers finish. Use it instead of polling `list_workers` in a loop.
  - `list_workers(objective?, parent?)` — list the workers with their status, harness, session and parent, as JSON.
  - `list_models(harness?)` — the model names a harness offers, so a model pinned at spawn is one the harness actually has.
  - `read_worker(name, inbox?, since?, messages?)` — a worker's current terminal output, or with `inbox:true` the result lines it reported (each line returned once), or with `messages:true` what you sent it.
  - `message_worker(name, message)` — send a message into a running worker's session.
  - `message_parent(message)` — message the worker that spawned this session, without knowing its name.
  - `message_children(message, depth?)` — message your direct children, or your whole subtree with `depth`.
  - `message_objective(objective?, parent?, message)` — one message to every live worker of a scope; the caller and its ancestors are never targets.
  - `set_worker_status(name, status)` — set a worker to running, waiting, done, error or paused.
  - `report_feedback(feedback, context?)` — report a problem, a missing capability or confusing behaviour to the human running mx; always available, even under a restricted tool policy.
- Prime Agent reaches them through `await mcp.call_tool("mx", name, args)`.
- mx documents itself: `mx worker spawn --help`, `mx sandbox --help` and
  `mx worker --help` print the exact options. `mx sandbox --help` also
  lists what that surface does not implement yet, so read it before
  working around a missing feature.
- Before spawning your first worker, run `mx orchestrator-skill` to read
  the supervision playbook (`mx orchestrator-skill --checklist` for the
  full reference). It ships inside mx, so it works in any harness.
- Each worker records its parent, so the dashboard shows the tree.
<!-- mx:end -->

## Orchestrator supervision

If you are the orchestrator (the session coordinating workers), run
`mx orchestrator-skill` before your first `mx worker spawn` and follow it for
every team; `mx orchestrator-skill --checklist` prints the full reference. The
playbook is compiled into mx, so it is available in every harness. OpenCode also
loads the same text as the `orchestrator-supervision` skill.

# multiplexeur

mx is a tmux-native dashboard and CLI for coding harnesses. One Rust crate, one
binary named `mx`, zero third-party dependencies. This file is the short agent
contract. Detail lives in `docs/`; read only the page your task names.

## Read this first

1. `docs/architecture.md` - module map and "where to change what". Read the
   modules your task touches, not the whole tree.
2. `docs/dev-workflow.md` - the feature loop: worktree, local binary, tests,
   cleanup.
3. `docs/sharp-edges.md` - before touching tmux, statuses, slugs, placeholders,
   OMP or Prime.

Do not explore `target/`, `.git/`, `~/.codex`, `~/.claude`, the home directory or
sibling checkouts unless the task is explicitly about global wiring. Source plus
tests are ~40k lines (32.6k in `src/`, 6.9k in `tests/`): a targeted `rg` plus the
module map beats reading files end to end.

## Commands

```sh
cargo check --offline                          # iterate here: no codegen, 3-5x faster than build
cargo build --offline                          # only when the binary itself is needed
cargo test -p multiplexeur --lib --offline     # targeted unit tests
cargo test -p multiplexeur --test <name>       # one integration suite
cargo build --profile dist --offline           # shipped binary: thin LTO, cgu=1, stripped
```

## Compilation rules

This machine (RK3588, SD card, shared by several agents) treats compilation as
the bottleneck. The full rules live in `~/.cargo/build-rules.md`; they apply to
**every** cargo command and these are the ones that matter here:

- **Iterate with `cargo check`.** A `cargo build` per edit burns the SD card.
- **Never override** `RUSTFLAGS`, `CARGO_BUILD_JOBS`, `RUSTC_WRAPPER` or
  `RUSTUP_TOOLCHAIN`: `~/.cargo/config.toml` already sets `target-cpu=native`,
  `sccache`, `mold`, `jobs = 4`, a fast `release` profile and the `dist` profile.
  Any other `RUSTFLAGS` is a full rebuild outside the cache.
- **Use `cargo` from `~/.cargo/bin` (1.99.1)**, never `/usr/bin/cargo` (1.85.1):
  two toolchains mean two fingerprints and everything recompiles both ways.
  `~/.cargo/bin` must come first on `PATH`.
- **One cargo command at a time** in a task, never two in parallel; batch edits
  and run one check per batch. Prefer `nice -n 10 ionice -c 2 -n 7 cargo check`
  over blocking, and keep output short (`| tail -40`).
- **Target everything**: `cargo test -p multiplexeur`, `cargo clippy -p multiplexeur
  --all-targets`, never `--workspace`; `cargo doc` is off-limits.
- **No `cargo clean`**, no `--release`/`--profile dist` build without an explicit
  request. Installing `mx` means `--profile dist`, then copying to `~/.local/bin`.

`cargo test` needs no tmux and no real harness: `Project::new`
(`tests/common/mod.rs`) puts a fake tmux script on PATH and asserts on the argv it
logged (the log is the contract). `mx` with no arguments opens the dashboard and
needs `/dev/tty`; `mx doctor` is the fastest environment probe.

## Feature loop

One feature = one worktree = one branch. `<name>` is a slug (lowercase letters,
digits, dashes). Full commands and cleanup checklist are in
`docs/dev-workflow.md`.

```sh
git worktree add -b feat/<name> ../multiplexeur-<name> main
cd ../multiplexeur-<name>
cargo build --offline
./target/debug/mx doctor
cargo test --offline
```

The local debug binary is the preview. Use `./target/debug/mx ...` (or
`cargo run --offline -- ...`) for every mx command while developing.

**Never install globally during feature work.** Do not run
`install -m 755 target/.../mx ~/.local/bin/mx`, and do not run `mx install
claude|codex|prime|pi|omp` or `mx mcp install` from a worktree. Those commands
pin a development binary into `~/.local/bin/mx`, a machine-wide harness config
(`~/.codex/config.toml`, Prime settings), or project wiring (`.mcp.json`,
`CLAUDE.md`, `.pi/`, and the tracked `.omp/extensions/mx-omp.ts`); later sessions
then run the wrong build or the commit carries a worktree path. Install only
from the main checkout, after merge, on purpose.

## Boundaries

- Keep the zero-dependency rule: `Cargo.toml` lists none, and the release profile
  is tuned (opt-level 3, lto thin, codegen-units 1, panic abort, strip).
- Use `mx worker ...` or the MCP tools; do not drive mx's sessions with ad-hoc
  tmux commands.
- The `<!-- mx:begin --> ... <!-- mx:end -->` block above is regenerated by
  `mx install <harness>`. Project rules go below it, never inside it.
- User-facing CLI text lives in the static help pages in `src/help.rs`; they are
  the authoritative interface and answer before config loading. Check them with
  `mx <cmd> --help` before working around a missing flag.
- Anything printed from a worker record or config passes through
  `util::sanitize_terminal_text` / `display_safe`; keep the tui.rs injection test
  green.
- A diagnostic that only reaches stderr dies with the shell. Failures and
  warnings go through `src/log.rs` (`log::error`, `log::warning`), which also
  prints; `mx log` reads the trail back.
- Commit or update `tests/` when you change argv construction, JSON shapes, or
  launch flags: those inputs are pinned by the fake tmux log.
- Never hardcode machine-specific absolute paths in tracked files (use `MX_BIN`,
  `<lab-dir>`, or a sentinel such as `__MX_BIN__`).
- Stay inside the current worktree. Do not edit the main checkout, a sibling
  worktree, or shared global config to make a local test pass.
- Leave no residue: remove probe worker records with
  `mx worker kill NAME --forget`; do not commit `.mcp.json`, `CLAUDE.md`, `.pi/`
  or the tracked `.omp/extensions/mx-omp.ts` files written by `mx install` from
  a worktree.

## Where things are

| Concern | Files |
|---|---|
| argv, dispatch | `src/main.rs` |
| static help pages | `src/help.rs` |
| dashboard loop | `src/dashboard.rs` |
| spawn / restart / restore / kill / wait / status transitions | `src/worker.rs` |
| worker record, JSON store, flock, tree order | `src/registry.rs` |
| every tmux call, exact targets, capture, send, panes | `src/tmux.rs` |
| config layering, TOML subset, placeholders, harness commands | `src/config.rs` |
| harness identity and per-harness drivers (launch args, wiring, install, status source) | `src/harness.rs` |
| dashboard rendering and keys | `src/tui.rs`, `src/term.rs` |
| MCP server and per-harness wiring | `src/mcp.rs`, `src/mcpconfig.rs`, `src/policy.rs` |
| sandbox profiles | `src/sandbox.rs` |
| worker outbox reader and cursor | `src/inbox.rs` |
| Prime Agent daemon bridge | `src/prime.rs` |
| slugs, hashing, atomic writes, shell quoting, sanitizing, widths | `src/util.rs` |
| project diagnostics log (`.mx/mx.log`) and `mx log` | `src/log.rs` |
| extension templates embedded with `include_str!` | `tools/mx-omp.ts`, `tools/mx-pi.ts` |
| the contract for argv and JSON | `tests/` |

`docs/architecture.md` has the full module table, data flow, invariants and a
task-to-file router.

## Done means

- `cargo test --offline` is green.
- Changed argv, launch flags or JSON shapes have updated `tests/`
  expectations.
- The change runs from `./target/debug/mx`; no global install was performed.
- You report the commands you ran and anything you could not verify.
