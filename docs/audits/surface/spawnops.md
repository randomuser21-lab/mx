<!-- Audit snapshot, read-only. Source: target/scratch/surface-audit/spawnops.md,
     written by a worker at commit a999fb6. Line numbers drift; findings stand. -->

# Surface audit — worker creation and destruction

Verbs: `worker spawn`, `worker spawn-team`, `worker restart`, `worker kill`,
`worker prune`, `worker approve`, `worker deny`.

Review only; no source was edited. Every verdict below was checked by reading
the parser (`src/commands/spawn.rs`, `src/commands/lifecycle.rs`), the body
(`src/worker/spawn.rs`, `team.rs`, `team_spawn.rs`, `restart.rs`, `kill.rs`,
`approve.rs`, `spawn_support.rs`), the table (`src/cli/surface.rs`), the pages
(`src/help.rs`) and the tests that pin them. Only one verdict is a runtime observation (F1, measured
with `target/debug/mx` in a throwaway project, since removed); nothing was
executed against tmux.

Legend: **live** = parsed and consumed on every path; **conditional** = live
only under a config/mode; **no-op** = parsed and discarded; **silent** = the
flag is dropped without a message; **late** = the failure it should prevent
happens after work has already started.

---

## 1. Flag inventory — every spelling of all seven verbs

28 logical flags across 38 spellings.

### `worker spawn` (10 flags, 17 spellings)

| Flag | Set by | Read where | Verdict |
|---|---|---|---|
| `--name`, `-n` | `commands/spawn.rs:38` | `SpawnRequest.name` → `check_name`, collisions, `build_record` | **live** |
| `--harness`, `-H` | `:41` | `resolve_harness` (`spawn_support.rs:170`) | **live** |
| `--task`, `-t` | `:44` | brief + launch command; also the one free positional | **live** |
| `--dir`, `-d` | `:47` | `resolve_working_dir` (`spawn_support.rs:138`) | **live** |
| `--model`, `-m` | `:55` | `resolve_harness` (rejects a harness with no `model_args`), record, command | **live** |
| `--objective`, `-O` | `:50` | `resolve_objective`; slug on the record, doc in the brief | **live** |
| `--open` | `:75` | `enter_agent` after a successful launch | **conditional** — see F2 (silent no-op for a `pending` worker; documented) |
| `--approve` | `:60` | `pending` on the request | **conditional** — live only when `general.default_approve = false` (it is the default, so live in practice) |
| `--no-approve` | `:63` | `approve = Some(false)` | **conditional** — meaningful only under `default_approve = true`; a no-op otherwise. No test names it. |
| `--approve-timeout SECS` | `:66` | `request.approve_timeout_secs`, read **only** inside the `if request.pending` branch (`worker/spawn.rs:135,153-157`) | **silent no-op** on a non-pending spawn; also cannot express "never" — see F2, F5 |

Note: `0` is overloaded. `worker/spawn.rs:153` treats `0` as "use
`general.approve_timeout_secs`", so with the config set there is no per-spawn
way to ask for "wait forever" even though `--approve-timeout 0` reads that way
in `config/brief.rs:56` ("0 = wait forever").

### `worker spawn-team` (5 flags, 6 spellings)

| Flag | Set by | Read where | Verdict |
|---|---|---|---|
| `--file`, `-f` | `:320` | spec read from the path; also the one free positional | **live** |
| `--open` | `:287` | `enter_agent(team.created.first())` at `commands/spawn.rs:412` | **conditional and wrong** — under `default_approve` every created member is `pending`, `enter_agent` then errors "session is gone" and the command exits 1 **after** printing a successful report. See F3. |
| `--max-in-flight N` | `:293` | `StreamBudget.max_in_flight` → `plan_stream` | **conditional** — dropped silently under `general.default_approve` (`commands/spawn.rs:392-396`), and inert with no budget/member exceeding it |
| `--memory-budget MB` | `:302` | `StreamBudget.memory_mb` | **conditional** — same drop; also inert when `--max-in-flight` already caps the wave |
| `--stream-timeout SECS` | `:311` | `StreamBudget.settle_secs` → `settle_timeout` | **conditional** — has no effect at all unless the plan is streaming (`plan_stream(...).is_streaming()`); `--stream-timeout` alone never turns streaming on. Same silent drop under `default_approve`. |

