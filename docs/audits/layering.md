<!-- Audit snapshot, read-only. Sources: target/scratch/arch-audit/layering.md,
     written by a worker launched at commit 74b886c. Line numbers are from that tree
     and may have moved since; the findings, not the numbers, are the record. -->

# Layering audit: `config`, `cli`, `worker`, `registry`, `inbox`, `commands`

Review only. No source was edited. `target/` is gitignored, so this note is scratch.

**All line references are against the current working tree, not `HEAD`.** The
tree is dirty (`git status`: 18 modified files, including `src/cli/surface.rs`,
`src/config/instructions.rs`, `src/commands/doctor.rs`, `src/help.rs` — four of
the files cited below). Those edits predate this audit.

Scope: the six named modules. `docs/architecture.md` was read first; its module
map and its "one 17-module SCC" section are accurate. Where this note disagrees
with it, it is about *magnitude*, not direction (see §7).

---

## 1. Method

Production edges were extracted by matching `crate::<module>` in `src/**/*.rs`,
excluding:

- `src/main.rs` and `src/robustness.rs`,
- inline `#[cfg(test)] mod … { … }` blocks (brace-matched, strings skipped),
- whole-file test modules: `tests.rs`, `*_tests.rs`, `test_support.rs`.

The last exclusion matters. `docs/architecture.md` strips inline `#[cfg(test)]`
modules only, so its reference counts include `registry/tests.rs`,
`registry/tests_record.rs`, `registry/tests_snapshot.rs`, `inbox/tests.rs` and
friends. That inflates a test-heavy directory by an order of magnitude (see §7).

Counts below are **production reference sites**, not unique symbols.

---

## 2. Who calls whom (production only)

Per-module fan, all targets:

| Module | lines | `pub(crate)` items | out (sites) | in (sites) |
|---|---:|---:|---:|---:|
| `util` | 2045 | 48 | 0 | 233 |
| `registry` | 5712 | 68 | 25 | **171** |
| `worker` | 6867 | **131** | **216** | 30 |
| `commands` | 4429 | 51 | 93 | **1** |
| `config` | 1914 | 22 | 22 | 46 |
| `inbox` | 3238 | 33 | 13 | 14 |
| `cli` | 2452 | 26 | 8 | **23** |

Two rows carry the whole story:

- `commands` has **one** inbound site (`cli/dispatch.rs:8`). It is already a clean
  top layer.
- `cli` has **23** inbound sites from three modules that are *not* above it:
  `help` (18), `config` (3), `commands` (2) — while it emits only 8 itself.
  `cli` is a top layer by name and a bottom layer by position.

Edges among the six:

| From → To | sites | where |
|---|---:|---|
| `cli` → `commands` | 1 | `cli/dispatch.rs:8` |
| `cli` → `config` | 2 | `cli/dispatch.rs:15`, `cli/socket.rs:4` |
| `commands` → `cli` | 2 | `commands/mod.rs:170`, `commands/doctor.rs:5` |
| `commands` → `config` | 10 | `list.rs:6`, `spawn.rs:6`, `doctor.rs:6`, `models.rs:5`, … |
| `commands` → `inbox` | 2 | `channel.rs:7`, `status.rs:10` |
| `commands` → `registry` | 23 | `logcmd.rs:7`, `list.rs:9`, `list.rs:103`, … |
| `commands` → `worker` | 10 | `list.rs:11`, `channel.rs:12`, `spawn.rs:11`, … |
| `config` → `cli` | 3 | `brief.rs:158`, `instructions.rs:94`, `instructions.rs:99` |
| `config` → `registry` | 1 | `instructions.rs:203` |
| `inbox` → `registry` | 7 | `path.rs:23`, `path.rs:55`, `cursor.rs:14/75/192/219/231/432` |
| `registry` → `inbox` | 1 | `write.rs:71` |
| `registry` → `worker` | 2 | `record.rs:163`, `record_io.rs:405` |
| `worker` → `config` | 17 | `identity.rs:1`, `approve.rs:2`, `team_spawn.rs:2`, … |
| `worker` → `inbox` | 2 | `kill.rs:7`, `kill.rs:233` |
| `worker` → `registry` | 118 | `identity.rs:2`, `identity.rs:226/455/581`, … |

The single direction that is right: `worker → registry` (118 sites, all
downward). Nothing references `crate::main`, and `util` references nothing.

---

## 3. The cycles, and the one edge each turns on

All six are in one SCC. Removing **five specific edges** makes the six acyclic.

