<!-- Audit snapshot, read-only. Sources: target/scratch/arch-audit/tests.md,
     written by a worker launched at commit 74b886c. Line numbers are from that tree
     and may have moved since; the findings, not the numbers, are the record. -->

# Test architecture audit

Review only. No source or test file was modified.

**Measurement caveat:** the working tree does not compile at audit time
(`src/commands/feedback.rs:139` calls a missing `crate::util::normalize_root`;
`src/commands/spawn.rs:442` has mismatched `match` arms over `team.created`;
`git status` shows `src/commands/{feedback,objective,spawn}.rs` and `src/help.rs`
modified). `forge test --fast` and `forge check` therefore both abort with
`E0425`/`E0308` before running a single test. Everything below is static
analysis of the committed sources plus the docs' own numbers; **no wall-clock
timing was measured**. Numbers marked *(claimed)* are from `docs/dev-workflow.md`.

## Headline numbers

| | count |
|---|---|
| `#[test]` total | **869** (576 in `src/`, 293 in `tests/`) |
| `src/` lines | 52,347 |
| `tests/` lines | 12,616 (1,052 of them in `tests/common/mod.rs`, 8%) |
| integration binaries | **22** (`tests/*.rs`), each its own crate |
| `mx` subprocess spawns from integration tests | **817** via `Project::run*`, plus ~15 hand-rolled |
| deliberate `thread::sleep` in `tests/` | 13 calls, ~22 s of pure sleep + 5 s of scripted sleep |
| CLI verbs on the surface | 47 rows (`src/cli/surface.rs`), 34 help pages (`src/help.rs`) |
| fake-tmux failure knobs wired | ~30 | 
| …of which no test ever sets | **19** |

## What the suite actually pins

Four distinct contracts, in order of how much of the suite rests on them:

1. **The fake-tmux argv log** (`tmux.log`, `timeline.log`, `sockets`, `stamps.log`,
   `buffers.log`) — 81 assertion sites read it (`lifecycle` 43, `team` 14,
   `install` 11, `messages` 9, …). This is the strongest and best-designed
   contract in the repo: `tests/common/mod.rs` documents the quoting rules, the
   per-socket state model, and the pane-id churn, and `docs/dev-workflow.md`
   elevates it to law ("the log is the contract"). It survives refactors of
   `src/worker`/`src/tmux` internals, which is exactly right.
2. **stdout/stderr text and exit codes** — the bulk of the remainder. Error text
   is pinned by substring (`err.contains("no worker matches")`), which is loose
   enough to survive rewording but tight enough to catch a lost message.
3. **JSON shapes — substring only.** There is no JSON parser anywhere in the
   suite (zero-deps rule means no `serde_json` dev-dependency). `--json` is
   verified with `json.contains("\"parent\":\"lead\"")` (`lifecycle.rs:695`) and,
   in one place, by piping to `python3 -c 'import json,sys; json.load(...)'`
   (`lifecycle.rs:690`). Consequence: a *nested* shape change (a field moved
   inside an object, an array wrapped) passes silently as long as the leaf text
   is still somewhere in the output; and a machine without `python3` fails that
   one test for the wrong reason. `tests/lifecycle.rs:192` also embeds a
   `#!/usr/bin/env python3` fake-tmux wrapper.
4. **Static text** — help pages, the surface table, status vocabulary, doc
   comments. Correctly pinned *in-process and cheaply*: `src/help.rs` (13 tests),
   `src/cli/surface.rs` (7), and `src/doc_refs.rs` (2, a hand-rolled rustdoc-subset
   cross-reference checker since `forge doc` is banned). Integration tests only
   assert that `--help` is accepted (24 hits), never its content. This is the
   right boundary and should not change.

**A design pattern worth naming:** the repo already replaces timing assertions
with counter assertions where it matters. `src/registry/lock.rs:12-28` adds a
`#[cfg(test)]` thread-local call counter so `src/feed/tests.rs:269` can assert
"one pass over 1000 workers resolves the workers dir once" instead of
"the pass is fast". `src/tui/tests/render.rs` goes further with a
`Counting` global allocator to prove a no-op paint allocates nothing. That idiom
is the answer to most of the flakiness below and should be applied more widely.