### `worker restart` (2 flags)

| Flag | Set by | Read where | Verdict |
|---|---|---|---|
| `--fresh` | `lifecycle.rs:203` | `RestartOptions.fresh` → task suppression + `build_resume_command` choice | **conditional** — byte-identical launch for claude, codex and opencode (no `continues_conversation`, empty `resume_args`), so it only changes anything for omp / freepi / freebuff. Help mentions only OMP. |
| `--model NAME` | `:207` | `candidate.model`; rejected if the harness has no `model_args` (`restart.rs:86`) | **live** — but has no `-m` short form while `spawn --model` does (`cli/surface.rs:409` vs `:174-191`) |

### `worker kill` (2 flags)

| Flag | Set by | Read where | Verdict |
|---|---|---|---|
| `--forget` | `lifecycle.rs:270` | `worker::kill(..., forget, ...)`; also skips the transition matrix | **live** |
| `--force` | `:273` | `check_self_kill` override | **live** |

Both are also accepted before the name (`kill --forget NAME`), and an
option-looking argument that matches a real worker name is kept as the name —
consistent with `spawn` accepting names that start with `-`.

### `worker prune` (6 flags)

| Flag | Set by | Read where | Verdict |
|---|---|---|---|
| `--done` | `lifecycle.rs:340` | selection predicate | **live** |
| `--failed` | `:341` | widens selection to `error`; also disables the implicit `done` | **live** |
| `--forget` | `:344` | branch body is `{}` | **no-op** — documented as such in `help.rs:988` and in the doc comment; still a flag that changes nothing. See F6. |
| `--dry-run` | `:345` | preview path | **live** |
| `--yes` | `:346` | required gate for a real run | **live** |
| `--parent NAME` | `:347` | direct-parent scope, re-checked under the lock in `kill_for_prune` | **live** — but only direct children, and there is deliberately no way to select roots (`""`), which `--parent` cannot express |

### `worker approve` (1 flag)

| Flag | Set by | Read where | Verdict |
|---|---|---|---|
| `--name`, `-n` | `commands/spawn.rs:181` | the worker to launch; the positional spelling is the documented one | **live** — redundant with the positional, and untested (`grep` finds no test using `approve --name`) |

### `worker deny` (2 flags)

| Flag | Set by | Read where | Verdict |
|---|---|---|---|
| `--name`, `-n` | `:224` | the worker to refuse | **live** — redundant with the positional |
| `--reason TEXT` | `:227` | `worker::deny(root, name, reason)` | **write-only to the log/stdout** — the reason is never stored on the record; `Worker` has no field for it (`approve.rs:174-177` only logs it). The doc comment claims the reason is why the record is kept ("who asked for what and why it was refused"), but `mx worker list --json` cannot show it. See F7. |

---

## 2. Findings, highest value first

### F1. A worker name is a filesystem path in the approval sidecar (write/delete primitive)
`approval_file` (`approve.rs:198-200`) joins `.mx/approvals/<name>` (or
`~/.mx/projects/<store>/approvals/<name>` in the default store mode) using the
**raw worker name**, while every other name-keyed file goes through
`registry::file_stem` (`record_io.rs:14`, hashed) or a slug. `check_name`
(`identity.rs:104-112`) allows `/` and `.`, so `..` segments survive validation
and escape the approvals directory.

Verified against `target/debug/mx` in a throwaway project (residue removed):

```
mx worker spawn --name ../../../../../../tmp/mx-probe-traversal --approve --approve-timeout 60 --task x
  -> exit 0, created /tmp/mx-probe-traversal containing "1797160892"
mx worker kill ../../../../../../tmp/mx-probe-traversal --forget
  -> removed /tmp/mx-probe-traversal
```

So a spawn writes an arbitrary file (a decimal timestamp) and `kill`/`deny`/
`sweep_approvals` delete that same path — all outside the project state
directory. Names arrive from the orchestrator, but also from a worker naming
its own children, so any worker can clobber or delete any file the invoking user
can write. The record itself is safe (hashed stem); only the sidecar is not.

Fix: derive the sidecar name the way records do (`file_stem(name)`), and tighten
`check_name` to reject `.` sequences. The hashed form also removes the odd-name
`EISDIR` failures this path produces today.

