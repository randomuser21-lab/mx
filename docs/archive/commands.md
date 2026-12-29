<!-- Audit snapshot, read-only. Sources: target/scratch/arch-audit/commands.md,
     written by a worker launched at commit 74b886c. Line numbers are from that tree
     and may have moved since; the findings, not the numbers, are the record. -->

# Architecture audit — the command layer and the TUI

Scope: `src/commands/`, `src/cli/{dispatch,surface,globals,resolve_root,socket}.rs`,
`src/help.rs`, `src/tui/` (incl. `paint/`, `tests/`), `src/dashboard/`.
Review only, no edits. Every claim is backed by the file:line cited, and line
counts are `wc -l` / brace-matched function spans, not impressions.

Sizes, corrected against the brief (which said "13 files, ~4k"):

| Area | Files | Lines |
|---|---:|---:|
| `src/commands/` | 15 | 4518 |
| `src/cli/` | 7 | 2452 |
| `src/cli/surface.rs` (a table, not code) | 1 | 1373 |
| `src/help.rs` (static pages) | 1 | 2047 |
| `src/tui/` production (`mod,keys,filter,tree,log,state,paint/*`) | 12 | 3316 |
| `src/tui/tests/` | 7 | 1977 |
| `src/dashboard/` | 4 | 3191 |
| **slice, production only** | | **≈15.5k** |

Headline: this layer is in far better shape than its size suggests — one error
convention, one argument cursor, one verb table, a genuinely I/O-free TUI. The
real problems are not chaos, they are (a) three parallel declarations of the
command surface that only tests keep aligned, (b) a *second* command layer in
`dashboard/actions.rs` that has already drifted semantically from `commands/`,
and (c) four functions that are long because they are four functions.

---

## 1. God functions

Measured by brace-matched span (`fn` line to its closing brace).

| Function | File:line | Lines | Verdict |
|---|---|---:|---|
| `handle_action` | `dashboard/actions.rs:674` | 287 | **genuinely tangled** — 6 near-copies of one job |
| `cmd_objective` | `commands/objective.rs:13` | 242 | **4 sub-parsers in one fn** |
| `cmd_channel` | `commands/channel.rs:140` | 200 | borderline: one body, 2 channels × 2 modes |
| `cmd_feedback` | `commands/feedback.rs:17` | 188 | **4 sub-parsers in one fn** |
| `cmd_spawn_team` | `commands/spawn.rs:287` | 186 | long, linear, tolerable |
| `cmd_submit_result` | `commands/status.rs:276` | 186 | long, linear, deeply justified comments |
| `cmd_spawn` | `commands/spawn.rs:13` | 175 | long, linear, tolerable |
| `cmd_prune` | `commands/lifecycle.rs:326` | 137 | long, linear |
| `cmd_children` | `commands/list.rs:132` | 136 | long: parse + scope gate + render |
| `cmd_lock_acquire` | `commands/lock.rs:38` | 128 | long, linear |
| `dispatch_after_config` | `cli/dispatch.rs:214` | 124 | **table-style, fine** |
| `cmd_wait` | `commands/lifecycle.rs:97` | 97 | long because of a hand-rolled parser |
| `cmd_status` | `commands/status.rs:90` | 96 | fine: one ambiguity, documented |
| `apply_lifecycle` | `dashboard/actions.rs:521` | 111 | 6 flat arms, fine |
| `spawn_helper` | `dashboard/refresh.rs:289` | 98 | fine: a thread body with one job |

`#![expect(clippy::too_many_lines)]` is declared crate-wide in `src/main.rs:18`
with the reason "dispatch tables, parser loops and the refresh pass are
intentionally long, table-style functions". That reason is honest for
`dispatch_after_config`, `dispatch_before_config` (`cli/dispatch.rs:111`) and
`apply_lifecycle`; it does not cover `cmd_objective`, `cmd_feedback` and
`handle_action`, which are long because several functions were folded into one.

**`handle_action` (287 lines) is the one that should be split**, because six of
its arms are the *same* 25-line shape repeated (`dashboard/actions.rs`):

```rust
let job_root = root.to_path_buf();            // 748, 800, 826, 851, 876, 932
let job_cfg  = app.cfg.clone();
jobs.enqueue_lifecycle(app, &format!("…"), move || {
    match worker::<op>(&job_root, &job_cfg, …) { Ok(..) => …, Err(e) => { log::error(..); Err(e) } }
    let list = match registry::list(&job_root) { … };   // verbatim 3×, and again in refreshed_list()
    LifecycleOutcome::<Variant> { … }
});
```

