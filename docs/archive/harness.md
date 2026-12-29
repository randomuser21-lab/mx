<!-- Audit snapshot, read-only. Sources: target/scratch/arch-audit/harness.md,
     written by a worker launched at commit 74b886c. Line numbers are from that tree
     and may have moved since; the findings, not the numbers, are the record. -->

# Architecture audit — the harness abstraction

Slice: `src/harness/{mod,ctx,builtins}`, the nine built-in specs and drivers,
`src/config/` harness command building, and the seams where the rest of mx
touches them (`worker/`, `commands/`).

Review only; no source was edited and no build was run. Every number below
comes from reading the code and from `wc`/`grep` over the tree at `a999fb6`.
Where I claim "must change", it is derived from a literal enumeration in a test
or a doc, quoted with its line number.

Verdict up front:

- **The `Builtin`/`HarnessSpec`/`HarnessDriver` split pulls its weight.** The
  static-spec / owned-config / behaviour split is the right shape, `Builtin`
  as identity (instead of an enum) is a real win, and the compile-time-default
  hooks mean a harness file only writes its deviations.
- **The abstract part is ~90% data wearing a behaviour costume.** Eight of the
  nine driver hooks return a constant or a fixed path, and two of them (install,
  session dir) are the same body copy-pasted across every harness that needs
  them. That duplication, not the split, is the cost.
- **A tenth harness that needs no new field costs 7 files and 5 hand-maintained
  enumerations (~15 edits).** All of them fail loudly except the docs table. A
  tenth harness that needs a *new capability* costs ~7 more files, because the
  config mirror is a hand-written 13-field copy in nine places.
- **Three harness-specific things have leaked out of `src/harness/`**: the
  per-worker file purge in `worker/kill.rs` (name dispatch + direct `builtins::`
  calls), ~25 lines of Codex policy in `commands/doctor.rs` behind
  `Builtin::is_codex()`, and an OMP migration in `config/mod.rs` keyed on
  `h.name == "omp"`. Everything else — status, wait, identity, registry, env,
  models — is clean.

---

## 1. What the slice actually is

| File | Lines | Non-test | Role |
|---|---|---|---|
| `src/harness/mod.rs` | 27 | 27 | re-exports + the one free function (`install`) |
| `src/harness/ctx.rs` | 128 | 128 | `HarnessCtx`, `SpawnPlan`, `TaskDelivery`, `LoginCheck`, the `HarnessDriver` trait (9 hooks, 8 defaulted) |
| `src/harness/builtins/mod.rs` | 225 | 225 | `HarnessSpec` (13 fields), `Builtin`, `BUILTINS`, `CUSTOM`, `from_name`, alias resolution, accessors |
| `src/harness/builtins/<name>.rs` ×8 | 1157 | 918 | one `SPEC` + one `BUILTIN` + one `Driver` per harness |
| `src/harness/tests.rs` | 511 | 511 | the cross-harness contract |

Per-harness payload (non-test lines in `builtins/<name>.rs`):

| harness | lines | test lines | what is genuinely its own |
|---|---|---|---|
| pi | 52 | 0 | 13-field spec, 1-line install |
| opencode | 97 | 0 | spec, install, `submit_presses`→0, login path |
| freepi | 100 | 0 | spec, install, 4 delivery overrides, login path |
| unharnessed | 102 | 0 | spec, install, session dir, login path |
| claude | 81 | 38 | spec, install, a legacy MCP purge (upgraded-binary cleanup) |
| freebuff | 120 | 0 | 60 lines of verified-facts prose, spec, 3 overrides, login path |
| omp | 91 | 32 | spec, session dir, install, `continues_conversation` |
| codex | 275 | 169 | the trust profile writer + its 169 lines of tests |

Median payload ≈ 100 lines, of which ~20 is spec boilerplate and ~60 is prose
that earns its place (freebuff's module doc is the only record of which CLI
version each flag was proven against). The real Codex outlier is the trust
profile: it is the only driver that does I/O in `spawn_plan`, and it carries
its own serialisation, migration of a legacy global profile, purge, and three
tests about not deleting another project's entry.

## 2. Does the split pull its weight?

