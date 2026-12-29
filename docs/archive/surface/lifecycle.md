<!-- Audit snapshot, read-only. Source: target/scratch/surface-audit/lifecycle.md,
     written by a worker at commit a999fb6. Line numbers drift; findings stand. -->

# Surface audit — project lifecycle verbs

Scope: `init`, `install`, `restore`, `doctor`, `models`, `config`, `log`,
`history`, `master`, `tui`, `back`, `help`. For each: reachable, documented,
tested, distinct from its neighbours. Flags no caller sets, verbs that
duplicate another, and commands only discoverable in source.

Method: read `src/cli/surface.rs` (the one verb table), `src/cli/dispatch.rs`,
the command bodies, the static pages in `src/help.rs`, and the integration
suite; then ran the built binary (`target/debug/mx 0.1.0+1002.55c57689.dirty`,
Dec 13) for every verb's `--help`, `-h`, usage-error and read-only paths, with
`HOME`/`MX_STATE_HOME` isolated in `/tmp/lt` where the command writes. No edits
were made.

---

## 1. Verdict per verb

| Verb | Reachable | Page + index | Behavioural tests | Distinct |
|---|---|---|---|---|
| `tui` | yes — bare `mx`, `mx tui`, `mx dashboard` | page, index, alias block | strict-tail only (`tests/cli-parsing.rs:171`); the screen itself via `tests/dashboard-repaint.rs` | by design identical to bare `mx` |
| `master` | yes, and before config loads | page, index | `tests/master.rs` (12 tests), `tests/cli-parsing.rs:325,341` | superset front end: its `enter` opens the same dashboard |
| `init` | yes, before config loads | page, index | `tests/install.rs:488,518`, `tests/cli-parsing.rs:226` | distinct target from `install`; **no cross-reference either way** |
| `install` | yes, before config loads | page, index (harness list) | `tests/install.rs:11,79,97,121,410`, `tests/harnesses.rs` | distinct; leaves a lock sidecar (§4.7) |
| `doctor` | yes, before config loads | page, index | `tests/doctor.rs` (12 tests) | overlaps `config` output; checks nothing about `init`/`install` |
| `log` | yes, before config loads | page, index | **almost none** (§3) | same body as `history`, different path |
| `history` | yes, anywhere, no project needed | page, index | one test (`tests/history.rs`) | same body as `log`, different path |
| `config` | yes, but **fails when the config is broken** | page, index | one assertion (`tests/cli-parsing.rs:212`) | overlaps `doctor` (§4.4) |
| `models` | yes | page, index | `tests/lifecycle.rs:2415–2582` (7 tests) | clear; `spawn --model` and `doctor` reference it correctly |
| `restore` | yes | page, index | `tests/lifecycle.rs:563,817,843,1905,1943,1997,3356` | distinct from `worker restart`; `general.restore_on_start` documented |
| `back` | yes (needs a live tmux session) | page, index, and in every worker brief | **only the strict-tail refusal** (§3) | distinct from `worker open` |
| `help` | yes (`mx help`, `mx help COMMAND`, `--help` on every verb, `-h` on every verb) | prose in `HELP` (`src/help.rs:152`), deliberately not in the index | `src/help.rs` unit tests incl. `every_table_entry_reaches_its_page` | n/a |

Reachability and documentation are in good shape: every one of the twelve
answers `--help` and `-h` (verified for all), has a page reachable through its
canonical path and every alias (`mx help logs`, `mx help home`,
`mx help dashboard` all resolve), and is listed in the `mx help` index except
`help` itself, which the prose covers. The front-end design is now genuinely
one table: `VERBS` drives the index, the alias block, the `--root`/`--socket`
strip rule and the brief, and the tests police it.

The problems are in the details and in the gaps between neighbours.

---

## 2. Flags and behaviour no caller sets

Candidates examined: every flag declared on these twelve rows in
`src/cli/surface.rs`.