### F2. `spawn --approve-timeout` is a silent no-op unless the spawn is pending
`worker/spawn.rs:135` opens the pending branch and `:153-157` is the only
place `approve_timeout_secs` is read. In a project with
`default_approve = false` and no `--approve`, the flag is parsed, validated,
stored on the request and then never looked at. No warning, no error.
`mx worker spawn --name a --approve-timeout 1 --task x` therefore records a
worker that will never expire — the opposite of what the caller asked for.
Cheapest fix at the surface: refuse it (or warn) when `pending` is false.
A related gap: `0` means "use `general.approve_timeout_secs`"
(`worker/spawn.rs:153`), so with the config set there is no per-spawn way to
ask for "wait forever", even though `config/brief.rs:56` documents `0` that way.

### F3. `--open` means two different things on the two spawn verbs
`spawn` returns before `--open` when the record is pending
(`commands/spawn.rs:143-160`, the `pending` early return precedes `:165`), so
`--open` is a documented no-op. `spawn-team` does not: `commands/spawn.rs:410-413`
calls `enter_agent` on `team.created.first()` unconditionally. Under
`general.default_approve` that first member has no session, `enter_agent`
(`lifecycle.rs:494-505`) sees a dead session and returns `Err("session ... is
gone (start it again with mx worker restart NAME)")` — a suggestion that is
itself refused for a pending worker (`restart.rs:55-77`). The helper makes this
worse rather than better: its signature keeps `_cfg` and `_tmux` unused, so it
has no way to say "this one is pending, attach later". Net effect:
`mx worker spawn-team --file s.json --open` under `default_approve` prints a
successful JSON report, then exits 1 with a misleading error, from a flag the
help page calls "attach to the first created session".

### F4. Spawn-team's preflight does not check the thing its own help promises
`help.rs:611-612`: "Every member is checked before the first tmux session
starts, so ... an unknown harness fails the whole call and starts nothing."
The preflight loop (`team_spawn.rs:105-145`, harness arm at `:132-144`) checks
the harness **by name only** (`cfg.harness(&request.harness).is_none()`) and
never calls `resolve_harness`, which is where the `model_args` rule lives
(`spawn_support.rs:183`). A member with `"model": "opus"` on a harness without
`model_args` passes preflight, gets `spawn`ed, and fails there — after earlier
members have already started sessions. The help page for members
(`help.rs:584-586`) promises exactly the opposite: "refused when the harness
config has no model_args". Fix: reuse `resolve_harness` in the preflight, per
member.

### F5. The streaming knobs are dropped without a word under `default_approve`
`commands/spawn.rs:392-396` replaces the merged budget with
`StreamBudget::default()` when `general.default_approve` is true. The help page
documents the outcome ("the streaming budget is dropped", `help.rs:624-626`) but
the command prints no warning and still returns the report. A caller that passes
`--max-in-flight 2` and gets twelve pending records cannot tell whether the flag
was honoured. Two ways out: warn, or (better) keep the budget and let
`launch_streaming` run once the pending records are approved — the current
behaviour exists only because pending records neither hold a slot nor settle.

### F6. `prune --forget` is a flag with an empty body
`lifecycle.rs:344`. It is documented as a no-op in both the code and the
help page, so this is a knowing wart rather than an accident — but it is still
one of the six flags on a destructive verb, and it is the only one a reader has
to be told does nothing. Dropping it is safe: no help text, test or script
depends on it (`grep -rn 'prune --forget'` finds nothing outside the page).

### F7. `deny --reason` is not machine-readable
The reason is printed and `log::warning`ed (`approve.rs:174-177`) and nowhere
else. `worker::deny`'s own doc comment justifies keeping the record at all with
"why it was refused". A `denied` request therefore has no auditable reason other
than `.mx/mx.log`, which rotates and is not per-project state a tool reads. Either
store it (a `reason`/`note` field on the record) or stop claiming it is the audit
trail.