**C1. `cli` ⇄ `commands`**
`cli/dispatch.rs:8` imports every `cmd_*`; `commands/doctor.rs:5` imports
`cli::socket_for`, `commands/mod.rs:170` imports `cli::surface::group_spellings`.
Two upward sites, both small helpers that merely live in `cli`:
`socket_for` (33 lines, pure config+args derivation) and the command table.

**C2. `config` ⇄ `cli`** — the interesting one.
`config/brief.rs:158` calls `cli::surface::brief_lines()` to render the *worker
brief*; `config/instructions.rs:94,99` call `cli::surface::verb()` to render the
*AGENTS.md block*. So configuration text generation depends on the CLI subsystem
to know what verbs exist. `cli → config` is ordinary (`dispatch.rs:15` loads the
config).

**C3. `config` → `registry` → `worker` → `config`** — the long cycle.
`config/instructions.rs:203` uses `registry::lock_file` for the AGENTS.md lock,
`registry/record.rs:163` puts a `crate::worker::Health` in the record,
`worker/*` needs `config::Config` everywhere.

**C4. `registry` ⇄ `inbox`**
`registry/write.rs:71` calls `inbox::has_outbox(w)` while serializing a record
(it is a `has_outbox` JSON field). `inbox/*` needs `registry::{Worker, Json,
file_stem, workers_dir}`.

**C5. `registry` ⇄ `worker`** (via C3). The only production dependency is the
field type: `registry/record.rs:163` `pub health: crate::worker::Health` and its
default at `record_io.rs:405`. A persisted data record depends on the lifecycle
module for the type of one of its own fields.

### The three back-edges that matter most, ranked

1. **`commands` → `dashboard` (3 sites, not in the six but the worst kind).**
   `commands/list.rs:7`, `commands/capture.rs:9`, `commands/status.rs:9` import
   `crate::dashboard::refresh_statuses`. That symbol (`dashboard/mod.rs:34`) is a
   **four-line pass-through** to `worker::refresh_statuses`. Three headless CLI
   verbs therefore name the interactive UI module to do work that lives in
   `worker`. This is a UI module sitting underneath the CLI.
2. **`config` → `cli` (3 sites).** Makes the config layer, loaded before
   dispatch and needed by `worker`, depend on the command vocabulary.
3. **`registry` → `worker` / `registry` → `inbox` (2 + 1 sites).** A data module
   reaching up into lifecycle and sideways into the outbox reader, for a field
   type and a boolean.

---

## 4. Which module is doing too much

### `worker` — 6867 lines, 17 files, 131 `pub(crate)` items, 216 outbound sites

The lifecycle verbs (`spawn`, `team_spawn`, `restart`, `kill`, `wait`, `refresh`,
`approve`, `broadcast`) are genuinely one job and should stay. The overreach is
at the edges:

- **`worker/health.rs` owns a record field type.** `Health` is a *presentation*
  derivation (pane liveness → "ok/stalled/error/unknown") yet it is declared in
  the lifecycle module and stored in the persisted `Worker`. `worker → registry`
  is 118 sites; `registry → worker` is 2, and those 2 are this type.
- **`worker/identity.rs` is 941 lines doing four jobs**: name/slug/session-name
  derivation (`session_name`, `session_slug`, `check_name`), `/proc` + tty
  caller resolution (`controlling_tty`, `caller_from_pane_or_tty`), tmux
  orchestrator inference (`orchestrator_session_among`, `orchestrator_from_env_or_tmux`),
  and pure status predicates (`is_terminal_status:64`, `is_finished_status:69`).
  The predicates are stateless string classifiers that both `worker::refresh` and
  the `registry` tests want.
- `worker/broadcast.rs` (519) is messaging targeting, not lifecycle.

### `registry` — 5712 lines, 68 items, 171 inbound sites

It is the record store **plus the crate's standard library**: a JSON codec
(`json.rs`, 301 lines), `flock` handling (`lock.rs`), the state-dir layout
(`workers_dir`, `ROOT_MARKER`), a slug-hash file namer (`file_stem`), tree order
(`tree.rs`), status-channel merge (`status.rs`), and the snapshot stat memo. Every
other module imports `registry::{Json, json_string, file_stem, workers_dir,
lock_file}`. That is why it has 171 inbound sites and why it acquires upward
edges: a module everyone depends on ends up depending on everyone.

`file_stem` (`record_io.rs:14`) is literally `util::truncate_slug` + `util::fnv1a`
+ hex: a stateless helper stranded in a domain module. `Json` is a codec, not a
record concept.

### `config` — 1914 lines, 22 items, 46 inbound sites