**Yes, and the alternative is documented history.** Commit `6b8322b` collapsed
six files (`config/spec.rs`, `harness/kind.rs`, `harness/builtin.rs`,
`harness/drivers.rs`, `harness/helpers.rs`, `mcpconfig/<name>.rs`) plus a
`HarnessKind` enum into one file per harness. The enum is gone; identity is
`&'static Builtin`, and `from_name` is the only name-to-identity path. Nothing
in the tree keeps a second copy of the harness list: `builtin_names()` feeds
`mx install` usage, the instructions block (`config/instructions.rs:53`), the
help pages (`help.rs:44`, `:1412`), and `mx config`'s default table. Three
hand-written copies "had already lost `freebuff`" per `help.rs:1403`, which is
exactly the failure mode the single table fixed.

Three types, three jobs, no overlap:

- `HarnessSpec` — `&'static` data, overridable by TOML. Needed because
  `Config` is layered (`defaults < global < project`) and owned, while the
  default table must live in rodata.
- `config::Harness` — the owned, merged copy. Legitimately separate.
- `HarnessDriver` — the behaviour that cannot be a string: write a file
  (Codex), create a directory (OMP/Unharnessed), type keys (freepi/freebuff),
  resolve a credential path from env.

The flaw is not the split, it is that **most hooks are not behaviour**:

| hook | impls beyond default | what it really is |
|---|---|---|
| `install` | 8 of 8 | **one filename** (`CLAUDE.md`, else `AGENTS.md`) |
| `task_delivery` | 2 | data (`Keys` for 2 harnesses) |
| `needs_extended_keys` | 2 | **derived**: true exactly for the `Keys` harnesses |
| `multiline_keys` | 1 | data (`false` for freepi) |
| `submit_presses` | 2 | data (`10` freepi, `0` opencode where it is never read) |
| `login_check` | 4 | data (path + hint), computed from env at call time |
| `continues_conversation` | 1 | data, and redundant with `resume_args` (see F3) |
| `session_state_dir` | 2 | **one derivable template** |
| `spawn_plan` | 3 | the only genuinely behavioural one (Codex writes; the other two create a dir) |

So the trait is one real hook (`spawn_plan`) plus eight fields. Keeping the
trait is still justified — it is the seam that lets a harness do I/O without a
`match` in `worker/` — but the two hooks that are *copy-pasted bodies*
(`install`, `session_state_dir`) are pure cost, and one hook
(`needs_extended_keys`) is a redundant bit that can only disagree with
`task_delivery`.

`SpawnPlan` as a one-field struct (`ctx.rs:36`) is over-structured but
harmless: it documents that a plan is argv plus optional side effects, and it
costs three `Ok(SpawnPlan{args})` sites.

## 3. How much per-harness code is copy-paste

Measured on the eight builtin files.

### 3.1 `install` — 8/8 identical, 100% copy-paste

Every driver:

```rust
fn install(&self, _name: &str, root: &Path) -> Result<Vec<PathBuf>, String> {
    install_result(root, vec![], "AGENTS.md")   // CLAUDE.md for claude
}
```

Eight `use crate::config::instructions::install_result;` lines, eight trait
methods, ~40 lines of code and eight import lines — to say one string per
harness. `install_result`'s middle parameter (`config/instructions.rs:251`) is
`mut files: Vec<PathBuf>` and is **always `vec![]`** at every call site: a
vestige of the removed MCP wiring. `mx install` cannot install anything but the
instructions block, for any harness, in any configuration.

Collapsible to `instructions_file: &'static str` on `HarnessSpec` plus one
`Builtin::install` that errors when it is empty (which is exactly the current
`CUSTOM` default message). Saves ~48 lines and one trait hook, and a tenth
harness drops its `install` impl entirely. It would also make
`mx install <custom>` able to write `AGENTS.md` instead of refusing a harness
whose install is identical in every way.

### 3.2 session directory — 2/2 identical, ~85% copy-paste

`omp.rs:22-26` + `:56-84` and `unharnessed.rs:49-53` + `:60-80` are the same
code twice:

```rust
<name>_session_dir(root, session) = project_state_dir(root)/<name>/sessions/<session>
spawn_plan   → ensure_dir(dir) → Ok(SpawnPlan{ args: ["--session-dir", dir] })
session_state_dir → Some(the same dir)
```

Both even spell the identical error string shape. The only content difference is
the harness name in the path and freebuff's prose. The shape is derivable from
the harness name, so this pair is a template:
`session_dir: Option<&'static str>` (`Some("{harness}/sessions/{session}")`)
would cover both, keep `kill --forget`'s hook honest, and remove ~60 lines
plus one unit test.

### 3.3 login check — 4 impls, 3 share a shape