| Flag | Parsed | Set by any test / doc example / in-tree caller |
|---|---|---|
| `master --list` | `src/master.rs:283` | yes (`tests/master.rs`, `tests/cli-parsing.rs:341`) |
| `master -l` | `src/master.rs:283` | **no** — tests only use `--list` |
| `master --json` | `src/master.rs:279` | yes (many) |
| `models --json` | `src/commands/models.rs:19` | yes (`tests/lifecycle.rs:2415`) |
| `log --lines` | `src/commands/logcmd.rs:43` | only as an invalid value (`tests/history.rs:15`) |
| `log -n` / `history -n` | same | **no** — the only mention is `src/cli/globals.rs:290`, which exercises it as a *value flag for stripping*, not for output |
| `log --json` | same | **no** — zero callers in `src/`, `tests/`, `docs/` |
| `history --json` | same | **no** — zero callers in `src/`, `tests/`, `docs/` |
| `log --path` | same | **no** for `log` (only `history --path` is tested) |
| `install`/`init`/`config`/`doctor`/`restore`/`tui`/`back`/`help` | no flags declared | — |

There are no *undocumented accepted* flags in this slice: every parser here
accepts exactly the table's set (checked against `cmd_log`/`cmd_history`,
`master::run`, `cmd_models`, `cmd_install`, `cmd_back`). The defect is the
mirror image: two documented output contracts (`mx log --json`,
`mx history --json`) have never been exercised by anything, and the `-n` short
form of both is advertised on the page and exercised only incidentally by a
strip test. `--json` is the flag an agent or script will reach for first.

---

## 3. Under-tested behaviour

**`mx back` has no behavioural test at all.** The only test touching it is the
"refuse a second positional" case (`tests/cli-parsing.rs:243`). Every branch of
`cmd_back` (`src/commands/lifecycle.rs:66–95`) is untested:

- config wins over `MX_ORCHESTRATOR` (the precedence `BACK_HELP` documents),
- the empty-target refusal ("no orchestrator session known"),
- the dead-session refusal ("orchestrator session `X` is not running"),
- `switch_client` inside tmux vs `attach` outside it (`enter_session`,
  `src/commands/lifecycle.rs:507`).

This is the one lifecycle verb that ships in *every worker's brief*
(`brief_lines`, `src/cli/surface.rs:1094`) and in the instructions block, so it
is the highest-traffic untested path in the slice.

**`mx log` as a CLI has no test of its own** — no dedicated test file, no
assertion on `--json` shape, `--path` output, `--lines` truncation, or its exit
code contract. It appears twice incidentally (`tests/lifecycle.rs:3142,3693`)
and once as a bad-argument fixture. `src/log.rs` internals are well covered
(rotation, `read_tail`, merge across rotation, redaction); the gap is exactly
the boundary the user touches.

**`mx config`** is asserted only for `"project root"` (`tests/cli-parsing.rs:212`).
Nothing pins the state-mode line, the "ignored local config" line, or the
harness row format.

**`mx models`** is the best-covered lifecycle verb (seven tests including JSON,
table, column and skip-line parsing). Nothing to do.

---

## 4. Findings, by severity

### 4.1 `mx log --path` cannot do its documented job (medium)

`LOG_HELP` (`src/help.rs:298`) says:

```
  --path                      print the log file path only
```

but `cmd_log` refuses before `--path` is ever read (`src/commands/logcmd.rs:15–24`):

```
$ (fresh project, no state dir) mx log --path
mx: no log: /tmp/lt/h4/.mx/projects/p3-… does not exist (run mx init)
[exit 1]
$ (same dir) mx history --path
/tmp/lt/h4/.mx/history.log
[exit 0]
```

Two problems in one:

1. `--path` is the one form that needs no file, and it is the one form that
   fails. `mx log --path` works only after something has created the state
   directory (`mx init` does; `mx config` does not).
2. `HISTORY_HELP` promises the identical flag with identical wording, and
   `history --path` prints a path that does not exist yet. The two pages
   describe the same contract; the two commands do not implement it.

Also note the message calls the *directory* "no log", and the fix it suggests
(`mx init`) is a config-writing command, not a logging one.

### 4.2 `mx config` does not print the state directory, and four documents say it does (medium)