### F8. `default_approve` is bypassed by the dashboard
`src/dashboard/actions.rs:750-768` builds a `SpawnRequest` with
`pending: false, approve_timeout_secs: 0` (`:766`) unconditionally; it never reads
`cfg.general.default_approve`. So the one human-facing surface that starts
workers by hand is the one surface the approval policy does not cover — while
`spawn`, `spawn-team`, `restart`, `restore`, `approve` and `respawn_record` all
consult or deliberately carry it. Either wire it (a `cfg` field is already in
scope) or document that the operator's own keystroke is its own approval.

### F9. The approval deadline is only enforced on read
`sweep_approvals` is called from exactly one place, `worker/refresh.rs:48`,
inside `refresh_statuses`, and only when a `Config` is passed. The verbs that
reach it are `list`, `status`, `capture`, `wait`, the dashboard loop and the team
settle poll. Nothing sweeps on `spawn`, `kill`, `prune`, `restore` or `approve`:
the deadline is enforced as a side effect of somebody looking at the record, not
on a timer. A pending worker nobody looks at stays `pending` past its deadline
indefinitely — the tests encode this by sleeping and then running
`worker list` (`a_denied_worker_keeps_its_record_and_never_starts`,
`tests/lifecycle.rs:3019-3034`). That is a defensible lazy design for a CLI with
no daemon, but it means the deadline is a documentation claim, not a guarantee;
the help page ("denies a request nobody answers", `help.rs:1018`) overstates it.

### F10. `spawn-team` has no approval controls at all
No `--approve`, no `--no-approve`, no `--approve-timeout`. A team member's
`approve_timeout_secs` is always `0` (`team.rs:294`, `..SpawnRequest::default()`,
then `commands/spawn.rs:386-388` sets only `pending`), so every team member
inherits `general.approve_timeout_secs` and none can override it. Given the
help page already tells callers the team is recorded `pending` under
`default_approve`, the missing `--approve-timeout` is the surprising gap.

---

## 3. Duplicated validation between spawn, restart and spawn-team

The three creation paths re-implement the same seven checks. Concretely:

| Check | `spawn` | `spawn-team` preflight | `restart` preflight |
|---|---|---|---|
| name characters/length | `check_name` via `spawn.rs:63` | `check_name` `team_spawn.rs:111` | `check_name` `restart.rs:170` |
| slug → session name | `spawn.rs:64-65` | `team_spawn.rs:159-162` | `restart.rs:171-172` |
| session charset `[A-Za-z0-9_-]` | `spawn.rs:66-72` | **missing** | `restart.rs:173-179` |
| duplicate record name | `check_spawn_collisions` | inline `team_spawn.rs:186-191` | `check_spawn_collisions` on `others` |
| session already occupied | `check_spawn_collisions` | inline `team_spawn.rs:164-184` | `restart.rs:183-196` (only when the session changed) |
| untracked tmux session | `spawn.rs:81` | `team_spawn.rs:193-199` | `restart.rs:192-196` |
| working dir | `resolve_working_dir` | `resolve_working_dir` + same-dir rule | `restart.rs:66` (`is_dir`) **then** `resolve_working_dir` |
| harness exists | `resolve_harness` | `cfg.harness(..).is_none()` | `restart.rs:72` **then** `resolve_harness` |
| model vs `model_args` | `resolve_harness` | **missing** (F4) | `restart.rs:86` **then** `resolve_harness` |
| nesting depth | `resolve_lineage` | inline `team_spawn.rs:203-218` | `resolve_lineage` in preflight |

Specific consequences:

- **D1 — the session charset rule is duplicated and one copy is missing.**
  `worker/spawn.rs:66-72` and `restart.rs:173-179` contain the identical check,
  character for character. `spawn_team` builds the same session names at
  `team_spawn.rs:159-162` for its collision pass but never validates them, so an
  invalid `session` in config **can** be caught per member after the batch has
  started — the exact failure mode the batch preflight exists to prevent.
- **D2 — restart validates twice, in two orders.** `restart_with`
  (`restart.rs:66-90`) checks dir → harness → `model_args` with three hand-written
  messages, then `preflight_restart_launch` (`restart.rs:198-199`) calls
  `resolve_working_dir` and `resolve_harness` over the same candidate again.
  The first copy is what produces the messages a user sees; the second can only
  fire on a TOCTOU window. Two copies of one rule, and the copy that decides the
  wording is not the shared one.