## Tests per area

`src` column = unit tests (inline modules *and* the parallel `src/<mod>/tests/`
directories — note that `src/tui/keys.rs` looks untested at file level but its
20 tests live in `src/tui/tests/keys.rs`, which is easy to misread);
`tests` column = integration.

| Area | src | tests/ | notes |
|---|---|---|---|
| worker lifecycle: restart / restore / kill / forget / prune / approve / deny / status-channel | ~30 | **~70** | all inside `tests/lifecycle.rs` |
| spawn & launch planning | ~15 | ~35 | `lifecycle` 7, `install` 14, `harnesses` 11, `commfix-a1-spawnwarn` 3 |
| `worker wait` | 0 (`src/worker/wait.rs` has no tests) | **23** | 10 `lifecycle`, 7 `team`, 3 + 3 in `commfix-*` |
| messaging (send/broadcast/park) | 34 | 25 | |
| inbox / outbox / cursors | 37 | 22 | `inbox` 16, `artifact-protocol` 6 |
| feedback & status channel | 9 | 24 | incl. `commfix-w2-submit` 4 |
| team / objective | 18 | 24 | |
| locks (`mx lock`, registry flock) | 12 | 12 | |
| registry / store / tree / master / state mode | **62** | 13 | `master` 10, `global_state` 1, `history` 2 |
| config / install / doctor / harness drivers | 82 | 36 | |
| CLI surface, help, dispatch, arity | 42 | 11 | `cli-parsing` |
| sanitize / display safety / hostile input | 31 | 11 | + `src/robustness.rs` 11 |
| tmux adapter | 27 | — | argv pinned indirectly by everything |
| TUI / term / dashboard | **142** | **1** | 25% of all unit tests; see gap 4 |
| capture | 6 | 1 | |

Two structural facts fall out:

* `tests/lifecycle.rs` is a 4,332-line, 113-test monolith holding **eight**
  distinct areas (spawn, restart, restore, kill/prune, approval, wait, status
  channel, messaging). At 364 `mx` spawns it is also the slowest binary and the
  one whose single failure blocks the most signal.
* Four files are named after fix waves, not subsystems:
  `commfix-a1-spawnwarn`, `commfix-a1-wait`, `commfix-w2-submit`,
  `commfix-w3-wait` (13 tests). Their tests belong in `lifecycle.rs`,
  `feedback.rs` and `inbox.rs`; they exist as separate binaries only because of
  the wave they came from. Two more name themselves after tickets
  (`spec01_*` ×5, `tst02_*` ×12 inside `lifecycle.rs`), so a reader cannot tell
  from the file layout which subsystem a test protects.

## Where setup is duplicated

1. **Hand-rolled process env — 13 sites outside `tests/common`.** `Project::run_env`
   already does PATH-prepend + `scrub_worker_env` + `MX_STATE_MODE=local` +
   `MX_STATE_HOME` + isolated `HOME`. Six call sites rebuild that by hand:
   `lock.rs:13-38` (which even documents *why* it must match — a bug already
   paid for), `commfix-w3-wait.rs:25-38`, `lifecycle.rs:673-685`, `lifecycle.rs:715-722`,
   `lifecycle.rs:2140-2155`, `lifecycle.rs:2188-2196`, `lifecycle.rs:4015-4025`,
   `dashboard-repaint.rs:56-67`. Six of these copy `scrub_worker_env(&mut command)`
   verbatim. A `Project::command(args) -> Command` builder (returning the
   pre-configured `Command` so a test can `spawn()` instead of `output()`) would
   delete ~120 lines and remove the class of bug where a new `MX_*` variable is
   scrubbed in one copy and not another.
