# Development workflow

The goal is one short loop: open a worktree, build the local binary, run the
local binary, test, clean up. Nothing in this loop writes to `~/.local/bin` or a
machine-wide harness config.

## Non-negotiables

| Do | Don't |
|---|---|
| Run `./target/debug/mx ...` or `cargo run --offline -- ...` | Run the globally installed `mx` to test a change |
| Build with `cargo build --offline` while iterating | Build release + LTO for every edit |
| Install only from the main checkout after merge, deliberately | Run `install -m 755 ... ~/.local/bin/mx` from a worktree |
| Keep the change inside its worktree | Run `mx install ...` from a worktree (it rewrites global config) |
| `cargo test --offline` before claiming done | Leave probe workers, stray files or a worktree behind |

The installed `mx` is a released artifact. A worktree build is a preview: it
should be possible to tell them apart with `./target/debug/mx --version`
(commit + `.dirty`) and `command -v mx`.

## The loop

### 1. Start from a clean main checkout

```sh
git status --short          # only your intended changes; no unrelated work in progress
git worktree list           # see what already exists
```

Local `.mx/` runtime state may appear in `git status`; it is not part
of the feature (see Residual state). Do not use `git stash` to park work: the
stash is shared by every worktree.

### 2. Create one worktree per feature

From the main checkout:

```sh
git worktree add -b feat/<name> ../mx-<name> main
cd ../mx-<name>
```

- `<name>` is a slug (lowercase letters, digits, dashes); it becomes both the
  branch suffix and the directory suffix.
- The path is a sibling of the main checkout, outside the repository, so it
  never appears in the main checkout's `git status`.
- One branch can be checked out in only one worktree. Never run
  `git checkout`/`git switch` inside a worktree to move its branch.
- A new worktree contains tracked files only. This project has no third-party
  dependencies, so there is nothing to install. Do not copy or symlink another
  worktree's `target/`.
- A worktree has no project config of its own: it uses compiled defaults plus
  the global config. If you rely on a local `.mx/config.toml`, copy it
  in yourself; it is not tracked.
- A cold debug build is ~9s; a warm one ~2s. A release thin-LTO build is ~25s and
  belongs to installation, not to the edit loop.

If the task is a review, use a detached worktree so it cannot move:

```sh
git worktree add --detach ../mx-review-<name> <commit>
```

### 3. Build and probe the environment

```sh
cargo build --offline
./target/debug/mx doctor
```

`mx doctor` checks tmux, every configured harness and the
worker count. It is faster than debugging a spawn failure.

When a command fails, `./target/debug/mx log` prints the tail of
`.mx/mx.log`: every failed command, warning and MCP tool error,
one line per event, with the `cmd=` that reproduced it.

### 4. Work from the local binary

Every command you would run as `mx` becomes `./target/debug/mx`:

```sh
./target/debug/mx worker list --json
./target/debug/mx worker spawn --name tests --task "..."
./target/debug/mx worker capture tests
./target/debug/mx                 # dashboard preview from this worktree
```

`mx` resolves its project root from the nearest `.git` / `.mx`, and a
linked worktree has `.git` as a file. So a worktree is its own mx project:

- its own `.mx/workers/` registry;
- its own tmux socket by default, `mx-<dir>-<hash8>`;
- its own dashboard and worker tree.

That isolation is intended. If you want a worker to appear in a dashboard, start
that dashboard inside the same worktree.

A worker spawned by the local binary inherits `MX_BIN` pointing at
`target/debug/mx`, so a nested `spawn_worker` runs the same build. A harness
started directly (`codex`, `claude`, ...) uses whatever mx wiring is already
installed (global or project-level); do not "fix" that during feature work by
re-running `mx install`.

### 5. Test

```sh
cargo nextest run --offline                              # full suite, parallel, ~45s
cargo nextest run --offline --test integration <filter>  # one integration test
cargo nextest run --offline <filter>                     # one unit test
```

`cargo nextest run` runs every test in its own process, in parallel across the
whole suite, so the slow end-to-end binaries overlap (121s sequential to ~45s).
`cargo test --offline` still works when nextest is not installed.

The integration suite uses a fake tmux script and asserts on the argv it logged.
If you change a command line, an env var, a launch flag or a JSON shape, update
the matching test under `tests/`: the log is the contract.

### 6. Review the diff before finishing

```sh
git diff
git status --short
```

Check `git diff` and `git status`: only the feature, no `target/`, no generated
harness files, no worktree paths, no probe worker records, no `.mx/`
state.

### 7. Clean up

After the branch is merged (or the experiment is abandoned), from the main
checkout:

```sh
git worktree remove ../mx-<name>   # refuses if the worktree is dirty
git branch -d feat/<name>                    # -D only if the work was abandoned
git worktree prune                           # forget folders deleted by hand
git worktree list                            # should show only the main checkout
```

If the worktree is dirty, commit the useful work first, then remove it. Do not
use `--force` until you are sure nothing is worth keeping.