```rust
freepi      → home/.free-pi/agent/credentials.json          (no override)
freepi      → home/.free-pi/agent/credentials.json       (no env override)
freebuff    → $FREEBUFF_CONFIG_DIR else home/.config/manicode
opencode    → $XDG_CONFIG_HOME/opencode else home/.config/opencode
unharnessed → $UNHARNESSED_CODING_AGENT_DIR else home/.unharnessed
```

Three are "env override, else home-relative"; there is no shared helper, so the
`filter(|v| !v.is_empty())` + `or_else(home_dir)` + `.unwrap_or(".")` incantation
is written three times (~30 lines). A four-line `util::env_or_home(var, rel)`
halves it. Low stakes; the hooks themselves are correct and `doctor` reads them
generically (`doctor.rs:107`).

### 3.4 model handling — zero per-harness code

This is the best part of the design and worth naming as such: six spec fields
(`model_args`, `models`, `models_command`, `models_json_key`, `models_column`,
`models_skip_lines`) cover six harnesses with no harness name anywhere in
`commands/models.rs`. The template-expansion split in `config/build.rs` is also
right: `{model}` expands only inside `model_args` (`expand_model`), with a
comment at the only call site that may see it.

The price is boilerplate: the 8 spec literals contain **43 empty-field lines**
(`prompt: ""`, `brief_args: &[]`, `models: &["…"]` …), 5.4 per harness. The four
`models_*` fields plus `models` are a self-contained sub-record; a nested
`ModelsSpec` with `Default` would cut ~4 lines per file and, more importantly,
cut 5 fields from the config mirror in §4.

### 3.5 task delivery — knobs, not copy-paste

Four bits (`task_delivery`, `needs_extended_keys`, `multiline_keys`,
`submit_presses`) for two `Keys` harnesses. They are facts, not repeated code,
but three of the four are over-specified — see F2/F4. `deliver_task_by_keys`
(`worker/session.rs:230-316`) is generic and lives correctly outside the
harness layer; its free-pi-specific *comments* are the only leak (it applies
free-pi's retype-once recovery to freebuff too, which is a reasonable bet, not
a bug).

## 4. What adding a tenth harness actually costs

### Case A — a harness with no new capability (the common case)

Measured by walking every literal enumeration that mentions the current eight:

| File | Lines | Change |
|---|---|---|
| `src/harness/builtins/<name>.rs` | — | new file, ~50-120 lines |
| `src/harness/builtins/mod.rs` | `:20`, `:64-72` | `pub(crate) mod` + one `BUILTINS` entry |
| `src/harness/tests.rs` | `:89-99` | one row in the restart table (**fails until added**) |
| `src/harness/tests.rs` | `:188-201` | one name in `handled` (**fails until added**) |
| `src/harness/tests.rs` | `:7-30` | alias rows, only if it declares aliases |
| `src/harness/tests.rs` | `:51-80` | delivery lists, only if it is `Keys` |
| `tests/harnesses.rs` | `:47-96`, `:98-107` | one `Expect` (~6 lines) + one `ALL` entry |
| `tests/install.rs` | `:12-21` | one `(name, instructions file)` row |
| `README.md` | `:10` | the prose list |
| `docs/agent-tools.md` | `:56-58`, `:519-531` | the list and the brief/task channel table |