`refreshed_list()` (`actions.rs:966`) already exists for exactly that list
block, and `Kill`/`Delete` use it while `Spawn`/`Restart`/`Status` inline a copy
three times. Halving this function is mechanical: one
`enqueue_worker_job(app, label, op)` — `op` being a small enum or a
`fn(&Path, &Config, &Tmux) -> Result<…, String>` — collapses 6 arms to ~6 lines
each and makes the next lifecycle verb a table row rather than a seventh copy.
The dashboard has no `approve`, `deny`, `prune`, `spawn-team`, `wait`, `send` or
`broadcast`, so there is room for six more.

`cmd_objective` and `cmd_feedback` should each become a 20-line group dispatcher
plus one function per subcommand (`objective list` is 80 lines of the 242 on its
own, `objective.rs:21-101`). Both are already written as if split; the match
arms simply never moved out. Risk: near zero — both are pure parse+print, and
`tests/objective.rs` / `tests/feedback.rs` pin the bytes.

`cmd_channel` is the case *against* splitting for length's own sake: inbox and
messages share a body through the `Channel` enum (`channel.rs:110-137`), and the
`--all`/single-worker duplication inside it (the same JSON object is written
twice, `channel.rs:249` and `channel.rs:305`) is 40 lines of a legitimately shared
protocol. Leave it; if anything, split the two JSON printers into one.

---

## 2. Argument parsing: four styles, one of them the house style

`ArgCursor` (`commands/mod.rs:95-170`) was introduced as CLI-01a/b/c and is
adopted in **10 of 15** command modules: `spawn, list, channel, status, capture,
lock, objective, feedback, logcmd`. That is the good news: the hard-won payload
rules (`--task --help` stays payload, no `=` splitting, `rest()` is unscanned)
live in exactly one place and are tested (`commands/mod.rs:440-535`).

The four surviving styles:

1. **`ArgCursor` loop** — 20 `while let Some(arg) = cursor.next()` loops.
2. **Index loop** — `cmd_wait` (`lifecycle.rs:97`), `cmd_restart`
   (`lifecycle.rs:196`), `cmd_prune` (`lifecycle.rs:326`), `cmd_models`
   (`models.rs:10`). Each re-implements `flag_value` by hand
   (`args.get(i + 1).ok_or("--timeout needs seconds")`, `lifecycle.rs:273`),
   and `cmd_models` is a full hand parser for one flag and one positional.
3. **Whole-tail scan** — `cmd_kill` (`lifecycle.rs:241`): `args.iter().find(…)`
   for unknown options, then `args.iter().any(|a| a == "--forget")` twice, then
   a filtered positional iterator. It works, and the option-vs-worker-name
   subtlety is documented, but it is the only command whose parse is spread over
   three passes of `args`.
4. **`args.first()` shortcut** — `cmd_open` (`lifecycle.rs:40`), `cmd_send`
   (`lifecycle.rs:50`), `cmd_back` (`lifecycle.rs:66`). Fine: these take no
   options. But `send`/`open` therefore cannot ever grow one without moving to
   `ArgCursor`, and `cmd_open` rejects `args.len() > 1` with a message that
   `mx back` phrases differently (`lifecycle.rs:109`) for the same mistake.

Consequences worth fixing (all small):

- **`--flag=value` is split ad hoc.** `ArgCursor` deliberately does not split it
  (`mod.rs:90`), so `submit-result` grows four bespoke
  `other.starts_with("--files=")` / `--artifact=` / `--ok=` arms
  (`status.rs:298-330`), `lock`'s parser does not, and `--json=true` is nobody's
  feature. One `split_eq()` on the cursor plus deleting those arms is ~30 lines
  net and removes the only place where two flags of one command disagree about
  how to carry a value (`--artifact` vs `--files`, called out in `status.rs:311`).
- **Usage text is a fourth copy.** There are **42** hand-written
  `"usage: mx …"` strings inside `commands/` (e.g. `status.rs:24,26`,
  `channel.rs:157`, `lock.rs:97`). The same synopsis exists in
  `cli/surface.rs` (`usage:` per verb, 1373 lines of table) and on the static
  page in `help.rs`. A refusal can therefore quote a synopsis that no page and
  no table carries — nothing tests that the three agree (`help.rs:1992`
  `every_parsed_flag_is_on_its_page` checks page ⊇ surface; never parser ⟷
  surface).
