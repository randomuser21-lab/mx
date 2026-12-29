# Architecture

mx is a dependency-free Rust binary for Linux (~57k lines across `src/`, plus a
~15k-line integration suite) that starts and supervises coding harnesses in tmux and
renders a dashboard above them. This page is the map: read the flow, then only
the module your task names. You should not need to read a source file end to
end to find where a change belongs.

## 30-second model

- A **worker** is a detached tmux session plus one JSON record.
- **tmux is the supervisor.** `mx` is a short-lived client; quitting the
  dashboard leaves sessions running. There is no mx daemon.
- **By default, one project root = one registry = one tmux socket.** A linked
  git worktree is its own root and therefore its own dashboard world.
- **CLI text is the interface.** The static help pages in `src/vocabulary/help.rs` are
  authoritative and answer before config loading.
- **The CLI is the whole control surface.** mx once also shipped a stdio tool
  server and a per-harness tool allowlist; the project owner had both removed,
  with their wiring, on purpose. A worker is driven by `mx` on its PATH and
  nothing else, so do not add a server, a tool list or an allowlist back on top
  of it.
- **Tests pin the wire format.** `tests/` drives a per-socket fake tmux script
  and asserts on the argv log. Changing a command line is changing a contract.

```text
argv
  -> parse globals (--root, --socket)
  -> resolve root: --root > MX_PROJECT > nearest .git / .mx
  -> load config: compiled defaults < global < project
  -> dispatch
       |-- static help page                        (src/vocabulary/help.rs)
       |-- worker / registry / tmux verbs          (src/worker/ et al.)
       |-- mx install: the project instructions block (src/config/instructions.rs,
       |               file chosen by HarnessSpec::instructions_file)
       `-- dashboard: render -> key -> tmux attach (src/tui/ + src/term/)
