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
    mx worker spawn --name auth --harness claude --task "Audit the auth flow"
- HARNESS is claude, codex, freebuff, omp, pi, freepi, opencode or
  unharnessed; NAME is a short role name.
- Watch them with `mx worker list --json` and block with `mx worker wait`;
  a worker finishes with `mx worker submit-result --summary ...` and you
  read the line with `mx worker inbox NAME`.
- Run `mx worker wait` in a background job (a shell `&` or your
  harness's background mode), so the main loop is not blocked;
  wait returns as soon as one selected worker is finished.
- When a worker finishes and you have its result, clean it up:
  `mx worker kill NAME --forget` (or `mx worker prune --done --yes`).
- mx documents itself: `mx worker spawn --help` and
  `mx worker --help` print the exact options, so read them before
  working around a missing feature.
- The docs are compiled in: `mx docs` prints the agents guide,
  `mx docs architecture` the module map, `mx docs sharp-edges` the
  invariants. They answer in any project, before the config loads.
- Before spawning your first worker, run `mx orchestrator-skill` to read
  the supervision playbook (`mx orchestrator-skill --checklist` for the
  full reference). It ships inside mx, so it works in any harness.
- Each worker records its parent, so the dashboard shows the tree.
<!-- mx:end -->

## Orchestrator supervision

If you are the orchestrator (the session coordinating workers), run
`mx orchestrator-skill` before your first `mx worker spawn` and follow it for
every team; `mx orchestrator-skill --checklist` prints the full reference. The
playbook is compiled into mx, so it is available in every harness. Inside this
repository, OpenCode also loads the same text as the `orchestrator-supervision`
skill; `mx install` does not install that skill anywhere else.

# mx

mx is a tmux-native dashboard and CLI for coding harnesses. One Rust crate, one
binary named `mx`, zero third-party dependencies. This file is the short agent
contract. Detail lives in `docs/`; read only the page your task names.

## Read this first

1. `docs/architecture.md` - module map and "where to change what". Read the
   modules your task touches, not the whole tree.
2. `docs/dev-workflow.md` - the feature loop: worktree, local binary, tests,
   cleanup.
3. `docs/sharp-edges.md` - before touching tmux, statuses, slugs, placeholders,
   OMP.

Do not explore `target/`, `.git/`, `~/.codex`, `~/.claude`, the home directory or
sibling checkouts unless the task is explicitly about global wiring. Source plus
tests are ~72k lines (57k in `src/`, 15k in `tests/`): a targeted `rg` plus the
module map beats reading files end to end.

## Commands

**Use `forge` when it is installed** — it is the project's build command (a Cargo
wrapper with the Forge backend and a shared crate store). It is optional: without
it, every command below works as `cargo <cmd>`, without the `--fast` flag.

```sh
forge check                                    # iterate here: no codegen, 3-5x faster than build
forge build                                    # only when the binary itself is needed
forge test --fast                              # full suite, parallel across all binaries (~45s)
forge test --fast -p mx --bins                 # targeted unit tests
forge test --fast -p mx --test <name>          # one integration suite
forge build --profile dist                     # shipped binary: thin LTO, cgu=1, stripped
```

`forge <cmd>` runs the real Cargo with the Forge backend, so every other Cargo
command works too (`forge run`, `forge clippy`, ...). Add `--offline` to any of
them when the network must stay out of it.

## Compilation rules

The development machine (x86_64 Linux, shared by several agents) treats
compilation as the bottleneck. Builds go through **Forge** (`~/.forge/bin/forge`, on `PATH`), a
Cargo wrapper that swaps LLVM for a Rust codegen backend and shares compiled
crates through a content-addressed store in `~/.forge/store`. `Cargo.toml`,
`Cargo.lock` and `build.rs` are unchanged. These rules apply to **every** forge
command and are the ones that matter here:

- **Iterate with `forge check`.** A `forge build` per edit burns the shared build cache.
- **Toolchain is 1.100.1** (`rust-toolchain.toml`), the version Forge ships a
  backend for. Do not pin another version: `forge` has no backend for it and
  falls back to LLVM per crate.
- **Never override** `RUSTFLAGS`, `CARGO_BUILD_JOBS`, `RUSTC_WRAPPER` or
  `RUSTUP_TOOLCHAIN`: `~/.cargo/config.toml` already sets `mold`, a fast
  `release` profile and the `dist` profile. Any other `RUSTFLAGS` is a full
  rebuild outside the cache.