**7 files, 5 enumerated tables, ~15 edits.** The good news is that four of the
five tables are *pins that fail loudly* — `every_builtin_receives_the_brief_through_its_channel`
says so in a comment ("A new built-in must be given a channel here before this
passes"), and `every_builtin_declares_whether_a_restart_keeps_its_conversation`
exists precisely so a new driver cannot silently inherit the wrong side. That
is the right kind of duplication: it forces a decision at the moment a harness
is added.

The bad news is the fifth: the `docs/agent-tools.md` channel table (`:519-531`)
restates the same matrix (`claude/pi/unharnessed` → `--append-system-prompt`,
`codex` → `-c developer_instructions=`, `opencode` → `--prompt`, `freebuff/freepi`
→ keys, `omp` → `AGENTS.md` block) and **nothing pins it**. It is the one
enumerable that can rot in silence — and `help.rs:1403` records that exactly
that already happened once with the help pages.

### Case B — a harness that needs a *new* capability

If the tenth harness needs one new field or hook (an approval flag, a different
brief channel, a state file), the config mirror is a hand-written 13-field copy
in five places:

| Place | Lines | What it does |
|---|---|---|
| `harness/builtins/mod.rs:36-50` | 13 | `HarnessSpec` |
| `config/mod.rs:20-58` | 13 + docs | `Harness` (owned) |
| `config/mod.rs:127-141` | 13 | `HarnessLayer` (TOML overlay) |
| `config/mod.rs:293-305` | 13 | overlay merge |
| `config/mod.rs:312-327` | 13 | new-entry construction |
| `config/spec.rs:8-30` | 13 | static → owned mapper |
| `config/parse.rs:194-208`, `:311-327` | 13 + 13 | `HARNESS_KEYS` + match arms |
| `config/brief.rs:63-112` | ~35 | `default_config_text` writer |
| `harness/tests.rs:412-470` | ~60 | the pin test |

That is **~200 lines of mechanical mirror for the field set as a whole** — a new
field therefore costs ~10 edits in 9 places, and a harness that needs one costs
all of them — plus a **~60-line test that exists only because the copy is
manual** (`every_builtin_matches_its_default_config_entry`,
which the comment admits: "nothing made the two tables agree"). Plus the trait
hook in `ctx.rs`, the accessor in `builtins/mod.rs`, and the docs.

This is the single biggest structural cost in the slice, and it is not the
trait's fault — it is the absence of one macro. A `macro_rules!` (or a
`HarnessSpec`-shaped `Default` + `..Default::default()` in each literal) would
collapse the spec boilerplate and the mirror to one declaration. Note also that
the mirror is *deliberately* line-by-line: `parse.rs` and `brief.rs` each keep
their own key list, so a new field can be accepted by the parser and silently
omitted from a generated config file (the comment at `brief.rs:96-99` records
that this exact bug shipped once).

### Case C — removing a harness

Cheap: delete the file, delete the `mod` line and the `BUILTINS` entry, and the
five pins fail with the old name in the message. The one residue that survives
removal is prose: `config/mod.rs:47` still documents `models_json_key` with a
dead example ("`fx`: one `ids` array of names") for a harness this tree does
not ship, and `config/mod.rs:357` keeps an OMP-specific migration forever (F5).

## 5. What leaks out of `src/harness/`

`grep` for `builtins::`, `spec.name`, and `is_codex` outside `src/harness/`
finds four places (seven lines). Everything else is clean.

### F1 — per-worker file purge is name-dispatched in `worker/kill.rs` (real)

`worker/kill.rs:425-432`:

```rust
fn purge_per_worker_files(root: &Path, worker: &Worker) -> Result<(), String> {
    let kind = crate::harness::from_name(&worker.harness);
    if kind.is_codex() {
        crate::harness::builtins::codex::purge_codex_profile(root, &worker.name)?;
    } else if kind.spec.name == "claude" {
        crate::harness::builtins::claude::purge_claude_mcp_config(root, &worker.name)?;
    }
    Ok(())
}
```

This is the only place outside `src/harness/` that reaches into a `builtins::`
module, and it is the wrong shape:

- The abstraction already has a hook for "per-worker state this harness owns":
  `HarnessDriver::session_state_dir`, called generically at `kill.rs:405` and
  documented in `docs/architecture.md:425` as proof that forget "is not a
  per-harness special case". Files got a `match` on the name instead of the
  same hook (`fn purge(&self, root: &Path, worker: &str) -> Result<(), String>`,
  default `Ok(())`). Codex's purge is 40 lines with legacy-migration logic; it
  belongs next to the writer that created the file, not in `worker/`.
- **`kind.spec.name == "claude"` is a raw string compare against a spec field**,
  bypassing `from_name`'s alias handling that the line above just used. A
  configured `[harnesses.CLAUDE]` or an alias resolves `is_codex()` correctly
  (it compares `spec.name`) but the `else if` compares the same field, so this
  happens to work — it is still the only place that spells a harness name
  outside the registry.
- **The two forget paths disagree.** `kill.rs:235-236` (record-less forget)
  purges *both* files unconditionally; `purge_per_worker_files` purges *one*.
  Both are no-ops when absent, so this is not a live bug, but it means the
  cleanup rule has two spellings and only one of them is harness-aware.

### F2 — `Builtin::is_codex()` exists to serve 25 lines of doctor policy (real)

`builtins/mod.rs:171` — `pub(crate) fn is_codex(self) -> bool { self.spec.name == "codex" }`,
used at exactly one site (`doctor.rs:123`) and documented as "never for status
decisions". It is true: status/wait/identity/registry contain zero harness
conditionals.