Verified output (`mx config`, this repo):

```
project root  /home/lancelot/ai/mx
project file  /home/lancelot/.mx/projects/mx-61c4…/config.toml
global file   /home/lancelot/.config/mx/config.toml
state mode    global (default)
ignored       …/.mx/config.toml (exists but ignored in global mode; …)
default       claude
session prefix mx-
```

There is no `state` line. `mx doctor` has one (`state       …`), which is how
this was noticed. Claims to the contrary:

- `src/help.rs:109–112` (`HELP`, "Paths"): "`mx config` prints it, and
  `mx log --path`, `mx history --path` and `mx feedback path` print the file
  each command reads."
- `src/help.rs:265` (`INIT_HELP`): "(`mx config` prints that directory; …)".
- `src/help.rs:724` (same claim once more).
- `docs/agent-tools.md:451`: "`<root>/.mx` only … (`mx config` prints that
  directory …)".

`CONFIG_HELP` is the only place that describes `config` accurately — and by
omitting the state dir it silently contradicts the four cross-references. The
state dir is reachable only by taking the parent of "project file". Fix is
either one printed line or four doc edits; the printed line is cheaper and
makes `mx doctor`'s duplicate answer unnecessary.

### 4.3 `mx config` is the one diagnostic that dies with the thing it diagnoses (medium)

```
$ mx config      # config.toml corrupted
mx: /tmp/lt/h5/.mx/projects/p4-…/config.toml: line 1: expected key = value
mx: configuration error: /tmp/lt/h5/…/config.toml: line 1: expected key = value
[exit 1]
```

Two observations:

- The command whose whole job is "show me which config file is in effect"
  refuses to show anything when that file is broken — the moment you need it
  most. `mx doctor` prints `project` and `config` *before* loading and only
  then fails, which is the correct shape; `CONFIG_HELP` says nothing about
  this difference, so the natural first move (`mx config`) is the wrong one.
- The same parse error is printed twice (the loader prints, then `main` prints
  `configuration error: …`). Cosmetic, but it makes the recovery advice look
  broken.

The recovery path exists — `mx init` repairs a corrupt config and backs it up
(verified: `config was invalid; wrote a fresh one (backup: …toml.invalid)`) and
`INIT_HELP` documents it — but neither `CONFIG_HELP` nor the `mx config` error
mentions `mx init`.

### 4.4 `doctor` and `config` are two overlapping reports, and the pair is split wrong (medium)

Both print the project path and one row per harness. `doctor` additionally
probes tmux, login state, memory, codex flags and worker counts, and prints the
state dir; `config` additionally prints the global config path, state mode and
the ignored-local-config line. Neither points at the other, and the extra
`state` line sits on the command that four docs *don't* cite for it (§4.2).

Neither page states the split ("static picture" vs "probe"), so a user deciding
between them has only the index one-liners, which differ in a way that reads
like a version skew:

```
  mx doctor   check tmux, harness commands and config
  mx config   show the project root, config files and harnesses
```

### 4.5 `init` and `install` are two setup verbs with no edge between them (medium)

The split is real and worth keeping — `init` writes `config.toml` +
`ORCHESTRATOR.md` into the *state store*, `install` writes the
`<!-- mx:begin -->` block into the *repo* (`AGENTS.md`/`CLAUDE.md`) — but
nothing in the product connects them:

- `INIT_HELP` never mentions `install`.
- `INSTALL_HELP` never mentions `init`.
- `mx init`'s output ends at "Add this to your orchestrator instructions if
  useful: See …/ORCHESTRATOR.md" — no `mx install <harness>`, no next step.
- `mx doctor` checks neither.

Concrete consequence, verified in a fresh isolated project with a runnable
default harness and no instruction block:

```
$ mx doctor
…
state       /tmp/lt/h6/.mx/projects/p5-…
workers      0 tracked, 0 live

Everything is ready.
[exit 0]
```