2. **Record-file readers — 6 hand-written variants of the same thing.**
   `lifecycle.rs:456,476,493` (`record_file_text` / `record_text_field` /
   `record_number_field`), `lifecycle.rs:1815` (`spawned_record_text`),
   `commfix-w3-wait.rs:48,66` (`record_file`, `rewrite_record_field`),
   `commfix-w2-submit.rs:20,34,43,62,74`, `messages.rs:487` (`record_file_for`),
   `team.rs:581` and `commfix-a1-spawnwarn.rs:39` (`record_segment`), plus
   `artifact`/`feedback` string scraping. Each re-implements "walk
   `.mx/workers/*.json`, find the one whose text contains `"name": "x"`, then
   parse one field by hand". That is ~250 lines of duplicated, brittle
   pseudo-JSON parsing — and it pins the *pretty-printed on-disk format* as a
   contract, which is exactly what the `--json` CLI output is supposed to hide.
   One `common::record(p, name) -> Record { path, text, field(), set_field() }`
   helper covers all of it.
3. **Config fixtures — three `write_config` functions with two different
   signatures.** `common::write_config(&Path)` (233 uses), `common::write_omp_config`
   (3), and `tests/harnesses.rs:150 write_config(&Project, &str)` which *shadows*
   the imported `common::*` one. That shadowing compiles today but is a trap in a
   22-crate suite; `harnesses.rs` also re-implements the env isolation
   (`iso_env`, `iso_env` → `run_iso` → `run_env`) on top of `common`.
4. **Fixture literals.** The same worker-record JSON literal is written by hand in
   `common::write_record`, `dashboard-repaint.rs:28-38`,
   `lifecycle.rs:1642`, `src/worker/identity.rs` (×2) and
   `src/robustness.rs:18`. Field order differs between copies, which is exactly
   the kind of drift `common::write_record` exists to prevent — it should gain an
   `..defaults()` builder form and be used everywhere.
5. **`tests/common/mod.rs` carries dead infrastructure.** It has
   `#![expect(dead_code)]`, so nothing flags helpers no test calls:
   `send_text_to` (0 uses), `set_pane_tty` (0 — despite a 4-line doc comment
   describing the `#{pane_tty}` map it feeds), `fake_sessions_at` and
   `set_fake_sessions_at` (0, only reachable via their `Project` methods). The
   fake tmux script's own failure table is largely dead: of ~30 documented knobs,
   **19 are never set by any test** — `MX_FAKE_{HAS_SESSION,NEW_SESSION†,
   RESPAWN_PANE,LIST_SESSIONS,CAPTURE_PLAIN,CAPTURE_ALT,SEND_KEYS,PASTE_BUFFER†,
   DELETE_BUFFER,KILL_SESSION,KILL_SERVER,SET_OPTION,SET_ENVIRONMENT,BIND_KEY,
   SWITCH_CLIENT,ATTACH_SESSION,DISPLAY_MESSAGE}_FAIL/EXIT`, plus
   `MX_FAKE_PANE_TTY`, `MX_FAKE_CLIENT_TTY` and `MX_FAKE_TMUX_FAIL`
   († only `NEW_SESSION` and `LOAD_BUFFER` are used, once each). That is ~120
   lines of shell — `fake_fail`, `check_segment_fails`, the `pane-ttys` branch,
   the `-a` sweep's tty read — that no test executes, so it can rot silently and
   the comments claiming it works are unverified.

## Behaviour with no behavioural test

Ranked by risk, each verified by grep rather than inference:

1. **The attach/open path has zero tests.** No test in `tests/` contains
   `attach-session`, and the fake tmux's `MX_FAKE_ATTACH_SESSION_FAIL` is unused.
   That means `mx worker open NAME` (and its aliases `worker attach`, `attach`,
   `worker go`, `go`, `open`, plus top-level `open`/`attach`/`go`), `mx back`, and
   `mx spawn --open` — six spellings of one command with a real
   `tmux.attach(session)` syscall inside an interactive terminal — are untested
   end to end. `mx tui` itself appears exactly once in `tests/`
   (`cli-parsing.rs:165`, asserting it "refuses an extra positional"), so the
   adjectival surface of the whole dashboard entry point is pinned only by
   `dashboard-repaint.rs`.
2. **19 tmux failure branches are unexercised.** The suite proves mx behaves when
   `new-session` or `load-buffer` fails and when `list-panes` is truncated, and
   nothing else. What does `mx worker send` print when `send-keys` fails? What does
   `mx worker kill` do when `kill-session` fails mid-prune? What does the dashboard
   do when `switch-client` fails? The fake already models all of these; the
   assertions do not exist. The failure text is user-facing and unguarded.