But the code it guards is Codex policy in `commands/`:

```rust
// doctor.rs:118-152
if !…is_codex() { continue; }
// -a never / --approve-for-me must be present, else "workers will wait on a prompt"
// --no-alt-screen must be present, else "capture only sees the visible screen"
```

The *reason* those flags are mandatory is written in `codex.rs`'s spec comment
(`:24-27`), and the spec is what sets them. The check that a user override did
not remove them is harness knowledge sitting in `commands/`. A driver hook
(`fn config_warnings(&self, h: &Harness) -> Vec<String>`, default empty) would
delete `is_codex()` and move 25 lines back to `codex.rs`, where the third
invariant of the design ("lifecycle code asks the driver instead of comparing
names", `docs/architecture.md:415`) already says it belongs.

### F3 — the resume rule is written three times (moderate)

`continues_conversation() || !harness.resume_args.is_empty()` appears at
`worker/restart.rs:208` and `:374`, and is re-implemented as a closure in
`harness/tests.rs:89`. There is no `Harness::continues_task()` helper, so the
rule that decides "does a restart resend the task" is a disjunction the caller
must remember to spell. The comment at `ctx.rs:22-30` says this is deliberate
(one place for the rule), but the one place is a formula, not a function.

Knock-on consequences, all cheap to fix:

- `omp.rs:76-80` overrides `continues_conversation` to `true` while its spec has
  `resume_args: &["--continue"]` — the disjunction is already true, so the
  override changes nothing on any live path. It is pinned by
  `harness/tests.rs:48` and the restart table at `:89-99`, i.e. tested rather
  than used.
- `unharnessed` does the same thing as OMP (session dir + `resume_args`) but
  does *not* override `continues_conversation`. Both behave identically only
  because the disjunction's second half covers them. Two harnesses with the
  same architecture, one hook apart: the next reader has to work out which one
  is canonical.
- `opencode.rs:72-75` overrides `submit_presses` to `0` with the comment
  "Unused: the task is delivered in argv, so no Enter is pressed" — a hook value
  that exists only to be asserted in `harness/tests.rs:127`.

### F4 — `needs_extended_keys` is derivable and can only disagree

`ctx.rs:70-76` defaults it to `false`; the two overrides (`freepi.rs:54`,
`freebuff.rs:96`) are the two `Keys` harnesses, and both return `true` with the
comment "Keys delivery: without extended keys a modified Enter is lost". It is
exactly `task_delivery() == TaskDelivery::Keys`. Two bits that must be kept in
step by hand, on the one axis (`Argv` vs `Keys`) where getting it wrong is
silent: an `Argv` harness with `true` pays for extended keys it does not need,
a `Keys` harness with `false` loses the Enter.

### F5 — an OMP migration lives in `config/`, keyed on a case-sensitive name (real, small)

`config/mod.rs:355-361`:

```rust
if h.name == "omp"
    && h.brief_args == ["--append-system-prompt".to_string(), "{brief}".to_string()]
{ h.brief_args.clear(); }
```

A harness-specific migration in the generic config normaliser. Two defects:

1. `h.name == "omp"` is case-sensitive, and `normalize` deliberately preserves
   the written casing (`config/mod.rs:284-290` explains that the merge matches
   `eq_ignore_ascii_case` but keeps the user's spelling). A user who wrote
   `[harnesses.OMP]` with the legacy vector keeps it, and OMP gets an
   `--append-system-prompt` that masks `.omp/APPEND_SYSTEM.md` — the exact
   regression the migration exists to prevent. Same for the declared alias
   route if a layer ever carries one.
2. It is the only place in `config/` that knows a harness by name. The
   migration is one-time and inert for every other harness, so the cost is not
   the line — it is that the rule's home is not `omp.rs`, and
   `docs/architecture.md:429` documents the *outcome* ("the legacy vector is
   cleared at load") without a reader being able to find the rule from the
   harness.

### What is clean (worth not "fixing")

- **No harness conditionals anywhere in status, wait, identity, registry,
  capture or the dashboard.** `worker/status.rs`, `worker/wait.rs`,
  `worker/identity.rs` (941 lines) mention the harness only as record data.
  `docs/architecture.md:53` — "Which source decides a worker is finished is tmux
  for every harness" — is true in the code.
- **The environment is harness-agnostic.** `build_envs` exports ten `MX_*`
  variables for every worker; nothing is keyed on the harness. `MX_BRIEF` is
  exported for a reader mx does not itself use, and `harness/tests.rs:235-256`
  pins that OMP's argv does *not* duplicate it.
- **`models` is pure data.** Zero harness names in `commands/models.rs`; the
  JSON-key vs table-column switch is four spec fields and two helpers.
- **Alias resolution is centralised and warned.** `from_name` handles exact,
  case-insensitive and word-boundary aliases, and `warn_undeclared_alias`
  (once per name per process) catches a custom harness like `omp-local` that
  would otherwise inherit OMP's flags — with a test (`harness/tests.rs:42-49`)
  for the substring bug it replaced.
- **`install` writes only the instructions block**, for every harness, and
  `tests/install.rs:8-40` asserts no harness config file appears afterwards.
  The hook is redundant (§3.1) but its *contract* is the right one.

## 6. Recommendations, cheapest first

1. **`install` → a spec field.** `instructions_file: &'static str` on
   `HarnessSpec`; `Builtin::install` writes it or returns the existing
   "not supported" error. Deletes 8 impls, 8 imports, ~48 lines, one trait
   hook, and 5 lines of the `install_result` signature (`vec![]` is always
   empty). Makes `mx install <custom>` work.
2. **`needs_extended_keys` → derived.** Delete the hook; compute it from
   `task_delivery()`. Removes the only pair of bits that can silently disagree.
3. **`continues_conversation` → one helper.** Add
   `Harness::continues_task(&self) -> bool` (`config` side) implementing the
   disjunction, call it at `restart.rs:208` and `:374`, and drop OMP's
   redundant override (keep `resume_args` as the single source, as
   `omp.rs:70-74` already argues for). Delete opencode's unused
   `submit_presses` override and stop pinning it.
4. **Codex purge → a driver hook.** `fn purge_worker_state(&self, root, worker)`
   default `Ok(())`; call it from both forget paths in `kill.rs`. Deletes the
   `builtins::` import, the `match`, the `else if kind.spec.name == "claude"`,
   and reconciles the two disagreeing delete rules. Keeps the codex
   writer/purger pair in one file (which is where the 40 lines of legacy-match
   logic already are).
5. **Codex doctor policy → a driver hook.** `fn config_warnings(&self, h) ->
   Vec<String>`; delete `is_codex()` and 25 lines from `commands/doctor.rs`.
6. **Session dir → one template.** `session_dir: Option<&'static str>` forming
   `project_state_dir(root)/<template>` with `{session}`; one generic plan
   builder emitting `["--session-dir", dir]`. Collapses OMP + Unharnessed
   (~60 lines, one test) into data. Keep `spawn_plan` for Codex alone.
7. **Move the OMP brief_args migration** into `omp.rs` (or key it on
   `from_name(&h.name)` instead of `h.name`), so the name comparison happens
   where identity resolution already lives — and so it fires for `OMP`.
8. **Pin the `docs/agent-tools.md` channel table**, or replace it with a line
   that points at the tests. It is the only enumeration of the eight harnesses
   that can drift in silence.
9. **Optional: fold the config mirror.** A `macro_rules!` declaring the
   harness field set once would remove ~200 lines of nine-place copying and let
   `every_builtin_matches_its_default_config_entry` shrink or go. This is the
   only change here that touches many files; it is what makes Case B (a harness
   with a new capability) cheap instead of an eight-file edit.

## 7. What I could not verify

- **No build, no test run.** `forge check`/`forge test` were not executed for
  this review (review-only slice, and compilation is the machine's bottleneck).
  All "the tests fail until you add the name" claims come from reading the
  assertions, not from running them.
- **No trial tenth harness was compiled.** The Case A/Case B ledgers are
  derived from literal enumerations (`Expect`/`ALL`, `BUILTINS`, `HARNESS_KEYS`,
  the `handled` assertion), not from an experiment. A trial harness in a
  throwaway worktree would confirm the count in ~15 minutes and is the obvious
  next step if someone wants the number audited rather than argued.
- **Harness CLI behaviour is taken on trust from the builtin files.** The
  version-pinned claims (freebuff 0.2.39, OpenCode 2.4.2, pi 1.7.0,
  free-pi 0.6.25) were not re-checked against installed binaries; `claude`'s
  model aliases are documented as unverified in `claude.rs:24-26` already.
- **`submit_presses` timing** (1.1 s between presses, free-pi's 10) was not
  measured; I only audited that the knob is consistent with the code path that
  reads it.
