# Architecture audits

Five independent reviews of this crate, run in parallel by five `mx` workers
(one concern each) at commit `a999fb6`, each reporting to a scratch file that
would have been lost with `target/`. The reports are kept here because the
findings outlive the tree they were read from.

| Report | Slice | Headline |
|---|---|---|
| [`layering.md`](layering.md) | module boundaries and dependency direction | `commands` is a clean top layer; `cli` is a bottom layer by position and a top layer by name (23 inbound sites). |
| [`state.md`](state.md) | persistence and concurrency | One atomic write primitive, five storage conventions — and `feedback` is the only store with no lock at all. |
| [`harness.md`](harness.md) | the harness abstraction | The `Builtin`/`Spec`/`Driver` split pulls its weight; `install` is copy-pasted 8/8 and a tenth harness costs ~15 edits. |
| [`commands.md`](commands.md) | the command layer and the TUI | One error convention, one argument cursor, an I/O-free TUI; the risk is a command surface declared three times and kept in sync by review. |
| [`tests.md`](tests.md) | the test architecture | 869 tests, 22 integration binaries, 817 subprocess spawns; the gaps are the attach path, 19 tmux failure branches, and every JSON shape. |

## Status of the findings

Fixed since the audits:

- **layering M1**: `commands/*` refresh through `worker::refresh_statuses`
  instead of importing `dashboard` (three imports, `commands → dashboard` gone).
- **layering M2**: `Health` and the two status classifiers moved beside the
  record they describe (`registry/health.rs`, `registry/record.rs`); `worker`
  re-exports them, so `registry → worker` is gone for a field type.
- **state C1/C2**: `feedback` append (rotate + append) and prune
  (read + filter + rewrite) run under one sidecar flock — a report could be
  acknowledged and then silently dropped, or stranded in a rotated generation.
- **layering M4 / harness §3.1**: `mx install` is data now, not a driver hook.
  Every built-in declares the one file it reads (`HarnessSpec::instructions_file`),
  the driver `install` hook is gone, and bare `mx install` writes `AGENTS.md`.
  The install command had no harness-specific integration left to write: a
  worker is controlled through the CLI alone.
- Surface and bug waves from `a999fb6` and `bda06b7`: dead aliases, one table
  renderer, `list --name`, `log --path`, `config` on a broken file, EPIPE,
  `--approve-timeout`, `spawn-team --open`, `prune --worker ""`, `--project`,
  `lock status`, `open --print`, `wait --json`, `capture --lines`, `doctor`.

- **layering M5 + the `util` cleanup**: `file_stem` (and its instrumentation)
  moved to `util/file_stem.rs`; the outbox path builders and the `has_outbox`
  stat moved to `util/paths.rs`. `registry -> inbox` is gone (a record
  serialises its own `has_outbox`), and `registry` no longer references
  `worker` at all.
- **state C3**: the approval deadline sidecar takes the project registry lock —
  the deadline and the record are one fact, and the sweep could expire a
  request by a deadline another process had just replaced.
- **state C4**: `mx lock` capacity is recorded under a `slots.lock` sidecar (not
  slot-0: a holder already has that flock, and `flock` is per open file
  description, so re-opening it blocks on ourselves until the acquire timeout).

- **layering M3**: `cli/surface.rs` and `help.rs` are one module, `src/vocabulary/`
  (the table and the pages it renders). `commands`, `config` and `cli` read it
  from below instead of reaching up into the dispatcher's namespace, and
  `unimplemented_worker_hint` moved next to the pages. `socket_for` moved to
  `config`, so nothing outside `cli` imports `cli` any more.

Open, in the order the audits recommend:

1. The architecture moves are done (M1–M5). What is left is the tests slice:
   a clock seam for `worker wait` (the largest flake reduction), the attach
   path, and the 19 unexercised tmux failure branches.
2. `state` C6 (`remove_cursor` without the pair lock). **Deliberately not
   fixed**: every caller already holds the registry lock, and the reader takes
   the pair lock first, so adding it here would invert the documented order and
   deadlock. The real fix is behavioural — stop deleting cursors on `forget` and
   seed them at EOF instead — which changes what `kill --forget` leaves behind.
3. `commands` §6: a test that every `Verb.flags` entry is accepted by the
   parser and that an unknown flag is refused.
4. `tests`: a clock seam for `worker wait` (the largest flake reduction),
   behavioural tests for the attach path, and the 19 unexercised tmux failures.
5. `harness` F1 (per-worker file purge as a driver hook) and F2–F5.

## Caveat

`tests.md` was written while the tree was mid-edit and did not compile; its
numbers are static (grep/`wc`), not measured. Everything else was read against
the same tree. Line numbers in all five reports drift as the code moves.