3. **No cross-process registry write race.** Concurrency *is* tested — but
   in-process threads (`src/lock/acquire.rs` ×4, `src/registry/tests_record.rs:190`,
   `src/inbox/tests.rs:879,908`, `src/worker/broadcast.rs:273`) plus exactly one
   two-process test, `two_senders_to_the_same_pane_are_serialised_not_merged`
   (`lifecycle.rs:261`). Nothing spawns two `mx` processes that both call
   `worker spawn`/`worker status`/`worker submit-result` on the same record,
   which is the production case the registry flock exists for. `spawn_is_idempotent_and_validates_names`
   is sequential.
4. **The pty/event loop is pinned by one test.** Everything above it is genuinely
   well covered (`src/tui/tests/` = 69 tests over keys, filter, render, layout,
   log, feed; `src/dashboard/` = 35). What has no fallback test is the layer that
   only needs a real descriptor: raw mode, `flush`, resize/`SIGWINCH`, and the
   attach→resume repaint. `src/tui/mod.rs`, `src/tui/paint/mod.rs`,
   `src/tui/state.rs` and `src/dashboard/mod.rs` (2 tests) hold that loop, and
   `dashboard-repaint.rs` is its *only* behavioural test.
5. **JSON output has no shape-level pin** (see contract 3): substring assertions
   cannot detect a nested restructure, and there is no golden-file or
   parse-and-compare test for `worker list --json`, `worker inbox --json`,
   `master --json` or `worker messages --json`.

Note the inverse case, which is healthy: `src/robustness.rs` (11 hostile-input
tests, in-process, fast) and `src/doc_refs.rs` (a rustdoc-subset link checker)
are exactly the kind of cheap wide coverage the suite needs more of.

## Timing- and load-sensitive tests

The suite is deliberately written to avoid sleeping — 13 sleeps total — but the
ones it has are on the critical path because nextest runs each test in its own
process, so the wall clock is set by the *slowest single test*, not the sum.

| Test | Mechanism | Failure mode under load |
|---|---|---|
| `lifecycle::wait_idle_waits_a_full_quiet_period_after_it_starts` | asserts `elapsed >= 5s` **and** `elapsed < 20s` around a `--timeout 30` wait | the lower bound is a real 6 s quiet window; on a loaded box the upper bound is the only cushion, and the comment admits it ("leaves room for a loaded machine") |
| `commfix-w3-wait::cli_wait_reports_a_worker_that_disappears_mid_wait` (and the two siblings) | `sleep(2)` → mutate state → `sleep(3)`/`sleep(2)` → assert the child's report, with `--timeout 30` | the mutating thread races the wait loop's poll cadence; nothing synchronises the two except elapsed time |
| `lifecycle::wait_rejects_a_typo_quickly_and_tolerates_a_late_spawn` | a thread sleeps `UNKNOWN_NAME_GRACE_SECS/3` and plants the record; asserts `elapsed < 15s` for the rejection | tied to a constant duplicated in `tests/common` (`UNKNOWN_NAME_GRACE_SECS = 2`) exactly to avoid this, but the race remains |
| `lifecycle::wait_unblocks_when_a_pending_worker_is_{denied,approved}` | `sleep(2)` mid-wait, then elapsed bounds | same pattern |
| `commfix-a1-wait::*` | `--timeout 1` / `5` / `10` with elapsed assumptions | a 1 s timeout on a cold page cache is tight |
| `dashboard-repaint` | `(sleep 2; printf '\r'; sleep 2; printf 'q'; sleep 1) \| script -qec 'stty rows 24 cols 80; mx'` → asserts `\x1b[2J\x1b[H\x1b[0m` occurs ≥4× and `\x1b[<n>;1H` ≥20× | **the worst offender**: 5 s fixed, requires `script` + `stty` + a writable pts (fails in a bare container), and if the dashboard has not painted within the first 2 s the `\r` lands on the wrong screen and every content assertion fails |
| `lock::a_second_holder_waits_for_a_free_slot_and_times_out`, `src/lock/*` | `--ttl 60s` holders, `sleep(25ms/150ms)`, `sleep(ttl)` in `src/lock/release.rs:48` | short TTL waits are scheduling-sensitive under `-j` oversubscription |
| `src/worker/session.rs:285-304` (§×`sleep(1100ms)`) and `src/worker/team_spawn.rs:40,75` (`sleep(250ms)`) | pins the parked-enter retry cadence and the team stagger | 1100 ms × 3 presses is the largest single unit-test cost, and it is a *product* constant (free-pi drops the first Enter), so it cannot be shortened without changing behaviour |
| `src/tmux/run.rs:110` backoff probe | microsecond spins | benign |
| `src/worker/identity.rs` ×3 tests | `env::set_var("PATH"/"TMPDIR"/"MX_TMUX_SOCKET")` guarded by **three separate `static ENV: Mutex<()>`** (`:645`, `:713`, `:802`, `:875` — function-local, so each is a *distinct* mutex) | process-global env mutation with **no mutual exclusion between the tests that do it**. Harmless under `forge test --fast`/nextest (process per test, and `ci.yml` uses `cargo nextest run`), but **live under `cargo test`, which `AGENTS.md` still documents as a working fallback**. `identity.rs` also writes a socket file into the *real* `crate::util::socket_dir()` and empties `PATH`, so the race can break unrelated tests in the same binary |
| everything integration | 817 `mx` fork+exec of a multi-MB debug binary | the floor on feedback time; not a flake |