Four unrelated jobs in three files: TOML-subset parsing + layering
(`parse.rs`, `mod.rs`), placeholder expansion (`build.rs`), harness argv building
(`build.rs` + `mod.rs:harness`), brief text (`brief.rs`), and **writing a file
into the project** (`instructions.rs`, 261 lines: read-merge-write of
`AGENTS.md`/`CLAUDE.md` under an advisory lock). The last one is an *installer*,
and it is the sole source of all four of `config`'s upward edges (`→cli` ×3,
`→registry` ×1). Remove it and `config` is a pure, leaf-ward module.

### `cli` — 2452 lines, but only ~1062 are parsing

`cli/surface.rs` is 1373 of the 2452 lines: a command table (canonical path,
aliases, flags, free-text arity, usage, page). That is the crate's *vocabulary*,
not CLI parsing. Parsing is `globals.rs` 420 + `dispatch.rs` 337 +
`resolve_root.rs` 272 + `socket.rs` 33. Because the vocabulary lives inside
`cli`, `help`, `config` and `commands` all reach into `cli` (23 sites), and
`cli/surface.rs:83,1074` reaches back into `help` (`expand_harnesses`), which
makes `cli ⇄ help` a cycle at file level too. `surface.rs` has no other
production `crate::` reference besides those two `help` ones.

### `inbox` — 3238 lines, 13 out / 14 in

The healthiest of the six: one job (at-least-once JSONL reader + persisted
cursor), balanced fan, no back-edges except `→ registry` for the `Worker` type
and `Json`/`file_stem`. `inbox/base64.rs` (72 lines) is the only genuinely
misplaced thing, and it is a util.

### `commands` — 4429 lines, 93 out / 1 in

Already the correct shape: thin per-verb bodies over `worker`/`registry`.
`commands/mod.rs` (547) is mostly shared output helpers
(`write_json_array`, `unknown_option`, `named_in`), not policy. The only defect
is the `dashboard` import in §3.

---

## 5. A clean layering for this crate

Zero dependencies and one binary make this cheap to fix: every proposed level is
a module move plus a `mod`/`pub use` line, with no new crate and no new trait.

```
L0  util            slug, fnv1a, atomic write, shell quote, sanitize, width
                    + file_stem, Json codec, base64, toml_string      (moved in)
L1  state           project_state_dir / workers_dir / legacy_agents_dir,
                    workers.lock, lock_file, ROOT_MARKER
                    (util/paths.rs + registry/lock.rs + lock.rs, one owner of layout)
L2  vocabulary      the command table (cli/surface.rs) + help pages (help.rs)
    harness         Builtin specs + drivers, install *targets* only    (inverted)
    config          parse + layering + defaults + expand
                    (minus instructions.rs, minus the verb/brief rendering)
    inbox           outbox reader + cursor   (outbox_path/has_outbox → state)
    registry        record + store + snapshot + tree + status channel
                    (owns its own `Health`; no inbox, no worker)
L3  worker          lifecycle policy; identity split into naming | caller | orchestrator
    messages, feed, feedback, objective, lock, log, tmux, term
L4  dashboard       the interactive loop
L5  commands        has_outbox edit; no dashboard import
    cli             dispatch + globals + resolve_root only
L6  main            -> cli
```

Result: a strict DAG. The six focus modules order as
`config, registry, inbox < worker < commands < cli < main`.

### The five moves, each with the edges it deletes

**M1. `commands` → `worker::refresh_statuses` instead of `dashboard`.** Three
import lines. Kills `commands → dashboard`. Highest value per line in the whole
audit.

The `dashboard/mod.rs:34` wrapper itself must stay (the dashboard's own
`actions.rs:969`, `refresh.rs:347` and `mod.rs:276` call it), but it stops being
part of any public path from the CLI: it becomes an internal alias, which is
what it always was.

**M2. `Health` moves out of `worker`.** Declare it beside `Worker` in
`registry/record.rs` (or `registry/record/health.rs`), re-export from `worker` so
the 12 call sites (`tui/paint/rows.rs:215`, `worker/refresh.rs`, …) keep
compiling. Kills `registry → worker`, the last upward edge of the data layer.

**M3. `cli/surface.rs` + `help.rs` become `vocabulary` (L2).** They already form
a 3195-line pair that references only each other, `util` and
`harness::builtin_names`. Kills `help → cli` (18), `config → cli` (3, via
`shell.rs` `brief_lines`/`verb`), `commands → cli` (2), and the file-level
`cli ⇄ help` cycle. This is the move that turns `cli` into a genuine top layer.
After it, `cli/socket.rs::socket_for` should move to `config` (it is derived from
`Config` + argv) so `commands/doctor.rs:5` stops naming `cli`.