- **Strictness policy is per-command, not stated once.** `cmd_deny` accepts a
  second positional as the reason (`spawn.rs:250-265`); `cmd_kill` refuses a
  second positional (`lifecycle.rs:349`); `cmd_send` joins the rest as text;
  `mx doctor extra` is refused via the shared `reject_extra_args`
  (`cli/dispatch.rs:26`). Each choice is documented in its own comment, which is
  the tell that the policy lives nowhere.

`cli/surface.rs` is the *one* place that knows every verb, alias and flag — and
the parsers do not consult it. Its `flags` field is read only by (a) `--help`
position scanning (`surface.rs:1137`), (b) the post-command `--root`/`--socket`
strip (`surface.rs:1002` `value_flags_for_tail`), (c) the one-way help test. So
`surface` is a *declaration*, not a parser generator; a flag added to a command
and forgotten in the table silently breaks global-option stripping for that
flag. The `cli-parsing.rs` suite covers exactly the three cases that were found
the hard way (`tests/cli-parsing.rs:12,93,135`).

---

## 3. Output formatting: six hand-rolled JSON emitters, one decent table

Escaping is centralised (`registry::json_string`, `registry::json_string_into`),
but *object shaping* is not. Distinct JSON builders in the slice:

| Where | Shape |
|---|---|
| `registry::to_json_line` (`registry/write.rs:117`) | worker records |
| `inbox::Outcome::lines_json` (`inbox/line.rs:112`) | channel lines |
| `feedback::Entry::to_json_line` (`feedback/mod.rs:112`) | feedback rows |
| `TeamReport::to_json` (`worker/team.rs:62`) | spawn-team report |
| `commands/mod.rs:47` `write_json_array` | array framing (good, shared) |
| 22 `write!`/`println!` sites in 7 command files | ad-hoc `{"name":…,"cursor":…}` |

`capture.rs:91`, `channel.rs:249` and `channel.rs:305`, `lock.rs:121` and
`lock.rs:129`, `objective.rs:53`, `logcmd.rs:104` each format a JSON object by
hand with `{}`-templating and manual comma/brace bookkeeping. `channel.rs:224`
opens `"{\"workers\":{"` and closes with `writeln!(out, "}}}}")` — correct, but
the kind of code where a new key breaks a `$?`-parsing harness silently. The
`--json` contract is pinned by tests, so the fix must be a helper that produces
the *same bytes*, not a new serializer: one `JsonObj` writer with
`field(name) = json_string(v)` / `raw(name, nested)` would absorb ~120 lines and
remove the brace-counting.

Human output has the opposite problem, mildly: `print_worker_table`
(`list.rs:103`) is correctly shared by `list` and `children` (its doc comment at
`list.rs:95-102` records why), while the "spawn/approve" identity line
(`"session  name  harness"`, `spawn.rs:179` and `spawn.rs:228`) is duplicated
once. Trivial.

One inconsistency worth naming because agents parse it: **`--json` freshness
follows the flag, not the command.** `capture --json` and `status` refresh the
record first (gated on `json`, `capture.rs:63`), `list --json` refreshes,
`children --json` refreshes; but a bare `capture NAME` deliberately does not.
That rule is right (a read-only capture must not drain maildrops) and is
documented — but it is expressed as four separate `if json { refresh }` blocks
rather than one helper, so a fifth `--json` verb is likely to get it wrong.

---

## 4. Error handling: **one** convention, with four documented exits

This is the healthiest axis in the slice. Every command handler returns
`Result<i32, String>`:

- 30 `cmd_*` entry points: **29** return `Result<i32, String>`; the one
  exception is `cmd_config -> i32` (`install.rs:174`, wrapped at
  `dispatch.rs:161`), beside the plain `print_config_header -> ()`.
- `main` (`src/main.rs:72-80`) is the single sink: `Err` → `mx: <text>` on
  stderr, `log::error("cli", …)`, exit 1. Nothing in `commands/` prints an error
  itself — with one exception, `lock.rs:121`, which writes the token JSON to
  stderr on purpose (documented at `lock.rs:114`).
- Every record-derived string on a human path goes through
  `util::display_safe(_, false/true)` or `sanitize_terminal_text`; I found no
  path in `commands/` that prints a record field raw. That discipline is
  enforced by `tests/sanitize.rs` and the `tui` injection tests.