Two more environmental dependencies worth flagging: `python3` (2 tests) and
`script` + `stty` + a pty (1 test). Neither is declared anywhere; CI gets them
free from `ubuntu-24.04` but a dev container may not.

`ci.yml`'s test job runs `cargo nextest run --workspace` with **no
`nextest.toml`**: no retries, no per-test timeout, no `slow-timeout`. A hung
`worker wait --timeout 30` test burns until the 30-minute job timeout.

## How I would restructure

Ordered by (feedback gained) / (work). Nothing here contradicts the repo's
stated principles; it mostly applies existing patterns more widely.

**1. Collapse the 22 integration binaries to ~8 and rename by subsystem.** One
crate per area — `lifecycle` (split further, see 2), `messaging`, `registry`
(absorbs `master`, `global_state`, `history`, `lock`), `harness` (absorbs
`install`, `harnesses`, `doctor`), `cli` (absorbs `cli-parsing`), `safety`
(absorbs `sanitize`, `capture`), `tui`, `feedback` (absorbs `commfix-w2-submit`),
`inbox` (absorbs `artifact-protocol`). Fold `commfix-*` into their subsystem
files. Fewer crates = less link time, less duplicated `use common::*` boilerplate,
and a failure names a subsystem instead of a fix wave.

**2. Split `tests/lifecycle.rs` (113 tests, 4,332 lines) into
`lifecycle/{spawn,restart,restore,kill,approve,wait,status}.rs` fragments** with
`mod common; use common::*` at the top. Keep the 176-line
`end_to_end_lifecycle_contract` as the one deliberate long story; move the
`spec01_*`/`tst02_*` names into the subsystem file and drop the ticket prefixes
(the comment above each test already carries the provenance, which is the part
worth keeping).

**3. Kill the load sensitivity at the source.** Three concrete moves:
* Add a test-only clock seam to `worker wait` (the policy already reads its
  cadence from a constant) so `wait_idle_*`, `wait_unblocks_*` and the
  `commfix-w3` trio assert *which ticks fired* rather than *how long it took* —
  the same trick `src/registry/lock.rs` uses for `workers_dir_calls`. This is the
  single biggest flake reduction available and it costs one `#[cfg(test)]`
  counter plus an `Instant` provider parameter.
* Replace `dashboard-repaint`'s `sleep 2; printf '\r'` choreography with a
  scripted input stream driven by the dashboard's own readiness signal (or, at
  minimum, poll the typescript for the first clear instead of sleeping a fixed
  2 s), and gate the test on `script`+`stty` presence so a container skips
  instead of failing.
