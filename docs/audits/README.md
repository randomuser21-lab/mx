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

- **tests: the attach path** (commit `e78dc2f`). `tests/attach.rs` drives all
  five spellings of the one `attach-session` (`open`, `open --print`, `back`,
  `spawn --open`) and pins that a refused attach is an error, not a silent
  success. The fake tmux had modelled that failure since it was written and
  nothing had ever set the knob.
- **tests: tmux failures.** Every branch mx can reach has a behavioural test
  now (send, kill, capture, restart, session setup, session and pane probes,
  respawn, paste, buffer cleanup, switch, attach, session name probe). Writing
  the contract first was the point: the session setup one is not a warning —
  mx kills the session and fails the spawn, because `remain-on-exit` and the
  identity environment are not cosmetic — and `delete-buffer`, `display-message`
  and the session-name probe must *not* take down the command they serve. The
  one knob left, `KILL_SERVER`, models a verb this binary never runs.
- **tests: JSON shapes.** `tests/json-shape.rs` parses every `--json` answer
  with a small structural JSON reader in `tests/common`, empty listings
  included. Substring assertions could not tell a key from the same characters
  inside a task string; a task containing a quote, a backslash and a newline now
  proves the escaping.
- **tests: the `wait` timing rule.** The idle-settle decision is a pure
  function (`stamp_settles`) with the four boundary cases unit-tested, and the
  two integration bounds that raced a stopwatch against the timeout they were
  bounding now sit at two thirds of it.
- **commands §5.1**: the dashboard's new-agent action honours
  `general.default_approve`, so `n` in the TUI and `mx worker spawn` agree on
  whether a spawn is gated.
- **state §2.5**: abandoned `.tmp.<pid>.<id>` siblings are swept by the write
  primitive itself, which covers `objectives/`, `approvals/` and `locks/<name>/`
  (the record store already swept its own directory).
- **surface §7 (read boundary)**: documented and pinned from both sides —
  `worker list` is the project-wide view, `worker children` the scoped one.

Open, in the order the audits recommend:

- **commands §6: the parser↔table pin**, without the dry-run seam it wanted.
  Two in-crate tests close the loop the audit described: every flag a page's
  synopsis advertises is declared in `Verb.flags` (the synopsis is a subset of
  the parser's contract, per verb, not per page — several verbs share one page),
  and every declared flag is read by the `--help` scanner with a value. In the
  other direction, `tests/surface.rs` reads the `mx --help` index, walks all 51
  advertised verbs and asserts each refuses an unknown flag by name. That last
  one found a real hole: `mx worker send --json x` read `--json` as the worker
  name and answered "needs a message"; it now names the option and `--` is the
  documented escape.

Nothing from the five reports is open.
2. `state` C6 (`remove_cursor` without the pair lock). **Deliberately not
   fixed**: every caller already holds the registry lock, and the reader takes
   the pair lock first, so adding it here would invert the documented order and
   deadlock. The real fix is behavioural — stop deleting cursors on `forget` and
   seed them at EOF instead — which changes what `kill --forget` leaves behind.
3. `commands` §6: a test that every `Verb.flags` entry is accepted by the
   parser and that an unknown flag is refused.
4. `harness` F2–F5 (F1, the per-worker file purge hook, is done).

## Caveat

`tests.md` was written while the tree was mid-edit and did not compile; its
numbers are static (grep/`wc`), not measured. Everything else was read against
the same tree. Line numbers in all five reports drift as the code moves.