- **One forge command at a time** in a task, never two in parallel; batch edits
  and run one check per batch. Prefer `nice -n 10 ionice -c 2 -n 7 forge check`
  over blocking, and keep output short (`| tail -40`).
- **Target everything**: `forge test -p mx`, `forge clippy -p mx
  --all-targets`, never `--workspace` (forge-local; CI is cargo and
  single-crate, where `--workspace` ≡ `-p mx`); `forge doc` is off-limits.
- **No `forge clean`**, no `--release`/`--profile dist` build without an explicit
  request. Installing `mx` means `--profile dist`, then copying to `~/.local/bin`.
- **Update Forge** with `forge self-update` (stable), `forge self-update
  --nightly`, or `--version vX`; `forge self-update --check` shows installed vs
  available.

`forge test` needs no tmux and no real harness: `Project::new`
(`tests/common/mod.rs`) puts a fake tmux script on PATH and asserts on the argv it
logged (the log is the contract). `mx` with no arguments opens the dashboard and
needs `/dev/tty`; `mx doctor` is the fastest environment probe.

## Feature loop

One feature = one worktree = one branch. `<name>` is a slug (lowercase letters,
digits, dashes). Full commands and cleanup checklist are in
`docs/dev-workflow.md`.

```sh
git worktree add -b feat/<name> ../mx-<name> main
cd ../mx-<name>
forge build
./target/debug/mx doctor
forge test --fast
```

The local debug binary is the preview. Use `./target/debug/mx ...` (or
`forge run -- ...`) for every mx command while developing.

**Never install globally during feature work.** Do not run
`install -m 755 target/.../mx ~/.local/bin/mx`: it pins a development binary
into `~/.local/bin/mx`, and later sessions run the wrong build. `mx install
<harness>` writes the project instructions block and nothing else (no harness
config, no server wiring, no extension) — but in this repo that block lives in
the tracked `AGENTS.md`, so running it from a worktree regenerates the checked-in
`<!-- mx:begin -->` block from a development build. Install only from the main
checkout, after merge, on purpose.

## Boundaries

- Keep the zero-dependency rule: `Cargo.toml` lists none, and the dist profile
  is tuned (opt-level 3, lto thin, codegen-units 1, panic abort, strip).
- Use `mx worker ...`; do not drive mx's sessions with ad-hoc tmux commands.
- The `<!-- mx:begin --> ... <!-- mx:end -->` block above is regenerated by
  `mx install <harness>`. Project rules go below it, never inside it.
- User-facing CLI text lives in the static help pages in `src/vocabulary/help.rs`; they are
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
  `mx worker kill NAME --forget`, and do not commit a `<!-- mx:begin -->` block
  that `mx install` rewrote from a worktree build.

## Where things are

| Concern | Files |
|---|---|
| argv, dispatch | `src/main.rs`, `src/cli/` |
| one row per command: aliases, flags, free-text arity, help index | `src/vocabulary/surface.rs` |
| static help pages | `src/vocabulary/help.rs` |
| dashboard loop | `src/dashboard/` |
| spawn / restart / restore / kill / wait / status transitions | `src/worker/` |
| worker record, JSON store, flock, tree order | `src/registry/` |
| every tmux call, exact targets, capture, send, panes | `src/tmux/` |
| config layering, TOML subset, placeholders, harness commands | `src/config/` |
| one `Builtin` per harness (launch spec, driver, brief channel, install) + registry | `src/harness/builtins/` |
| dashboard rendering and keys | `src/tui/`, `src/term/` |
| worker outbox reader and cursor | `src/inbox/` |
| message log and per-pane sends | `src/messages/`, `src/worker/session.rs` |
| shared objective document and slug | `src/objective.rs` |
| brief text and the `mx install` instructions block | `src/config/brief.rs`, `src/config/instructions.rs` |
| slugs, hashing, atomic writes, shell quoting, sanitizing, widths | `src/util/` |
| project diagnostics log (`mx.log` in the state directory) and `mx log` | `src/log.rs` |
| the contract for argv and JSON | `tests/` |

`docs/architecture.md` has the full module table, data flow, invariants and a
task-to-file router.

## Done means

- `forge test --fast` is green (`cargo test` still works as a fallback).
- Changed argv, launch flags or JSON shapes have updated `tests/`
  expectations.
- The change runs from `./target/debug/mx`; no global install was performed.
- You report the commands you ran and anything you could not verify.