Yet `AGENTS.md` has no `<!-- mx:begin -->` block, so every worker spawned there
skips the project contract that `AGENTS.md` (this repo) and
`docs/agent-tools.md:526` call the only brief channel. The preflight says
"ready" for a project that is not wired. `doctor` is the natural place for one
line — "instructions block missing for <default_harness>: run `mx install
<default_harness>`" — and that single line would also close the `init`→`install`
gap.

A secondary `init` issue: in the default global state mode it writes to
`$MX_STATE_HOME/projects/<slug>/config.toml`, i.e. far from the repo, and says
so only by printing the path. `docs/dev-workflow.md:202` still lists
"`.mx/config.toml` | local, created by `mx init`", which is false in the
default mode.

### 4.6 `master` and `tui` are properly distinct; the drift is inside `master` (low)

`master` reuses `tui::paint` and `Terminal` (src/master.rs:25, 420), has its own
key loop, and layers a cross-project store scan on top; `tui` renders one
project. It even refuses cleanly in local state mode with a reason and a
pointer to the dashboard. Not a duplicate.

Two small defects:

- `master::run`'s unknown-option usage line omits the short flag its own page
  documents: `src/master.rs:266` prints `usage: mx master [--list] [--json]`
  while `MASTER_HELP` (`src/help.rs:394`) says `mx master --list, -l`.
- With an empty store, `mx master --list` prints nothing at all and exits 0
  (verified with an isolated state home). `--json` at least prints `[]`. No
  test asserts the empty case; a script cannot tell "no projects" from "broken".

### 4.7 `mx install` leaves a lock sidecar in the user's repo (low)

```
$ mx install claude          # in a plain directory, no project marker
claude integration installed for /tmp/lt/p6
  /tmp/lt/p6/CLAUDE.md
$ ls -a
CLAUDE.md  CLAUDE.md.lock
```

`INSTALL_HELP` promises "Nothing else is written — no server configuration, no
harness-specific directory, no extension." The `.lock` sidecar
(`src/config/instructions.rs:187 lock_instructions`) is never removed.
mx's own `.gitignore` had to add `/AGENTS.md.lock` and `/CLAUDE.md.lock`
(lines 26–27) — the repo already works around it. A user's repo gets an
untracked file they will commit or fight with, and `mx install` can be re-run
from any harness.

Also: `install` happily writes into a directory with no project marker
(verified) and `init` equally so, with no warning; every other diagnostic path
in mx is loud about a root that looks wrong.

### 4.8 The `mx install` usage error cannot be pasted (low)

The page and the index render the harness alternatives pipe-separated
(`<!--MX_HARNESSES_PIPED-->`), but the runtime error uses the comma-separated
form (`src/commands/install.rs:13–19`):

```
$ mx install --bogus
mx: unknown option '--bogus' for mx install