* Give the three `identity.rs` env tests **one** shared mutex (move
  `static ENV: Mutex<()>` to the module level) and make them skip when
  `socket_dir()` is not writable, so `cargo test` remains a real fallback.

**4. Add `nextest.toml`** with `slow-timeout = { period = "20s", terminate-after = 2 }`
and `retries = 1` for the integration binaries — CI currently has no guard at
all, and `forge test --fast` already supports `--retries`/`--slow` that nobody
uses.

**5. Hoist the duplicated setup into `tests/common`** in this order (each is
mechanical and independently reviewable): a `Project::command()` builder (§dup 1,
~120 lines deleted); a `common::record` reader/writer replacing the six hand-rolled
field scrapers (§dup 2, ~250 lines deleted); rename `harnesses.rs::write_config`
to `write_harness_config` to remove the shadow (§dup 3); replace the five
hand-written record literals with `write_record` (§dup 4); delete
`send_text_to`, `set_pane_tty`, `fake_sessions_at`, `set_fake_sessions_at` and the
19 unused fake-tmux knobs — or better, **use them**: the failure knobs are the
cheapest behavioural coverage in the repo (gap 2).

**6. Pin the gaps, cheapest first.**
* The 19 tmux failure branches: one table-driven test per verb
  (`for verb in [...] { set MX_FAKE_<VERB>_FAIL, assert exit≠0 and a named
  message }`) — reuse the existing `SPAWNABLE`-style table from
  `tests/harnesses.rs:47`. This is the highest value-per-line change available.
* `attach/open`: one test per spelling asserting the `attach-session` argv
  (the fake already logs it), plus one asserting the `ATTACH_SESSION_FAIL`
  message. Five minutes of work for six untested verbs.
* A two-process registry race test (two `Command::spawn` of `mx worker status`
  on the same name, then assert the record is intact) — the `two_senders`
  test is the template.
* A real JSON check without a dependency: a ~40-line `common::json` value parser
  (object/array/string/number/bool) is enough to replace every
  `out.contains("\"parent\":\"lead\"")` with a field lookup, delete the `python3`
  dependency, and make a nested shape change fail loudly. Given the zero-deps rule
  this is the only route to a shape contract.

**7. Keep as is:** the argv-log contract, the in-process help/surface/doc_refs
pins, `src/robustness.rs`, the allocation and call-count probes, and the
`fake tmux on PATH` hermeticity (no real tmux, no real harness, isolated `HOME`).
Those are the parts that make the suite trustworthy.

**Expected effect.** Renames + binary collapse: faster link, clearer failures, no
behaviour change. The clock seam plus the `dashboard-repaint` rewrite removes the
three tests that fail on a loaded machine. Together with `nextest.toml` timeouts,
the suite should get *more* deterministic while staying at roughly today's ~45 s
*(claimed)* — the floor is now the 1100 ms × 3 parked-enter sleeps in
`src/worker/session.rs` and the deliberate `--timeout` waits, both of which are
product behaviour worth keeping.

## Appendix: file inventory

```
tests/common/mod.rs            1052   1 fake tmux + Project harness (4 run variants)
tests/lifecycle.rs             4332  113  spawn/restart/restore/kill/wait/status/messages/list
tests/sanitize.rs               814   11  escape injection across every channel
tests/messages.rs               711   16
tests/team.rs                   702   18
tests/feedback.rs               643   20
tests/inbox.rs                  572   16
tests/master.rs                 534   10
tests/install.rs                531   14
tests/cli-parsing.rs            435   11  free-text arity, option-looking payloads
tests/harnesses.rs              406   11  table-driven over all built-ins
tests/doctor.rs                 267   11
tests/commfix-w2-submit.rs      263    4  ticket-named
tests/lock.rs                   262   12
tests/commfix-w3-wait.rs        229    3  ticket-named
tests/objective.rs              199    6
tests/artifact-protocol.rs      199    6
tests/commfix-a1-spawnwarn.rs   153    3  ticket-named
tests/dashboard-repaint.rs       96    1  the only pty test
tests/commfix-a1-wait.rs         77    3  ticket-named
tests/global_state.rs            63    1
tests/history.rs                 49    2
tests/capture.rs                 27    1
```
