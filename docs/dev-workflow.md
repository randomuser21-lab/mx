# Development workflow

The goal is one short loop: open a worktree, build the local binary, run the
local binary, test, clean up. Nothing in this loop writes to `~/.local/bin` or a
machine-wide harness config.

## Non-negotiables

| Do | Don't |
|---|---|
| Run `./target/debug/mx ...` or `forge run -- ...` | Run the globally installed `mx` to test a change |
| Build with `forge build` while iterating | Build release + LTO for every edit |
| Install only from the main checkout after merge, deliberately | Run `install -m 755 ... ~/.local/bin/mx` from a worktree |
| Keep the change inside its worktree | Run `mx install ...` from a worktree (it rewrites the tracked `AGENTS.md`) |
| `forge test --fast` before claiming done | Leave probe workers, stray files or a worktree behind |

The installed `mx` is a released artifact. A worktree build is a preview: it
should be possible to tell them apart with `./target/debug/mx --version`
(commit + `.dirty`) and `command -v mx`.

Forge is optional: every `forge <cmd>` here works as `cargo <cmd>`, without the
`--fast` flag.

## The loop

### 1. Start from a clean main checkout

```sh
git status --short          # only your intended changes; no unrelated work in progress
git worktree list           # see what already exists
```

mx keeps its own state under `~/.mx`, never in the checkout (see Residual state). Do not use `git stash` to park work: the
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
  the global config. Run `./target/debug/mx init` there if you need one.
- A cold debug build is ~8s; a warm one ~1-4s. A release build belongs to
  installation, not to the edit loop.

If the task is a review, use a detached worktree so it cannot move:

```sh
git worktree add --detach ../mx-review-<name> <commit>
```

### 3. Build and probe the environment

```sh
forge build
./target/debug/mx doctor
```

`mx doctor` checks tmux, every configured harness and the
worker count. It is faster than debugging a spawn failure.

When a command fails, `./target/debug/mx log` prints the tail of
`mx.log`, in the project state directory: every failed command and warning, one line per event, with the
`cmd=` that reproduced it.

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

- its own registry, under `~/.mx/projects/<key>/workers/`;
- its own tmux socket by default, `mx-<dir>-<hash8>`;
- its own dashboard and worker tree.

That isolation is intended. If you want a worker to appear in a dashboard, start
that dashboard inside the same worktree.

A worker spawned by the local binary inherits `MX_BIN` pointing at
`target/debug/mx`, so a nested `mx worker spawn` runs the same build. A harness
started directly (`codex`, `claude`, ...) reads the instructions block already in
the project; do not "fix" that during feature work by re-running `mx install`.

### 5. Test

```sh
forge test --fast                              # full suite, parallel, ~45s
forge test --fast --test lifecycle <filter>  # one integration test
forge test --fast <filter>                     # one unit test
```

Two tests need tools the build does not: `python3` (two of them) and
`script` + `stty` plus a writable pty (`dashboard_repaint`). Nothing declares
them, and a bare container has neither — they are the tests to skip when the
suite fails on a machine that only has the Rust toolchain.

`.config/nextest.toml` is what CI's `cargo nextest run` reads: a one-minute
slow-test budget, and retries only for the tests that poll a real clock
(`wait`, the repaint). A deterministic failure is never retried.

`forge test --fast` runs every test in its own process, in parallel across the
whole suite, so the slow end-to-end binaries overlap (121s sequential to ~45s).
`forge test` (without `--fast`) and `cargo test` still work as fallbacks.

The integration suite uses a fake tmux script and asserts on the argv it logged.
If you change a command line, an env var, a launch flag or a JSON shape, update
the matching test under `tests/`: the log is the contract.

### 6. Review the diff before finishing

```sh
git diff
git status --short
```

Check `git diff` and `git status`: only the feature, no `target/`, no generated
harness files, no worktree paths, no probe worker records.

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

Two kinds of command have effects that outlive the worktree. Both are
banned while a feature is in progress:

1. `install -m 755 target/debug/mx ~/.local/bin/mx` replaces the user's `mx`.
   The next session in any project runs a half-finished build.
2. `mx install <harness>` rewrites the project's instructions block
   (`AGENTS.md`, or `CLAUDE.md` for Claude Code) with the running binary's
   description. Doing this from a worktree dirties a tracked file with text
   that describes a build which is about to be deleted.

A deliberate install happens only from the main checkout, after merge:

```sh
forge build --profile dist
install -m 755 target/dist/mx ~/.local/bin/mx
```

If a tracked instructions file was rewritten by a worktree install, restore it
from git and re-run `mx install <harness>` from the main checkout after the
merge.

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
- The authoritative CLI contract is the static help in `src/vocabulary/help.rs`; a help
  page answers "does this flag exist" faster than tracing the parser.
- Do not re-derive the module map. `docs/architecture.md` is maintained for
  exactly this.

## Residual state

Know what is normal before deleting anything:

| Path | Status | What to do |
|---|---|---|
| `target/` | ignored | Build output; never commit, never copy between worktrees |
| `~/.mx/projects/<key>/config.toml` | global store, created by `mx init` | Project config for this checkout (`mx config` prints the path) |
| `~/.mx/projects/<key>/workers/*.json` | global store | Worker records; remove a probe with `mx worker kill NAME --forget` |
| `~/.mx/projects/<key>/workers.lock` | global store | Registry flock; leave it |
| `omp/`, `ORCHESTRATOR.md` | ignored | Generated at runtime; safe to leave |
| `AGENTS.md`, `CLAUDE.md` | tracked | Carry the `<!-- mx:begin -->` block `mx install <harness>` rewrites; don't run that from a worktree |
| `../mx-<name>` | outside the repo | Remove with `git worktree remove` |

A worker that was killed keeps its record on purpose. `mx worker list` shows
`killed`; `--forget` deletes the record. Do not delete JSON records by hand: the
registry expects the naming and the flock.

## When something looks wrong

| Symptom | Likely cause | Check |
|---|---|---|
| A change has no effect | You are running the installed `mx` | `command -v mx` vs `./target/debug/mx --version` |
| A worker is missing from the dashboard | Dashboard and worker are in different worktrees | Compare `pwd`, `MX_PROJECT`, `mx worker list --json` |
| A nested `mx` call uses the wrong build | The worker's PATH finds the installed `mx` first | `command -v mx` in the worker; call `$MX_BIN` instead |
| A `freepi` worker sits idle | The typed task landed in a login, trust or resume prompt | `mx worker capture NAME`; the `login` rows of `mx doctor` |
| Tests pin an old argv | The matching `tests/` expectation was not updated | Read the fake tmux log assertion for that test |
| A worktree cannot be removed | Dirty or untracked files inside it | `git status` in the worktree; commit or discard useful work first |
| `git branch -d` refuses | The branch is not merged, or still checked out | `git worktree list`; `-D` only for abandoned work |

## Done means

- `forge test --fast` is green (`cargo test` is the fallback).
- The changed behavior was exercised with `./target/debug/mx`, not the installed
  binary.
- argv/flags/JSON changes have updated integration expectations.
- No global install, no stray worktree, no probe worker record left behind.
- The final report lists the commands run and anything that could not be
  verified.