usage: mx install claude, codex, freebuff, omp, pi, freepi, opencode, unharnessed
```

Read as a usage line, that is `mx install claude` plus seven stray arguments —
which `mx install` rejects with `unexpected argument`. `src/commands/mod.rs:238`
pins the comma form (`err.contains("usage: mx install claude")`), so fixing the
text means updating that assertion.

### 4.9 `log` and `history`: same body, names that hide the scope (low)

`cmd_history` is literally `dump_log(&log::history_path(), args, "mx history")`
(`src/commands/logcmd.rs:128`); the two verbs share every flag and every
failure mode. They are distinct by *scope* (project vs cross-project) and both
pages say so, and they cross-reference each other correctly. The friction is
naming: the project trail is `log`, the global one is `history`, and neither
word carries the scope. A user wanting the global trail tries `mx log
--global` and gets `unknown option '--global'`.

Reachability is asymmetric in a way the pages state but the commands do not
reinforce: `mx history` works anywhere even with no project
(`HISTORY_HELP`: "it answers even outside a project and with a broken config",
verified), `mx log` needs a project root and a state directory.

Two smaller points:

- `mx help`'s alias block lists `mx logs` and `mx home`, but neither
  `LOG_HELP` nor `BACK_HELP` names its own alias, while
  `ORCHESTRATOR_PROMPT_HELP` explicitly does ("`mx prompt` alias"). Two
  conventions for the same fact.
- `mx history --json` is unstable by construction: the invocation's own `call`
  line is written before the tail is read, so every run includes itself (no
  matching `exit` line yet). Harmless if documented; it is not.

### 4.10 `tui`'s page omits the three things a user needs (low)

`DASHBOARD_HELP` (`src/help.rs:409`) is a key list. It does not say that

- the command needs an interactive terminal (verified failure:
  `mx: mx needs an interactive terminal: No such device or address`),
- scripts should use `mx worker list --json` instead,
- `mx dashboard` and bare `mx` are the same screen (the index and the alias
  block say so; the page does not),
- the dashboard restores workers on start when `general.restore_on_start` is
  set — that fact lives only in `RESTORE_HELP`.

### 4.11 Every human-readable command here panics on a closed pipe (medium, cross-cutting)

`mx config | head -2`, `mx history -n 500 | head -1` and `mx log | head` are
normal usage. Because Rust ignores `SIGPIPE` and `main` does not handle `EPIPE`,
the `println!` panic escapes:

```
$ ./target/debug/mx config | head -2 >/dev/null; echo $?
101
thread 'main' panicked at library/std/src/io/stdio.rs:1162:9:
failed printing to stdout: Broken pipe (os error 32)
```

Reproduced 2 of 3 runs for `config` and 2 of 3 for `history` (race-dependent on
the pipe buffer). This affects `config`, `doctor`, `log`, `history`, `models`,
`master --list` — every report-shaped command in this slice — and it turns a
successful diagnosis into exit 101 for a user piping into `head`/`less`.

### 4.12 Missing pointers for agents (low)

- The worker brief (`brief_lines`, `src/cli/surface.rs:1094`) carries worker
  verbs plus `back` only; the instructions block
  (`capability_cli_lines`, `src/config/instructions.rs:90`) adds
  `orchestrator-skill`. Nothing an agent receives by default mentions
  `mx log` or `mx history`; the only pointer is
  `docs/agent-tools.md:630` ("read … the project diagnostics log with `mx log`
  … `mx history` is the global trail") inside a "what is not available"
  section.
- `mx doctor` and `mx config` are human-only: no `--json`, unlike `log`,
  `history`, `models` and `master`. An orchestrator cannot machine-read the
  preflight it is told to run.

---

## 5. What is healthy (so the next audit does not re-litigate it)

- One command table (`src/cli/surface.rs`) genuinely drives index, aliases,
  global-strip, brief and `--help` scanning; `top_level_aliases_are_listed_aliases`,
  `every_table_entry_reaches_its_page`, `compiled_text_only_names_commands_the_surface_has`
  and `the_index_names_every_command` all pass and would catch an unlisted
  verb.
- Strict tails: `tui`, `config`, `restore`, `doctor`, `init`, `back`, `master`
  all refuse a stray positional before doing work, pinned in
  `tests/cli-parsing.rs:156,226,243,307`.
- `mx install` correctly refuses options and a second positional, and
  `mx install <unknown>` lists the built-ins.
- `models`, `master`, `restore` and `doctor` are the best-covered verbs in the
  slice and were clean on inspection.

---

## 6. Suggested order of work

1. `mx config`: print the `state` line; make it a pre-config command (or at
   least read the config path without a full parse) so it survives a broken
   config; mention `mx init` as the repair. Closes §4.2 and §4.3 with one edit.
2. `mx log --path`: answer before the missing-log check; give `log` the same
   "missing file is not an error" shape as `history`. Closes §4.1.
3. `mx doctor`: one line for a missing `<!-- mx:begin -->` block pointing at
   `mx install <default_harness>`. Closes §4.5.
4. EPIPE handling in `main`. Closes §4.11 for every report command at once.
5. Add behavioural tests for `cmd_back` and for `log`/`history --json`/`-n`;
   fix `master::run`'s usage line and the comma-form `install` usage (update
   `src/commands/mod.rs:238`).
6. Remove the `AGENTS.md.lock`/`CLAUDE.md.lock` sidecar, or document it.

No source files were modified.