`Result<i32, String>` carries two things at once (a message and an exit code),
which is why the soft-failure carve-out had to exist. There are exactly four
sites, all deliberate, all documented as CLI-04:

| Site | Condition | Exit |
|---|---|---|
| `channel.rs:470` broadcast | nothing delivered | `Ok(1)` |
| `spawn.rs:471` spawn-team | empty/partial/failed team | `Ok(1)` |
| `lifecycle.rs:255` wait | timeout or disappeared | `Ok(1)` |
| `status.rs:460` submit-result | recorded `--fail`/`--error` | `Ok(1)` |

The inconsistency is not the count, it is that **`doctor` says the same thing
the other way**: problems found → `Err("N problem(s) found")` →
`doctor.rs:170`. So "the command ran and reported a negative outcome" is `Ok(1)`
in four verbs and exit-1-via-`Err` in one. An agent that branches on `$?` cannot
tell the two apart; an agent that branches on stderr sees a `mx:` error line for
doctor only. Pick one (`Ok(1)`, since doctor produced a full report) or state
the rule in the CLI contract; today the rule lives in a 20-line comment block
inside `cmd_wait` (`lifecycle.rs:233-252`), which is the wrong home for a
cross-verb invariant.

Minor: `cmd_restore` prints per-item failures then returns
`Err("{failed} worker(s) could not be restored")` (`lifecycle.rs:15-37`) — a
mixed print-then-error shape no other command uses.

---

## 5. Coupling to registry and worker

**TUI: clean, and it is the part to protect.** `src/tui/` imports only
`crate::config::Config`, `crate::registry::Worker`, `crate::term::Key` (plus
`crate::feed::Feed` as a data type). Zero `std::fs`, zero `std::process`, zero
`tmux` calls — verified by grep. `handle_key` (`tui/keys.rs:44`) returns
`Option<Action>`; all effects are the dashboard's problem. That is a real
architectural win, and the tests (`tui/tests/render.rs`, `layout.rs`) exist
because of it.

**Dashboard: coupled by duplication, not by import.** `dashboard/` calls
`worker::spawn/restart/kill/set_status/restore/tmux_for/acquire_pane_send_lock`
and `registry::list` directly (~two dozen call sites) — legitimate for a
supervisor UI. What is *not* legitimate is that it re-derives command-layer
policy and has already drifted:

1. **`general.default_approve` is silently ignored.** `cmd_spawn` applies
   `pending: approve.unwrap_or(cfg.general.default_approve)` (`spawn.rs:119`);
   the dashboard's `SpawnRequest` hardcodes `pending: false`
   (`dashboard/actions.rs:766`). With `default_approve = true` a worker created
   with `n` in the dashboard launches immediately while `mx worker spawn`
   records it `pending`. The config option's own doc comment
   (`worker/mod.rs:42`) and the help text (`help.rs:524,1016`) describe it as
   project-wide.
2. **Objectives and `--dir` are unreachable from the dashboard** — the
   `NewAgentForm` (`tui/mod.rs:223`) has no field for either, so
   `SpawnRequest.objective` is `String::new()` (`actions.rs:763`).
3. **Parent resolution differs.** CLI resolves the caller pane-first
   (`worker::resolve_caller`) and passes `parent: Some(…)`; the dashboard passes
   `parent: None`, falling back to `infer_parent`'s `MX_AGENT`/`MX_WORKER`
   environment read (`worker/identity.rs:494`). For an orchestrator shell the
   result is the same (root); for a dashboard started from inside a worker it is
   not.
4. **`restore` is implemented twice** — `cmd_restore` (`lifecycle.rs:15`) and
   `bootstrap` (`dashboard/mod.rs:256`) both call `worker::restore` and format
   their own summary.
5. **Attach is implemented twice** — `enter_agent`/`enter_session`
   (`lifecycle.rs:558-580`) and `Action::Open` (`actions.rs:691-745`). The
   dashboard's copy has to know about `terminal.suspend/resume`,
   `flush_pending` and `inside_tmux`; the CLI's cannot. This one is *justified*
   by the tty ownership and documented as such — but it means
   `worker::tmux_for` (the per-project-socket rule) now has two callers that must
   both remember it.

The cheapest real fix is not to make the dashboard call `cmd_spawn` (it would
have to parse argv and print to a stdout it does not have). It is to move the
*policy* — "what SpawnRequest does a new worker get, given a config and a
caller" — into `worker/` as one constructor, e.g.
`SpawnRequest::from_defaults(cfg, caller, form)`, and have both `cmd_spawn` and
`actions.rs` build through it. That kills drift points 1-3 with no UI change.