```

A spawn flows through `worker::spawn`: ask the harness driver (`src/harness/`)
for its launch plan, build the harness command from
`src/config/`, persist the record through `src/registry/`, then create the
session through `src/tmux/` (plus the status hint and return-key
binding). The prologue lists the registry once and derives the duplicate-name
check, the session-occupant check, the inferred orchestrator and the nesting
depth from that one list; three separate listings used to cost 170 ms of a
360 ms spawn at 1000 workers. The session setup is one tmux invocation instead
of one per environment variable, and a successful `list-panes` probe stands in
for the closing `has-session`.

The record is written first, with a `starting` mark that the launch removes once
the harness runs. While the mark holds, no command takes the missing session for
an exit; it expires after 60 seconds, so a killed mx cannot leave it for ever. If
the session cannot be created, the record is removed, or the previous one is put
back when this was a restart. It is kept only when tmux did not say whether the
session exists. `mx restore` holds `restore.lock` in the state directory, so two
dashboards opened after a reboot do not start every worker twice.

A harness whose CLI rejects a positional prompt (`freepi`, `freebuff`)
gets its brief and task typed into the pane after it paints, since argv cannot
carry them.
A status change is computed only in `src/worker/`; the dashboard and the CLI
read the same records. Which source decides a worker is finished is tmux for every harness.

## Module map

Line counts are approximate and only to warn you about file size. Read a window
around the function, not the file.

A module that grew past ~500 lines is a directory: `module/mod.rs` declares the
submodules and re-exports the public surface (`pub use`), so `crate::module::X`
paths are unchanged. Most non-test submodules stay under ~500 lines, but a few
now grow past it (`dashboard/actions`, `dashboard/refresh`, some builtins).
Counts below are real `wc -l` totals over each module's `.rs` files, tests
included. The map below names
the directory; read `mod.rs` first, then the submodule the task names.

| Module | ~Lines | Owns | Read when |
|---|---:|---|---|
| `src/main.rs` | 100 | crate root: `mod` declarations + `main`; all CLI logic lives in `cli/` | adding a module, or the top-level entry |
| `src/cli/` | 1100 | argv, global options (the post-command strip takes its value flags from the command table), dispatch, socket resolution, `resolve_root` | adding or changing a command, flag, or top-level flow |
| `src/vocabulary/surface.rs` | 1500 | the one command table: canonical path, aliases (documented/hidden), flags, free-text arity, usage, page | adding a verb, an alias, a flag, or a command-list line anywhere |
| `src/commands/` | 4900 | every `cmd_*` body: list, spawn, spawn-team, capture, inbox, messages, broadcast, status, wait, watch, restart, kill, children, doctor, log, models, objective, feedback, install, config, init, back, open, restore, approve, deny, prune | changing what a CLI command does after dispatch |
| `src/registry/events.rs` | 900 | worker lifecycle event log (`events.jsonl`, rotated at 4 MiB to `events.jsonl.1`, with `events.state` as its index), dedup against the last event per incarnation, and the `[notifications] on_worker_finish` hook (inside `registry/` so transitions are recorded by the registry itself) | changing the event schema, watch cursor or finish hook |
| `src/registry/result.rs` | 200 | which result line of an outbox speaks for a worker: the project and incarnation stamp, the last result, the 64 KiB cut | changing what a result line carries or who believes it |
| `src/worker/conversation.rs` | 100 | what a restart resumes: the recorded conversation, or the reason to start over | changing what `restart` and `restore` do with a conversation |
| `src/vocabulary/help.rs` | 2200 | the static help pages and the one `page_for` resolver; they answer before config loads, alongside the table in `vocabulary::surface` — the two form one level that `config`, `harness` and `commands` all read | adding a command's `--help`, or fixing what an option list promises |
| `src/skill.rs` | 52 | the orchestrator playbook and checklist baked in with `include_str!` | changing `mx orchestrator-skill` |
| `src/dashboard/` | 3400 | the dashboard loop (`mod.rs`), refresh thread (`refresh`), key/action bridge (`actions`), draw | changing what a tick does or how the list is refreshed |
| `src/tui/` | 5700 | dashboard `App` state, `handle_key` (`keys`), filter/tree/state, and `tui/paint/` (compose/paint, rows, overlays) | changing keys, state, screen flow, layout or styling |
| `src/term/` | 2100 | raw `/dev/tty`: ioctl size, `poll` wait, key parser, ANSI/width handling | changing terminal input and output |
| `src/worker/` | 6800 | spawn, spawn_team, restart, restore, kill, wait, refresh, broadcast; per-pane serialised send (lock failure is an error, no lock-free fallback); **all** status transitions; launch env | changing how a worker starts, stops, resumes, reports status, or who mx thinks is calling |
| `src/registry/` | 6900 | `Worker` record, JSON store, flock, tree order, status channels, snapshot memo | changing the record shape, listing, ordering, persistence, or self-reports |
| `src/tmux/` | 2500 | every tmux call: exact targets, new session, capture, send, panes, pane ttys, liveness, status hint; `launch.rs` carries a launch through tmux unchanged (16 KiB request limit, private script, literal `-c` path) | changing how mx talks to tmux; never call tmux elsewhere |
| `src/docs.rs` | 200 | the documentation compiled into the binary: `mx docs [TOPIC]` prints `docs/*.md` with no checkout, no config and no network | adding a doc topic, or changing what `mx docs` prints |
| `src/vocabulary/` | 3700 | the command vocabulary: the verb table (`surface.rs`) and the static pages (`help.rs`), which reference each other and nothing above them | adding a verb, a flag or a page |
| `src/config/` | 3700 | dependency-free TOML subset, defaults < global < project, placeholders (model only in `model_args`), harness command building, the worker brief and the project instructions block (`instructions.rs`), built-in harness names in that block | adding an arg, placeholder, or config key, or changing what `mx install` writes |
| `src/identity.rs` | 1100 | caller identity: resolve the controlling tty against tmux pane sessions, then the environment fallbacks; parent inference and name generation | changing who mx thinks is calling |
| `src/harness/` | 2200 | one `Builtin` per harness in `builtins/<name>.rs` (launch spec, driver, the instructions file it reads, login marker) + the `BUILTINS` registry, the single source of the harness list every surface renders; identity is the `Builtin` (no enum) | adding/removing a built-in harness (one file + one registry line) |
| `src/feedback/` | 500 | machine-wide `feedback.jsonl`: append, rotate, read, identity from env/record; the only human channel left | changing what a problem report stores or where it lands |
| `src/inbox/` | 3500 | worker `OUTBOX.jsonl` reader, result-line writer, persisted per-reader cursor (at-least-once), path-safe channel names | changing worker reporting or cursor semantics |
| `src/messages/` | 2800 | outbound message log: one JSON line per delivered send, read back with the inbox's cursor discipline; queues a line it could not write to the shared log in the sender's own maildrop until the host drains it | changing what a send records or how a worker's messages are replayed |
| `src/feed/` | 1100 | per-worker line counts over `OUTBOX.jsonl` and the message log, from `stat` alone when size and mtime are unchanged | changing what the unread badge counts or how a pass avoids reading it |
| `src/objective.rs` | 400 | shared objective document: slug, `objectives/<slug>.md` in the state directory, bounded brief text | changing how a team shares one goal |
| `src/util/` | 2600 | slug, fnv1a, atomic write (mode-preserving), shell quote, sanitize, display width | adding a stateless helper; do not grow another util module |
| `src/log.rs` | 800 | the project diagnostics log: `mx.log` in the state directory, one line per event, 1 MiB rotation, `mx log` reader | adding a failure path that must survive the session, or changing the log format |
| `src/robustness.rs` | 300 | test-only robustness pass (`#![cfg(test)]`): worker-controlled channels fed malformed/oversized data must return without panicking or unbounded reads | changing hostile-input handling; exact error text is pinned by per-module tests |
| `tests/` | 15300 | fake tmux `PATH` shim (`common/mod.rs`), argv/JSON contract, end-to-end command tests (`lifecycle`, `team`, `inbox`, `sanitize`, `install`, `commfix-*`, ...) | changing any argv, env var, launch flag, or JSON shape |

### Dependency graph: a DAG, not a cycle

Regenerated from `crate::<module>` references in production code (method
below), the module graph is acyclic: there is no non-trivial strongly
connected component. `util` (with `log` just above it) is the floor, `cli` and
`commands` sit on top, and every other module has a single direction:

```text
# Edges (production code, acyclic)
log -> util
objective -> util
harness -> log, util
vocabulary -> harness, util
config -> harness, objective, util, vocabulary
term -> log
tmux -> log, term, util
registry -> config, log, util
identity -> config, log, registry, tmux, util
inbox -> log, registry, util
messages -> identity, inbox, log, registry, util
feed -> inbox, messages, registry
worker -> config, harness, identity, inbox, log, messages, objective, registry, tmux, util
tui -> config, feed, inbox, registry, term, util, worker
dashboard -> config, feed, inbox, log, registry, term, tmux, tui, util, worker
feedback -> log, registry, util
docs -> util
doc_refs -> tui
cli -> commands, config, dashboard, docs, tmux, util, vocabulary
commands -> config, feedback, harness, inbox, log, messages, objective, registry, tmux, util, vocabulary, worker
```

Why the tricky edges go one way:
- `registry/events.rs` lives inside `registry`: every transition is recorded by
  a registry save or status merge, so the registry owns the event log. The
  finish hook reads `Config`, and `config` no longer calls `registry` (the file
  lock and TOML quoting it needed moved to `util`).
- `harness` no longer writes instructions: it returns
  `instructions_file(harness)` and `commands/install` calls
  `config::instructions::write_instructions`.
- `identity` was lifted out of `worker`: `messages` resolves the caller through
  it, and `worker` re-exports the same items.
- `ResultHead` lives in `inbox`, so `tui` no longer references `dashboard`.

Method (reproducible, Python): for each `src/**/*.rs`, the source module is
the first component below `src/`. Exclude whole-file test modules (`tests.rs`,
`*_tests.rs`, `tests_record.rs`, `tests_snapshot.rs`, `test_support.rs`,
`*/tests/*`) and `src/robustness.rs`, then remove every inline
`#[cfg(test)] mod <name> { ... }` block. Count `crate::(<name>)` with a regex,
keep targets among the modules declared by `mod` in `src/main.rs`, drop
self-references, and check that the graph has no cycle (Tarjan/Kosaraju).
References are textual, so intra-doc links outside test modules count; link a
module only when its layer allows it.

## Where to change what

| Task | Start | Then | Pinned by |
|---|---|---|---|
| Add or change a CLI command/flag | `src/vocabulary/surface.rs` row + `src/vocabulary/help.rs` page, `src/cli/` parser and dispatch | the `cmd_*` body in `src/commands/` | `tests/` command tests |
| Change spawn/restart argv, env, launch flags | `src/worker/` | `src/config/` placeholders | fake tmux log assertions |
| Change lifecycle events or the finish hook | `src/registry/events.rs` | `src/registry/store.rs`, `src/registry/status.rs`, `src/worker/refresh.rs`, `src/commands/watch.rs`, `src/config/` | `tests/events.rs` |
| Change a worker record or `list --json` | `src/registry/` | `src/commands/` JSON output | `tests/` JSON shape |
| Change tmux behavior | `src/tmux/` | - | command tests |
| Add a harness or built-in args | a new `src/harness/builtins/<name>.rs` (spec + driver + install) + one `mod`/array line in `builtins/mod.rs` | `mx doctor`, the help pages that render `builtin_names()`, `docs/agent-tools.md` | config + harness tests |
| Change the feedback box | `src/feedback/` | `src/commands/` (`mx feedback`), docs | feedback unit + integration tests |
| Change the dashboard | `src/tui/paint/` (compose/paint), `src/tui/` (keys/state) | `src/dashboard/` loop and refresh thread, `src/term/` | tui injection + `paint_only_rewrites_changed_rows` |
| Change worker inbox or a result report | `src/inbox/` | `src/commands/` `submit-result`, `src/registry/` `has_outbox` field | inbox and submit-result tests |
| Change the shared objective | `src/objective.rs` | `src/worker/` spawn/restart, `src/config/` `brief`/`Vars`, `src/commands/` `cmd_objective` | objective tests |
| Add a logged failure or warning | `src/log.rs` `error`/`warning` | the failing call site in `src/commands/`, `src/worker/` | the log integration test |
| Change what `mx install` writes | `src/config/instructions.rs` | `src/commands/install.rs`, `harness::install`, `HarnessSpec::instructions_file`, the `INSTALL_HELP` page, the `<!-- mx:begin -->` block in `AGENTS.md` | `config::instructions` and `tests/install.rs` |

## The dashboard

`mx` with no arguments is the one interactive surface, and it is deliberately
boring about two things: it must not spawn processes per frame, and it must not
repaint what did not change.

- **Render is compose + diff.** `tui::compose(&app, w, h)` returns a
  `tui::Frame`: one styled `String` per terminal row, built from `Line`
  builders that sanitize untrusted text (`Line::push_data` →
  `util::push_display`, which walks the string once and appends only what fits)
  and truncate on the way in. `tui::paint(&frame, prev, &mut out)` then emits
  only the rows whose text differs from the previous frame, as `\x1b[row;1H…`
  absolute moves. An idle dashboard writes zero bytes.
- **Every row is exactly `width`.** A row shorter than the frame leaves the
  previous frame's tail visible, and a row wider than it wraps, so the next
  row's cursor move lands on the wrapped remnant and the screen fills with
  debris. Rows are padded and truncated by display columns (`display_width`,
  never `chars().count()`), a wide character that would cross the boundary is
  dropped rather than pushed, and `paint` never emits a newline: only
  `\x1b[row;colH` moves. A frame bigger than the terminal is not the goal —
  the dashboard minimum is 48x12 and the guard path still blanks every row.
- **Columns are counted per rendered cluster, never per code point.** A
  variation selector (`❤️` is two columns, not one), a ZWJ join (`👨‍👩` is two,
  not four) and a regional-indicator pair (a flag is two, not two per letter)
  all break the sum-of-code-points shortcut, in both directions: a row measured
  short draws wide and wraps, a row measured wide leaves a stale tail. So
  `Line::push` clips through `util::push_display` — the same cluster walk as
  `display_width` — and `wrap` breaks long tokens with `util::boundary_at`
  instead of indexing characters.
- **A text field measures the same way the row does.**
  `paint::forms::field_line` scrolls its window, snaps the cursor and cuts
  `before`/`cur`/`after` on *rendered cluster* boundaries
  (`util::cluster_len` + `util::display_width`). Measuring per character made a
  ZWJ sequence count 6 columns where the row draws 2 and put a reverse-video
  cursor block on a zero-width combining mark; both split a cluster the
  terminal then draws as two glyphs.
- **The new-worker form asks for four things.** Name, harness, model, task —
  `NewAgentForm` has no tool-policy field, so `FORM_MIN_SIZE` is 50x21 for a
  19-row box. No verb is gated: the tool allowlist is gone, and with it the
  field the form would have had to explain.
- **Captured pane text cannot move the cursor.** Worker output is untrusted, so
  `sanitize_terminal_text` / `display_safe` / `push_display` strip every control
  character except a kept newline, expand a tab to four spaces (a terminal
  would otherwise jump to the next 8-column stop) and drop the carriage
  returns, vertical tabs and form feeds that would send the cursor back to
  column 0 or down a line. `\x1b[2J` and every other escape sequence is
  consumed by the sanitizer before any measurement happens.
- **Resize is a full repaint.** A new `Terminal::size()` clears the screen and
  drops the cached frame, because a frame composed for the old geometry would
  diff away the rows and columns the terminal has just revealed.
- **Overlays own the screen.** A modal composes a dimmed row for every line it
  covers, so switching screens means `Terminal::clear_screen()` plus dropping
  the cached frame — never diffing the browse picture against a dialog.
- **The filter is list-local.** `/` opens a prompt whose keystrokes narrow
  the list case-insensitively over worker name, harness, status and task;
  `enter` keeps the filter applied, `esc` clears it. With no filter the
  shown set is not even built (`shown_indices` returns `None`), the
  selection follows the same record or snaps into the shown set, and a
  filtered row whose parent is hidden becomes a root-level row
  (`tree_rows_filtered`) instead of drawing a guide to nowhere. An empty
  result shows a hint instead of wedging the list. The
  per-tick `snap_selection` costs one comparison in that state: it only walks
  a shown set when a filter is applied.
- **Unread is measured, not guessed.** A worker reports through two
  append-only channels: its outbox (`OUTBOX.jsonl` beside the session) and its
  message log (`workers/<stem>.messages.jsonl` in the state directory). `feed::Counter`
  runs inside the refresh thread, keeps the byte length and line count it last
  measured per channel, and on each 2 s pass stats both files and reads only
  the appended bytes to extend the count — two syscalls per file per pass,
  nothing read when nothing changed, and a full recount instead of a huge read
  when a file grew past 1 MiB or shrank. The dashboard keeps two maps in `App`:
  `feed` (the latest count, shipped with each `tui::Refresh`) and `seen` (the
  count it has already displayed). `unread_for` is their difference, so the
  badge is a subtraction at paint time and `compose` still touches no
  filesystem. A worker starts at zero read lines — the dashboard has displayed
  nothing yet, so everything its channels hold is unread — and attaching to a
  worker raises `seen` to `feed` for it, the way opening an inbox
  clears its unread count. The row shows `•N`, capped at `•9999+` so a long
  history cannot crowd out the name. The budget is asserted, not argued:
  `Counter::cost` records what the last pass did — one `stat` per channel, one
  `opened` per file actually opened, and the bytes read — as three plain
  integers, so a 1000-worker test can require `opened == 0, bytes_read == 0`
  on an idle pass and exactly one open for the delta when a file grows.
- **`?` is a real overlay.** The help box composes over dimmed rows, every
  dismiss key (`?`, `q`, `esc`) returns to Browse, and none of them may quit
  the dashboard. Its key table (`tui::HELP_ROWS`, 14 rows) is taller than any
  small terminal, so the overlay is a *window* on it: the scroll position lives
  in `Screen::Help { scroll }` — not in `App`, and `screen_id` stays 5 so a page
  only repaints — and `pgup`/`pgdn`/`home`/`end` walk it. `tui::help_window`
  sizes both the window the keys move and the rows `draw_help` stamps, so a
  press and the painter cannot disagree; the title then reads `1-10 of 14` and
  the action row announces the keys. Nothing is out of reach at the 48x12
  minimum.
- **A held `ESC` has its own deadline.** `KeyParser` holds a lone trailing
  `ESC` for `ESC_TIMEOUT` (50 ms) so a split `ESC[A` still reassembles, and only
  `flush_expired` resolves it. The loop therefore asks
  `KeyParser::esc_deadline` how long it may sleep and caps the wait with it
  (`draw::next_wait`, the same minimum the toast deadline uses), instead of
  leaving `Esc` to the 1 s resize cap. Leaving typing mode or dismissing an
  overlay lands in ~50 ms, not a second.
- **No forks in the loop.** Window size comes from `TIOCGWINSZ` on the tty fd
  and the loop parks in `poll(2)` (`Terminal::wait_readable`) rather than
  polling with `stty`. `stty` is still used to save/restore termios (`-g`,
  `raw -echo`), exactly twice per session.
- **Refresh is off the critical path.** The registry scan plus tmux sweep
  (`list_snapshot` → `refresh_statuses` → panes/status channels) runs on one
  helper thread fed by a channel; the loop drains results when they arrive and
  keeps drawing the list it already has until then, so a slow tmux server never
  blocks a keystroke. The loop also hands the outgoing worker list back through
  a bounded recycle channel, and the next pass moves every record whose file is
  unchanged (stat-keyed: mtime nanos plus length) into the new list instead of
  re-reading and re-parsing it. A steady-state refresh over 1000 idle records
  parses zero files; only touched or unknown files cost a parse. The helper is
  supervised: a pass in flight past 10 s is declared wedged, logged, and
  relaunched at once, and a dead helper is respawned at most once every 5 s
  (logged once per incident), so a stuck scan degrades to a stale list rather
  than a frozen dashboard. The price is
  retained memory: the stat memo keys on directory plus file name and costs 96
  bytes per record (192 kB at 2000 workers), and two record lists are resident
  between refreshes. Both are kept small on purpose — a `Worker` is 336 bytes
  of struct with its text fields boxed, and the memo is a key-sorted `Vec`
  rather than a `HashMap`.
- **Low-cardinality record text is shared.** `harness`, `status`, `socket`
  and `model` are `Arc<str>` interned through `registry::intern`, so
  2000 records that all say `running` hold one allocation between them rather
  than 2000 (0.32 MB at 1000 workers, 0.64 MB at 2000). The cache is keyed by
  the distinct values only, so it stays a handful of short strings however many
  records are parsed.
- **The log overlay is one read, then memory.** `L` calls `log::candidate` and
  `log::read_tail(path, LOG_LINES)` once, sanitizes each line through
  `sanitize_terminal_text`, and stores the result in `App.log`; `draw_log` and
  the scroll keys only window that `Vec`. Nothing stats or tails
  `mx.log` per frame, and closing the overlay clears the text so
  a later open re-reads it. Like `?`, the overlay is a `Screen` variant, so
  `screen_id` changes on open and close and the loop does a full repaint
  instead of diffing against the dashboard underneath.
- **Tree order is linear.** `tree_rows` indexes parents in a `HashMap` once per
  frame instead of re-scanning the worker list per node.
- **The allocator is told to behave.** Starting the helper thread would give
  glibc a second malloc arena whose only tenant is the refresh thread's parse
  scratch, so the dashboard calls `util::limit_malloc_arenas` (one arena)
  before that thread exists and `util::release_free_memory` (`malloc_trim`)
  after a refresh result is applied. Without them the resident set tracks the
  largest registry ever parsed: with 1000 workers it sat 1.7 MB above the
  single-threaded figure, and it now sits 2 MB below it.

Numbers worth keeping: with 60 workers the dashboard makes under two tmux calls
per second (one `list-panes`, one `window_activity`) and has no quadratic term in
the worker count; `compose` stays flat (~3-4 ms) from 8 to 1000 workers.
Measured resident set and CPU over a 20 s run, debug build, 150x40 pty, fake
tmux on `PATH`, same project for both binaries, median of three runs. `main`
is the dashboard before record recycling; `this tree` adds record recycling,
the slimmer memo and records, the browse filter,
the unread badge and the log overlay:

| workers | main RSS / CPU | this tree RSS / CPU |
|---:|---:|---:|
| 60 | 4352 kB / 2.0% | 4400 kB / 2.2% |
| 1000 | 6500 kB / 6.3% | 6256 kB / 7.1% |
| 2000 | 8728 kB / 14.8% | 8184 kB / 14.2% |

Peak resident set on the same runs: 4352 / 7080 / 10488 kB for main against
4400 / 6620 / 8764 kB for this tree. CPU percentages swing by several points
run to run on a debug build; the RSS column does not.

Memory is lower at every size above the smallest, because the memo and the
boxing removed more than recycling added: 244 kB at 1000 workers and 544 kB at
2000, with the peak 460 kB and 1.7 MB lower. At 60 workers both figures sit
within noise of main. CPU lands within a point either way: the recycled list
skips the parse, but the parse of an idle registry is not what a fake-tmux tick
spends its time on.

The unread counter is the one part of the refresh that does grow with the
registry for reasons other than parsing: measured in the test binary at 2000
idle workers, `Counter::scan` takes 13.1 ms a pass (4000 `stat` calls, nothing
opened or read, of which the syscalls are ~10 ms and the rest is building two
paths per worker and looking each name up) and `absorb_feed` takes 2.8 ms on
the UI thread. Both keep their memo in place instead of rebuilding it: the
first version of the counter built a fresh 2000-entry map and cloned 2000 names
every pass, which measured 15.6 ms. On a 2 s cadence the counter is ~0.7% of
one core, which is most of the CPU difference between the two trees at 2000
workers — the rest of the refresh path gives that back, and the 544 kB RSS win
survives it.

With every tmux call delayed 200 ms, a keystroke still repaints within ~700 ms;
the previous dashboard produced no frame at all within 6 s.

## Invariants

- **Zero third-party dependencies.** `Cargo.toml` lists none. Do not add one for
  a helper that belongs in `util.rs`.
- **The feedback box is the one human channel.** `mx feedback report` is the
  only way a worker reaches the owner without passing through its parent, so no
  verb gates it. Its file is machine-wide (`XDG_DATA_HOME`, else
  `~/.local/share`, overridable by `MX_FEEDBACK_FILE`), never inside a
  project; reading it back is refused to a worker (CLI identity, not policy).
- **Static help is the interface.** A missing flag is answered by `src/vocabulary/help.rs`
  help text, not by guessing from the parser. Update both together: the flags a
  row accepts live in `cli::surface`, and `every_parsed_flag_is_on_its_page`
  fails the build when a page stops naming one of them.
- **Status transitions live only in `src/worker/`.** Persisted statuses:
  `pending`, `running`, `waiting`, `done`, `error`, `paused`, `denied`,
  `killed`; `exited` is synthesized by refresh when the session is gone or
  every pane is dead, and is never persisted. Writes are judged by the frozen
  SPEC-01 matrix (`registry::can_transition`): a status write may set only
  `running`, `waiting`, `done`, `error`, `paused`, and may change the status
  only from a live (`running`/`waiting`) worker — an identity write to a
  settable target is a no-op; `pending` leaves only by approve/deny/sweep,
  and `denied`/`killed` are absorbing for status writes.
- **Every tmux call goes through `src/tmux/`**, and targets use exact matching
  (`=name`, `=name:`). `has_session` is true for a dead pane; `session_live`
  means a live harness.
- **`tests/` is the contract** for argv, env vars, launch flags and JSON.
  Change the test with the behavior in the same commit.
- **Sanitize before display.** Text from a worker record or config passes through
  `util::sanitize_terminal_text` / `display_safe`.
- **Placeholders are single-pass**: `{name} {task} {dir} {root} {session}
  {orchestrator} {parent} {brief} {home}
  {uid} {runtime} {objective} {objective_text}`, plus `{model}` which is
  expanded only inside
  `model_args` and stays literal everywhere else. Values are never rescanned, so
  a task or objective document mentioning `{dir}` stays literal. At load,
  `normalize` rejects identifiers outside this allowlist in harness templates
  (`command`, `args`, `prompt`, `brief_args`, `resume_args`, `model_args`) with
  the harness and field named, instead of leaving a typo such as `{hom}` to
  fail late at spawn; non-identifier brace text (`{{task}}`, JSON) is literal
  and allowed. An empty `session_prefix` is likewise a load error, not a
  silent reset to `mx-`.
- **A built-in harness is one file** (`src/harness/builtins/<name>.rs`) holding
  a `Builtin`: its `HarnessSpec` (launch command line) and its `HarnessDriver`
  (`spawn_plan`, `install`, `task_delivery`, login check). Lifecycle code asks the driver instead of comparing
  names; a configured name resolves through `from_name`, and matching happens at
  a word boundary so a custom harness named `company` never inherits OMP
  behaviour. Identity is the `&'static Builtin` itself — there is no enum to keep
  in sync, so adding/removing a harness is one file plus one `BUILTINS` line.
  The argv order is fixed: harness command, its `args`, the `model_args` (only
  when `--model` is given), the driver's spawn-plan args (`--profile` and
  `--add-dir` for Codex, `--session-dir` for OMP and Unharnessed, the
  conversation id for Claude Code and OpenCode), the `brief_args`, then the
  prompt — or, on a resume, `resume_args` in the prompt's place (a harness
  without them resumes through its driver's `saved_conversation`).
  `kill --forget` removes the conversation directory a driver reports through
  `session_state_dir`, so it is not a per-harness special case.
- **No machine-specific absolute paths in tracked files.** Use `MX_BIN`,
  `<lab-dir>`, or a sentinel such as `__MX_BIN__`.
- **OMP has no argv brief channel**; `brief_args` stays `[]` (the legacy vector
  is cleared at load). Its `--append-system-prompt` would replace
  `.omp/APPEND_SYSTEM.md`, and mx installs no extension, so the capability text
  reaches an OMP worker through the `<!-- mx:begin -->` block `mx install omp`
  writes into `AGENTS.md`. `MX_BRIEF` is exported for a harness-side reader a
  user may add; nothing in mx reads it.

## State, config, identity

- Worker records live in the project state directory (the global store):
  `workers/<slug>-<16hex-fnv1a>.json`, one
  JSON object each, written atomically under an flock on
  `workers.lock`. The filename is derived but not authoritative:
  listing also matches by content.
- Worker records are local runtime state, not source. `.gitignore` ignores the
  whole `/.mx/` tree, and the state store lives under `~/.mx/projects/`,
  so worker state never appears in `git status`. `mx init` creates the optional
  project config there. mx sets `~/.mx` to mode 0700.
- Each project state directory has a `project-root` file with the path of its
  project. It is how `mx --root DIR` still finds the workers of a folder that was
  deleted, and how `mx doctor` reports them.
- `mx worker list --json` and the dashboard read one record shape through
  `registry::write`. Change them together.
- Config layering is per key: compiled defaults < global
  `$XDG_CONFIG_HOME/mx/config.toml` < project file. There is one state
  location: the global per-project store
  (`~/.mx/projects/<key>/`, or `$MX_STATE_HOME/projects/<key>/`), and the
  project config is its `config.toml`. Nothing in `<root>/.mx` is written or
  read; `mx doctor` reports a `config.toml` left there. `mx config`, `mx doctor`, `mx init` and every error message print
  the path in effect via `project_config_path`. `args = []` in a project
  file overrides non-empty built-in args. The dashboard orchestrator lookup
  keeps the last valid config (with a warning) when a reload fails, instead
  of silently falling back to defaults.
- Root resolution: `--root` > `MX_PROJECT` > walk up to the nearest
  `.mx/config.toml`, `.git` or `.mx`. The marker identifies the root only.
- Socket resolution: `--socket` > `general.socket` > `MX_TMUX_SOCKET` >
  `mx-<dir>-<hash8>`. `MX_TMUX_SOCKET` counts only for the project `MX_PROJECT`
  names (or when that is unset): a worker that runs `mx --root /other` must not
  start workers of another project on its own server. By default, one tmux server
  per project root.
- Session names: `session_prefix` plus the first 36 slug characters, with a
  `-<4 hex>` suffix when the slug was truncated or slugify fell back to `worker`
  (a name that cannot be represented in ASCII; literally naming a worker
  `worker` is not degenerate and gets no suffix).
- Workers receive `MX_AGENT`, `MX_WORKER`, `MX_AGENT_SESSION`, `MX_ORCHESTRATOR`,
  `MX_PROJECT`, `MX_PARENT`, `MX_DEPTH`, `MX_BRIEF`, `MX_BIN`,
  `MX_TMUX_SOCKET`. The environment is a hint, never an authority: the CLI
  identifies the caller by its tmux pane first, and only a process with no
  controlling tty falls back to `MX_AGENT`/`MX_WORKER`, and then only when a
  record backs the claim.
- `mx --version` reports `MX_VERSION`, composed by `build.rs`
  from the Cargo version plus the git commit count and short hash, with
  `.dirty` on an unclean tree. A worktree build therefore identifies its branch
  commit, which is how you tell it apart from the installed binary.

## Sessions and isolation

Each worker is a detached tmux session named `<session_prefix><slug>`, started in
the chosen directory with the MX_* environment above. `MX_PARENT` records the mx
agent that created it and draws the dashboard tree. The tmux server runs the
command with `/bin/sh -c`, so the harness gets a real terminal and the PATH that
server was started with. `remain-on-exit` keeps the final output visible;
`mx worker restart` replaces the session and resumes the conversation when the
harness can (`worker/conversation.rs`; the table is in `docs/agent-tools.md`).

Workers live in the tmux server, not in the `mx` process:

| Event | Session | Record on disk |
|---|---|---|
| quit `mx` | keeps running | yes |
| close the terminal | keeps running | yes |
| reboot | gone | yes |

`mx restore` recreates workers whose session vanished, parents first; only
`running`/`waiting`/`exited` records may be auto-respawned (SPEC-01's Restore
column) — `pending` waits for approve/deny/sweep and terminals stay skipped —
and it leaves live sessions alone.
`general.restore_on_start` runs it with the dashboard. Every lifecycle verb
resolves the tmux socket recorded on the worker (`socket` empty means the
pre-migration shared server), so older sessions stay killable and restartable
after the move to per-project servers.

A worker that cannot write its own record reports through a status channel,
which the host merges into the record (`src/registry/status.rs`). Control of a
worker is CLI-only: `mx worker spawn`, `mx worker list`, `mx worker wait`, `mx worker
inbox`, `mx worker messages`, `mx worker submit-result`. Each verb has one
spelling: `mx send` and `mx message` are gone, and `mx list --name NAME` is the
one-record read.

## Testing

`forge test --fast` is the gate (~45s, parallel across all binaries; `cargo test`
is the serial fallback). It needs `python3` and `sh` on PATH, but no tmux and no
real harness.

- Unit tests live beside the code (`#[cfg(test)]` in the module).
- `tests/` (one crate per file, shared `tests/common/mod.rs`) prepends a fake
  `tmux` script to PATH and asserts on the argv it logged. That log is the
  contract for spawn/restart/kill/send, installs and JSON output. The fake's state is per tmux socket, not one shared file:
  each `-L` socket gets its own session state file (seeded from the fixture on
  first sight, with the legacy default-server file kept for socket-less
  calls), `sockets`/`timeline.log` record which server each invocation
  addressed, and per-verb failure knobs (`MX_FAKE_<VERB>_FAIL`,
  `MX_FAKE_<VERB>_EXIT`, pane/tty/activity knobs) drive the error paths a
  single happy-path script could not reach.
- Dashboard tests include a terminal-injection test and a paint-diff test; keep
  both green when touching `src/tui/`, `src/term/` or
  `util::sanitize_terminal_text`. `paint` must emit nothing for an unchanged
  frame, and no composed row may ever contain a raw escape sequence from a
  worker record.

Run a focused test first, then the full suite:

```sh
forge test --fast --test lifecycle <filter>
forge test --fast
```

## Reading strategy

For a typical task, read `AGENTS.md`, then this page's task router, then the
named module around the relevant function:

```sh
rg -n "fn spawn|struct SpawnRequest|const WORKER_SPAWN_HELP" src/
```

Read `target/`, `.git/`, home-directory harness configs and sibling checkouts
only when the task is explicitly about them; they are not part of the source
map. Do not open a 2000-line file whole to find one function.

## Documentation map

- `docs/dev-workflow.md` - worktree loop, local binary, no global install,
  exploration budget, cleanup.
- `docs/agent-tools.md` - every CLI verb a worker and its children have, the
  identity env, the caller resolution, parentage and reporting. The control
  surface is the CLI alone; there is no server and no tool policy.
- `docs/sharp-edges.md` - verified gotchas: CLI parsing, tmux matching, slugs,
  placeholders, OMP.
- `docs/architecture.md` - this map.
- `docs/archive/` - old audit reports, kept for the record. They describe an
  earlier tree: do not read them to learn how mx works.