- **D3 — `resolve_lineage` vs the inline depth loop.** `spawn_support.rs:196-211`
  and `team_spawn.rs:203-218` compute the same `depth_in + 1` against
  `max_depth` with different wording ("worker nesting limit reached" vs "worker
  `x`: nesting limit reached"). Any change to the depth rule (e.g. counting the
  orchestrator) has to land in both.
- **D4 — `check_spawn_collisions` is used by two of three paths.** spawn and
  restart call it (`spawn.rs:74`, `restart.rs:191`); `spawn-team`
  re-implements both halves inline (`team_spawn.rs:165-199`) so it can number
  the offending member. That is a legitimate reason to duplicate, but it
  is not a *documented* one, and the two implementations have already drifted:
  `check_spawn_collisions` reports `session X is already used by Y`, the team
  path reports `worker N (NAME) maps to session X, already used by Y`.
- **D5 — empty task is legal and illegal in the same release.** `spawn` accepts
  an empty task (interactive harness, `help.rs:510-511`); `spawn-team` refuses it
  (`team_spawn.rs:122-131`) with "a team member with nothing to do cannot report
  anything back". The team help page says only that each member needs a name and
  a task — it never says an empty one is a hard error, and a caller moving a
  working interactive spec into a team hits an undocumented refusal.
- **D6 — dir equality is spelling-sensitive.** `team_spawn.rs:147-155` compares
  member `dir`s against the already-canonicalised team dir, so `/p` and `/p/`
  are "different directories" and the error is "every member of a team must run
  in the same directory". The rule is right; the comparison happens before each
  member's own canonicalisation.

---

## 4. Table/page drift found in passing

- `worker deny` is declared `takes_free_text: false` (`surface.rs:474-485`) but
  accepts a positional reason. Because the row says no free text, the
  post-command strip (`globals.rs:strip_if_safe`) applies, so
  `mx worker deny NAME --root /x` silently moves the project root and drops the
  reason instead of refusing it. `--reason` is the only safe spelling.
- No verb here accepts the `--flag=value` form (`ArgCursor` matches tokens
  exactly, and restart/prune/kill match raw strings), while the global options
  accept it (`globals.rs:57-74`). `mx worker spawn --name=x` is an unknown-option
  error.
- `restart --model` has no `-m`, `spawn --model` does; `kill` and `prune` have
  no short forms at all. Not wrong, just unsystematic.
- `--open` and `--no-approve` have **zero** test coverage
  (`grep -rn '"--open"' tests/` → nothing). Given F2, `--open` on spawn-team is
  also the flag with the worst failure mode of the set.

---

## 5. Suggested follow-ups (ordered, smallest first)

1. Hash the approval sidecar name (`file_stem`) and reject `..` in
   `check_name` — the only defect here with a security impact (F1).
2. Refuse or warn on `--approve-timeout` with a non-pending spawn (F2).
3. Guard `spawn-team --open` on a pending first member, matching `spawn` (F3).
4. Call `resolve_harness` per member in the team preflight (F4, D1).
5. Extract `check_session_name(cfg, name) -> (slug, session)` used by all three
   paths, so the charset rule stops being duplicated (D1).
6. Print a warning when the streaming budget is dropped under
   `default_approve` (F5).
7. Delete `prune --forget` (F6) or teach it something (`--forget` is the only
   flag on the verb whose absence changes nothing).
8. Decide `deny --reason`: store it or soften the doc comment (F7).
9. Wire `default_approve` into the dashboard spawn, or document the exception
   (F8).
10. Add `spawn-team --approve-timeout` and `--no-approve` (F10).

---

## 6. What this audit did not verify

- No command was run against a real or fake tmux server. F1 was observed
  end-to-end (pending spawns never reach tmux); F3, F4, F5 and F9 are read off
  the control flow, not observed. F3 in particular is worth a one-line
  integration test — the `default_approve` fixture already exists in
  `tests/team.rs:563-580`.
- `--open`'s actual attach behaviour (`tmux switch-client` vs `attach`) was not
  exercised; only the pending/no-session branch was traced.
- Harness families were classified from `src/harness/builtins/*.rs`: omp/freepi/
  freebuff resume, claude/codex/opencode do not. A user config that sets
  `resume_args` on claude moves that harness into the "`--fresh` matters" group.