**Commands → dashboard → worker is a layering inversion worth removing.**
`dashboard/mod.rs:34-41` is a pure pass-through of `worker::refresh_statuses`,
and three command modules import it from the dashboard side:
`list.rs:7`, `status.rs:9`, `capture.rs:9`. So the CLI depends on the dashboard
in order to reach the worker layer. Change those three `use` lines to
`crate::worker::refresh_statuses` and delete the wrapper; it is a 4-line edit
that removes one of the 17-module SCC's avoidable edges. (The wrapper exists
because the dashboard needed the same call — that is an argument for the worker
layer owning it, which it already does.)

---

## 6. What a small refactor buys most

Ranked by (value ÷ risk). All five are contained in the slice and covered by
existing tests.

1. **Route dashboard spawn policy through one constructor** (`worker::SpawnRequest`
   + `commands/spawn.rs:138-170` + `dashboard/actions.rs:740-790`). Removes a
   live config bug (`default_approve`), a silent capability gap (objective), and
   a parent-resolution difference; ~60 lines moved, no behaviour change on the
   CLI path. Existing cover: `tests/lifecycle.rs`, `tests/commfix-a1-spawnwarn.rs`,
   `dashboard/actions.rs:1213` (`spawn_completion_applies_list_selection_and_toast`).
2. **Split `handle_action` into a job table** (`actions.rs:674`). 287 → ~120
   lines plus six 15-line `fn`s; also deletes the three inline copies of the
   `registry::list` block that `refreshed_list` already provides. Makes adding
   `approve`/`deny`/`prune` to the dashboard a data change. Cover: the 9 tests in
   `actions.rs:986-1350`.
3. **Split `cmd_objective` and `cmd_feedback` per subcommand**
   (`objective.rs:13`, `feedback.rs:17`). 242+188 → four ~50-line functions each.
   Pure parse+print; the byte-level tests already exist. Low value, very low
   risk — do it as the exemplar for how a new group verb should look.
4. **Finish the `ArgCursor` migration** (`lifecycle.rs:97,196,326`,
   `models.rs:10`) and add `split_eq()` (`mod.rs:95`). Deletes ~120 lines of
   hand-rolled `args.get(i+1).ok_or(...)` and the four `--x=` arms in
   `submit-result`. Cover: `tests/cli-parsing.rs` already pins the payload rules
   the index loops must keep.
5. **One JSON object writer** for the 22 hand-templated sites. Byte-identical
   output required, so this is the one refactor where the tests are the only
   spec: `tests/inbox.rs`, `tests/lock.rs`, `tests/capture.rs`,
   `tests/objective.rs`, `tests/history.rs` all assert on `--json` text.

Explicitly **not** worth doing: splitting `cmd_channel` (the shared body is the
point), splitting `dispatch_after_config` (a match table), merging `surface.rs`
into the parsers (that would be a 2000-line rewrite for a drift risk the tests
mostly cover), or touching the TUI's dependency footprint (it has none).

### The single highest-value change

If only one thing is done: **make `cli/surface.rs` the single declaration that a
test compares the parsers against.** Today a flag lives in three places — the
parser's `match` arms, `surface::Verb.flags`, and the help page prose — and the
only enforced relation is *page ⊇ surface*. A test that, for every
`Verb.flags` entry, asserts the parser accepts it and that `--unknown-flag` is
refused (the plumbing already exists in `tests/cli-parsing.rs` and
`src/commands/mod.rs:cli_tests`) turns "three copies kept in sync by review"
into "three copies kept in sync by CI". That is cheap, and it is the one failure
mode where a refactor here quietly breaks agent-facing contracts rather than
just making the code longer.

---

## 7. What I did not verify

- Whether `surface::VERBS` and the 42 in-line usage strings agree today. I
  sampled `worker list/spawn/wait/prune/status`, `lock acquire`, `feedback
  report`, `objective write` — all consistent — and no test asserts it, so
  "currently consistent, unenforced" is the strongest claim I can make.
- Runtime behaviour of the `default_approve` divergence end to end: I read the
  two construction sites, I did not run the dashboard against a project with
  `default_approve = true`.
- Cycle counts / build-time effect of the `commands -> dashboard` edge; only the
  textual import direction was checked.
- No `forge check`/`forge test` was run: this was a read-only review.