**M4. `config/instructions.rs` becomes an installer above `harness`.** Two
options, both small:
- `Builtin::install` stops calling `config::instructions::install_result`
  (`claude.rs:42` and 7 siblings) and instead declares data:
  `fn install_targets(&self) -> &'static [InstallTarget]` (file name + extra
  lines). One writer above `harness` does the read-merge-write.
- `config/toml_string` (`codex.rs:13`) moves to `util`.

Kills `harness → config` (9) and, together with M3, `config → cli` and
`config → registry`. Breaks `config ⇄ harness`, which is currently the tightest
cycle in the crate (5 down, 9 up).

**M5. `inbox::outbox_path` / `inbox::has_outbox` move to `state`.** They are
path derivation plus one `stat` (`inbox/path.rs:29,68`), with no cursor state.
Kills `registry → inbox` (`write.rs:71`). Alternative if a move feels wrong for
domain reasons: `registry::write::to_json` takes the `has_outbox` flag from its
caller, which is `worker`/`commands` — both already above `registry`.

### Two smaller, optional cleanups

- **Split `worker/identity.rs`.** `is_terminal_status` / `is_finished_status`
  (`identity.rs:64,69`) belong next to `RECORD_STATUSES` in `registry/record.rs`
  — they classify a record, they do not authorize a write, so the deliberate
  separation from `can_transition` survives the move. `session_name` /
  `session_slug` / `check_name` are pure naming and could sit with `state`.
- **`registry::file_stem` / `Json` / `json_string` → `util`** (M3 and M5 do not
  depend on this). It removes the "everything imports the record store" pressure
  that produced `registry`'s 171 inbound sites, and it is the reason `inbox` looks
  entangled when it is not.

### Ordering, if this is ever done

M1 (minutes, zero risk) → M2 (one type, mechanical) → M5 (two functions) →
M4 (eight builtin signatures) → M3 (largest, no logic change, touches `help`
tests). M1–M2 alone break the two most surprising back-edges and need no test
updates beyond imports; M3 is the only one that touches the pinned help/flag
tests (`every_parsed_flag_is_on_its_page`).

---

## 6. What is already right — do not churn

- `commands` has one inbound site and 93 outbound. It is a top layer; keep the
  `cmd_*` bodies there.
- `worker → registry` is 118 sites, all downward, and that is the correct
  direction for lifecycle-over-data. Do not "fix" it.
- `util` is a true leaf (0 outbound, 233 inbound) with `Json`, `file_stem` and
  `base64` still outside it — the crate's standard library is one module of
  misplaced helpers short, not one module of bad design.
- `tmux` is the only module that talks to tmux (14 sites from `worker`, 4 from
  `commands`, 1 from `cli`), and `main.rs` is 97 lines that reference only `cli`.
- `inbox`'s fan (13 out / 14 in) is the shape every module here should have.

## 7. Correction for `docs/architecture.md`

The "Dependency graph: one 17-module SCC" section is directionally right — the
SCC is real and the listed edges exist. Two numbers are wrong because of method:

- `registry -> inbox` is 1 production site, as listed; `inbox -> worker` is
  **test-only** (`inbox/tests.rs:10` imports `crate::worker::Health`), so it is
  not a production edge.
- `registry -> worker` is listed as an edge with no count; it is **2 production
  sites**, both the `Health` field. The doc's method ("remove every inline
  `#[cfg(test)] mod`") does not exclude whole-file test modules
  (`tests.rs`, `*_tests.rs`, `test_support.rs`), so any count derived from it
  overstates test-heavy directories. With those excluded, the 17-module SCC
  survives unchanged (C1–C5 above are all production edges), but the numbers
  that make `registry` and `inbox` look entangled are mostly tests.

Worth adding to that section, if the doc is touched: the three ranked back-edges
from §3, since they are the ones a reader can act on.

## 8. What I checked and did not

Checked: `docs/architecture.md` in full; production references for all 23 modules
by the method in §1; every site cited above was read in place
(`registry/record.rs:155-170`, `registry/write.rs:60-80`, `config/brief.rs:150-165`,
`config/instructions.rs:40-100,195-260`, `cli/surface.rs:80-90`,
`cli/dispatch.rs:1-25`, `commands/mod.rs:1-40`, `dashboard/mod.rs:25-45`,
`worker/health.rs:40-70`, `worker/identity.rs:1-80`, `harness/builtins/claude.rs:40-46`).

Not checked: no build or test was run (review only, no edits). Line counts are
`wc -l` including inline tests. The proposed moves were not prototyped, so the
"no test updates beyond imports" claim for M1/M2 is reasoned from the call sites,
not verified by compiling. `tui ⇄ dashboard` and `term ⇄ tui` were noticed
outside the six and not audited.