## No global install

Two kinds of command write harness wiring that outlives the worktree. Both are
banned while a feature is in progress:

1. `install -m 755 target/debug/mx ~/.local/bin/mx` replaces the user's `mx`.
   The next session in any project runs a half-finished build.
2. `mx install claude|codex|prime|pi|omp|freepi|freebuff|fx|jcode` and `mx mcp install`
   write the current binary's path into harness wiring. Codex and Prime entries
   are machine-wide (`~/.codex/config.toml`, the Prime settings file), and
   `mx install freepi` adds a row to free-pi's own trust store
   (`~/.free-pi/agent/trust.json`); Claude, Pi, free-pi, Freebuff and OMP write
   project files that pin the path and root, and `mx install omp` rewrites the
   tracked `.omp/extensions/mx-omp.ts`. Doing this from a worktree points every
   later session at a path that will be deleted and can dirty a tracked file.

A deliberate install happens only from the main checkout, after merge:

```sh
cargo build --release --offline
install -m 755 target/release/mx ~/.local/bin/mx
```

If a global config was already polluted by a worktree install, inspect the
`command` entries in `~/.codex/config.toml` and the Prime settings file and point
them back at the installed binary. Do not delete the files
blindly: `mx install` merges, and they may contain other servers.

## Exploration budget

An agent that reads the whole repository spends its context before editing. Use
this order and stop as soon as the task is clear:

1. `AGENTS.md` (this project's contract).
2. `docs/architecture.md` - flow, module table, task router, invariants.
3. Only the modules the router names for the task, and only the function:
   `rg -n "fn name|struct Name|const HELP" src/`, then read a window around the
   match (for example `offset` + `limit` ~150 lines), not a 2000-line file whole.
4. `tests/` only for the test that pins the shape you change.

Rules that prevent wasted exploration:

- Never read `target/`, `.git/`, `~/.codex`, `~/.claude`, the home directory or
  another checkout. They are not the project.
- Use `git -C <worktree>` or absolute paths instead of `cd` in parallel tool
  calls; a shared working directory moves under other commands.
- Search before opening: `rg -n "pattern" src/ docs/ tests/` returns file and
  line, then read a window.
- The authoritative CLI contract is the static help in `src/help/`; a help
  page answers "does this flag exist" faster than tracing the parser.
- Do not re-derive the module map. `docs/architecture.md` is maintained for
  exactly this.

## Residual state

Know what is normal before deleting anything:

| Path | Status | What to do |
|---|---|---|
| `target/` | ignored | Build output; never commit, never copy between worktrees |
| `.mx/config.toml` | local, created by `mx init` | Project config; don't commit it unless the team explicitly wants it |
| `.mx/workers/*.json` | local, not ignored | Worker records; remove a probe with `mx worker kill NAME --forget`; never commit |
| `.mx/workers.lock` | local, not ignored | Registry flock; leave it, never commit |
| `.mx/agents/`, `mcp/`, `omp/`, `ORCHESTRATOR.md` | ignored | Generated at runtime; safe to leave |
| `.mcp.json`, `CLAUDE.md`, `.pi/` | generated, untracked | Written by `mx install` or `mx mcp install`; do not commit from a worktree |
| `.omp/extensions/mx-omp.ts` | tracked | `mx install omp` rewrites it with an absolute path; don't run that from a worktree |
| `../mx-<name>` | outside the repo | Remove with `git worktree remove` |

A worker that was killed keeps its record on purpose. `mx worker list` shows
`killed`; `--forget` deletes the record. Do not delete JSON records by hand: the
registry expects the naming and the flock.

## When something looks wrong

| Symptom | Likely cause | Check |
|---|---|---|
| A change has no effect | You are running the installed `mx` | `command -v mx` vs `./target/debug/mx --version` |
| A worker is missing from the dashboard | Dashboard and worker are in different worktrees | Compare `pwd`, `MX_PROJECT`, `mx worker list --json` |
| A spawn uses the wrong build | Global harness config pins another binary | `command =` in `~/.codex/config.toml`; `MX_BIN` in the worker env |
| A `freepi`/`freebuff` worker sits idle | The typed task landed in a login, trust or resume prompt | `mx worker capture NAME`; the `login` rows of `mx doctor` |
| Tests pin an old argv | The matching `tests/` expectation was not updated | Read the fake tmux log assertion for that test |
| A worktree cannot be removed | Dirty or untracked files inside it | `git status` in the worktree; commit or discard useful work first |
| `git branch -d` refuses | The branch is not merged, or still checked out | `git worktree list`; `-D` only for abandoned work |

## Done means

- `cargo nextest run --offline` is green (`cargo test --offline` is the fallback).
- The changed behavior was exercised with `./target/debug/mx`, not the installed
  binary.
- argv/flags/JSON changes have updated integration expectations.
- No global install, no stray worktree, no probe worker record left behind.
- The final report lists the commands run and anything that could not be
  verified.
