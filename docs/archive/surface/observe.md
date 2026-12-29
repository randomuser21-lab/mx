<!-- Audit snapshot, read-only. Source: target/scratch/surface-audit/observe.md,
     written by a worker at commit a999fb6. Line numbers drift; findings stand. -->

# Surface audit — observing workers

Verbs: `worker list`, `worker children`, `worker status`, `worker wait`,
`worker capture`, `worker open`.

Review only; no source was edited. Every verdict was checked by reading the
parser (`src/commands/list.rs`, `status.rs`, `capture.rs`, `lifecycle.rs`), the
body (`src/worker/wait.rs`, `src/worker/tree.rs`, `src/tmux/capture.rs`,
`src/registry/*`), the table (`src/cli/surface.rs`), the pages (`src/help.rs`),
`docs/agent-tools.md`, the brief renderer (`src/config/instructions.rs`,
`surface.rs:1088-1110`) and the tests that pin them.

Behavioural claims marked **(run)** were checked against
`./target/debug/mx` in this project on the live `surface-audit` team; everything
else is read off the code. No tmux session was created, attached to, or
disturbed (only `capture`, `list`, `status`, `children`, `wait --timeout 1`).

Legend: **live** = parsed and consumed on every path; **conditional** = live
only under a scope/mode; **approximate** = the flag does something, but not what
its name and page promise; **redundant** = the flag's whole effect is reachable
another way; **undocumented-in-index** = on the page but missing from the
`mx worker --help` index rendered from `surface.usage`.

---

## 1. Flag inventory — every spelling of all six verbs

11 options across 16 spellings. Two of the six verbs (`status`, `open`) have
**no** flags at all, and neither has `--json`.

### `worker list` (`surface.rs:138-154`, page `help.rs:646`)

| Flag | Set by | Read where | Verdict |
|---|---|---|---|
| `--json` | `list.rs:23` | `registry::to_json_line` streamed as one array (`list.rs:48-60`) | **live** — the only machine-readable team view, and the one the brief advertises (`instructions.rs:110`) |
| `--objective NAME`, `-O` | `list.rs:24-27` | `objective::slug` + `retain` (`list.rs:38-39`) | **live** — and the only filter the verb has (see F2) |

Short form is absent from the index line (`surface.rs:150` says
`[--objective NAME]`), present on the page: **undocumented-in-index**.

### `worker children` (`surface.rs:155-166`, page `help.rs:665`)

| Flag | Set by | Read where | Verdict |
|---|---|---|---|
| `--json` | `list.rs:104` | same record shape as `list --json` (`list.rs:215-224`), so the two are interchangeable | **live** — no production consumer (the dashboard builds its own tree); humans and scripts only |
| `--depth N`, `-D` | `list.rs:107-121` | `worker::subtree_from(&all, &parent, depth)`; `0` refused (`list.rs:115`) | **live** — but depth only widens a *flat* print (`NAME STATUS SESSION`, `list.rs:230-238`), so `--depth 2` loses the generation each row belongs to; there is no depth column |

Short form absent from the index (`surface.rs:165`): **undocumented-in-index**.

### `worker status` (`surface.rs:329-352`, page `help.rs:807`)

| Flag | Set by | Read where | Verdict |
|---|---|---|---|
| *(none)* | — | any option-looking token is refused by name (`status.rs:95-105`) | **no flags** — read mode + write mode are chosen by positional arity, not options |

### `worker wait` (`surface.rs:379-400`, page `help.rs:900`)

| Flag | Set by | Read where | Verdict |
|---|---|---|---|
| `--objective NAME`, `-O` | `lifecycle.rs:114-120` | `WaitRequest.objective` → `objective::slug`, re-resolved every tick (`wait.rs:87-92`) | **live** |
| `--parent NAME` | `lifecycle.rs:122-129` | `WaitRequest.parent`; `""` selects the root workers (`wait.rs:93-108`) | **live** — but it selects *direct* children only, exactly like `prune --parent`, and a deep subtree needs one wait per level |
| `--idle` | `lifecycle.rs:130-133` | `idle_settle = Some(true)` → six-second quiet rule (`wait.rs:35-36`, `health.rs:18`) | **conditional** — a no-op on an unscoped wait (the default is already on, `lifecycle.rs:156`); it only re-enables the rule on a scoped wait, which the page advises against. No documented workflow uses it; the tests are its only executable consumer (see §2.2) |
| `--no-idle` | `lifecycle.rs:134-137` | `idle_settle = Some(false)` | **conditional** — explicitly forbids what a named/objective/parent scope already forbids by default; only reachable difference is `--parent`/`--objective` + `--idle` + `--no-idle`, where the **last spelling wins silently** (run: `--idle --no-idle` is accepted) |
| `--timeout SECS`, `-t` | `lifecycle.rs:107-112` | `WaitRequest.timeout_secs` → `clamp(1, 120)` (`wait.rs:82`) | **live but capped** — 600 is silently 120, and `0` is silently 1, so "no timeout" is inexpressible. See F1 |

Both short forms are absent from the index line (`surface.rs:398-399`).

### `worker capture` (`surface.rs:254-268`, page `help.rs:705`)

| Flag | Set by | Read where | Verdict |
|---|---|---|---|
| `--lines N`, `-n` | `capture.rs:32-37` | passed to `Tmux::capture` → `format!("-{}", lines.max(1))` as `capture-pane -S` (`tmux/capture.rs:21`) | **approximate** — this is the *scrollback offset*, not a line cap: output is `N` + the visible viewport, and the alternate-screen probe (`tmux/capture.rs:32`) takes **no** `-S` at all, so a TUI worker ignores `--lines` entirely. Run: `--lines 3` printed 6 lines, `--lines 0` printed 26. Page says "limits how much scrollback is read", which is defensible; the flag name is not |
| `--json` | `capture.rs:29-31` | hand-built object `{name,session,status,output}` (`capture.rs:91-101`) | **live** — and the only flag that makes capture *refresh the record* first (`capture.rs:63-74`); plain capture is deliberately read-only. Note the shape is **not** the `list --json` record: no parent/depth/health/idle, so no parser is shared |

Short form absent from the index (`surface.rs:264`): **undocumented-in-index**.

### `worker open` (`surface.rs:226-238`, page `help.rs:682`)

| Flag | Set by | Read where | Verdict |
|---|---|---|---|
| *(none)* | — | `cmd_open` takes exactly one positional (`lifecycle.rs:40-49`) | **no flags** — and no way to ask "which session would you attach to" (`--print`/`--dry-run`), so it is unusable from a non-tty caller. See F4 |

---

## 2. The four questions

### 2.1 Overlaps

**`status` vs `list` — status reads a strict subset of one `list --json` record,
and writes what `submit-result` already writes.**

- Read: `status NAME` prints `name status (age) harness [+ health]`
  (`status.rs:55-75`). Every field is in the `list --json` record
  (`parent`, `depth`, `objective`, `health`, `idle`, `last_output_secs` all
  included), so the read half is `list --json | select(name=="X")` with a
  prettier printer. Plain `list` and `children` print **no** health at all, so
  `status` is nevertheless the only *human* single-worker read that shows it —
  that is the one thing keeping it alive (F3).
- Write: `status NAME STATE` (`status.rs:141-168`) is the plain state write;
  `submit-result` is the same write plus an outbox line. The page has to explain
  the split ("This sets a status and nothing else"). Two verbs, one field.
- Cost rationale is real: `status` refreshes **one** record (`status.rs:36-49`),
  `list` refreshes the whole registry. That is the only non-cosmetic difference.

**`children` vs `list --json` — children is a filter plus a scope check.**

- Same records (page says so: "the same records as `mx worker list --json`"),
  same refresh, same serializer. Value added is (a) defaulting the parent to the
  calling worker (`list.rs:140-150`) and (b) the subtree read restriction
  (`list.rs:161-198`) — which `list`, `capture`, `open` and `status` do **not**
  apply at all (F6).
- No new data, and the plain output is a strict subset of the plain `list`
  columns minus task/age.

**`capture` vs `open` — different mechanisms, overlapping purpose, and only one
of them is usable by an agent.**

- `capture` is a one-shot `capture-pane` snapshot of the **active pane**
  (`tmux/capture.rs:7-9`); it works on a finished worker thanks to
  remain-on-exit (`help.rs:711-713`). `open` is `switch-client`/`attach`
  (`lifecycle.rs:507-513`) and requires a live session and a terminal.
- They do not duplicate code or output. They overlap only in "let me see what
  this worker is doing". `capture` is what an agent uses; `open` is what a human
  at a tty uses, and the dashboard's Enter key is the third spelling of the same
  intent (`tui/keys.rs:189`).
- `capture --json` overlaps `status` read on the `status` field (both call
  `status_label`), so `capture --json` is also a one-worker status read with
  output attached.

**Alias overlap** (one verb, many spellings): `list`/`ls`; `capture`/`tail`/`read`;
`open`/`attach`/`go`; `status`; `wait`. The top-level alias paragraph of
`mx --help` names `mx tail` and `mx go` (parenthesised = hidden), while
`mx worker read`/`mx read` are hidden even there (`surface.rs:257-258`) and
appear on no page or index. Four spellings for two verbs is a rename waiting to
happen, not a feature.

### 2.2 Which flags exist only for tests

Strictly: **none.** Every flag above appears on its page (pinned by
`help.rs:1973-1999` `every_parsed_flag_is_on_its_page`), in the surface table and
in `docs/agent-tools.md`. There is no `--test`, no undocumented back door.

In practice, though, the test suite is the only executable consumer of some of
them:

| Flag | Test references | Production caller outside the parser | Documented workflow |
|---|---|---|---|
| `--idle` | 2 (`tests/lifecycle.rs:2031`, `tests/team.rs:265`) | none | page only; no example uses it |
| `--no-idle` | 1 (`tests/feedback.rs:287`, as a string) | none | page only |
| `children --depth` | 7 | none | `docs/agent-tools.md:163` |
| `children --json` | 8 | none (the dashboard reads the registry directly, never shells out) | `docs/agent-tools.md:163` |
| `capture --json` | **0** | none | page only |

Three related facts worth recording:

- **The short forms are entirely untested.** `grep` finds no test using `-O`,
  `-D` or `-n` (`-t` appears only inside fake-tmux scripts as tmux's own flag).
  They do work (run: `list -O`, `children -D 2`, `capture -n 2`, `wait -O … -t 1`
  all behaved), but nothing in `tests/` would notice if one stopped.
- **`capture --json` has no test at all** (`grep -rn '"--json"' tests/ | grep capture`
  finds nothing). It is the one hand-built JSON object in the slice
  (`capture.rs:91-101`), so the shape that was added to keep `capture` and
  `status` in agreement with `list --json` is the one nobody pins.
- **No flag here is a no-op**, unlike `prune --forget` or `spawn --approve-timeout`
  in the spawn/destroy slice. The weakest are `--idle` and `--no-idle`, both of
  which only exist to override a default the page recommends keeping.

### 2.3 Does `wait` need all of `--objective` / `--parent` / `--timeout`?

**No. All three are optional, and none is required in any combination.**
`wait` has no required option at all — the only thing it refuses is a scope that
matches nothing or a name that never appears.

| Invocation | Scope | Idle rule | Notes |
|---|---|---|---|
| `wait` | every worker in the project | **on** | the only scoped-by-nothing case; the default that `--idle` duplicates |
| `wait A B` | those names | **off** | names are validated with a 2 s grace (`UNKNOWN_NAME_GRACE`, `health.rs:34`), then `unknown worker` |
| `wait --objective X` | slug match, re-resolved each tick | off | `-O X` and `X with spaces` both slugify (`list.rs:38` uses the same slug, so list and wait agree) |
| `wait --parent A` | **direct** children of A | off | `--parent ""` = root workers |
| `wait --objective X --parent A` | **intersection** (both selectors AND, `wait.rs:99-108`) | off | legal; also ANDs with any names given |
| `wait … --timeout N` | — | — | optional, default 45, clamped to `1..=120` |

Two asymmetries against its nearest sibling, `broadcast` (`surface.rs:315-327`):

1. `broadcast` **requires** one of `--objective`/`--parent` and errors without
   it (`channel.rs:443-450`); given **both**, it silently lets `--objective`
   win and drops `--parent` (`channel.rs:443-446`, documented at
   `help.rs:789-791`). `wait` given both **intersects** them
   (`wait.rs:99-108`) and never refuses a combination. Same two flag names,
   three different policies (`wait`: optional + AND; `broadcast`: required
   exactly-one + first-wins; `prune`: `--parent` only). Nothing warns on
   `broadcast --objective X --parent Y`: the second scope is just gone.
2. `broadcast` scopes to *live* workers and drops the caller chain
   (`help.rs:788-800`); `wait` also watches finished workers (it must, to report
   them) — so `--objective` means "live members" in one verb and "every member"
   in the other.

### 2.4 Is anything missing that forces the dashboard?

Yes — the CLI cannot reproduce four things the TUI does, and one of them is
load-bearing for an orchestrator.

| Dashboard capability | CLI equivalent | Gap |
|---|---|---|
| Tree with depth guides, nesting, `g`/`G`/`j`/`k` (`tui/keys.rs:169-184`, `tui/paint/rows.rs:235-301`) | none | `children` is flat and one parent at a time; plain `list` has no parent/depth column. A nested team's shape is only visible in `list --json` + manual grouping, or `children` per parent. **Missing** |
| Live pane preview, auto-refreshed (`dashboard/refresh.rs`) | `capture` (one shot) or `watch mx worker capture` | no `--follow`/`--watch`. The only "keep watching" primitive is `wait --idle`, which reports status, not content. **Missing** for a human; an agent can loop capture, badly |
| `/` filter over name, harness, status and task text (`tui/keys.rs:165`, `tui/filter.rs:26`) | `list --objective` only | no `--name`, `--status`, `--health` or `--grep`; no `--parent` on `list` either. **Missing** |
| Unread/inbox marker per worker and objective counts in the title (`tui/paint/rows.rs:146-154`) | `has_outbox` in `list --json`; `inbox` per worker | no unread count or `--unread` filter anywhere. **Missing** |
| `L` log overlay | `mx log` | parity |
| `n` spawn form, `r` restart, `x` kill, `X` delete, `d`/`P` status | `spawn`, `restart`, `kill`, `prune`, `status` | parity (CLI is richer) |
| — | — | **the reverse gap:** the dashboard cannot `approve`/`deny` a pending worker (`grep approve src/dashboard/` finds only `approve_timeout_secs: 0` at `actions.rs:767`), so a team started under `default_approve` must be approved from the shell |

So the honest statement is: the dashboard is required for *watching* a
tree-shaped team (structure + live panes + filter), and the shell is required
for *approval* and for anything machine-readable. `wait` has no `--json` by
deliberate decision (`lifecycle.rs:171-190`), which is the sharpest single
missing piece: the one verb whose whole job is a *verdict* speaks only prose,
while `list`, `children` and `capture` all have `--json`.

---

## 3. Findings, highest value first

### F1. The brief hands every orchestrator a `wait` example that is silently clamped
`surface.rs:396` is the example rendered into `brief_lines()` (`surface.rs:1106`)
and therefore into the brief, `ORCHESTRATOR.md` and `mx orchestrator-prompt`:

```
mx worker wait --objective de-risk --timeout 600   wait until the workers finish
```

`wait.rs:82` clamps to `1..=120` (page at `help.rs:910-911`,
`docs/agent-tools.md:214-215`). Run: `mx orchestrator-prompt` line 22 prints that
example verbatim, and `--timeout 600` cannot wait 600 s. Every orchestrator
readme the tool ships teaches a value the tool ignores. Fix: example
`--timeout 110`, or drop the clamp (and keep a documented maximum). The page
itself is correct — only the example and everything rendered from it are wrong.

### F2. A filter that matches nothing prints "No workers yet"
`list.rs:62-63`: `if workers.is_empty() { println!("No workers yet. Start one with
\`mx spawn …\`") }`. That branch is reached after the `--objective` retain
(`list.rs:38-39`), so run: `mx worker list --objective nope` on a project with
five live workers says *"No workers yet."* — actively false, and it points at
`spawn` instead of at the typo. `wait` gets this right (`no worker matches
objective \`nope\``); `list` should distinguish "empty project" from "empty
selection" (or echo the filter).

### F3. `status` read is redundant with `list --json`, and its write half is redundant with `submit-result`
`status.rs:55-75` vs the `list --json` record; `status.rs:141-168` vs
`submit-result`'s status write. What keeps the verb honest is that it is the
only one-record refresh and the only human read that shows health without
`--json` — but that is a function, not a verb: `list --json --name NAME` would
cover it. Either narrow `status` to "write + the one-line health read" and say
so, or give `list` a `--name` and let `status` be write-only. The current state
costs a verb, an arity-based mode switch and a documented name shadowing
("a worker literally named `done` cannot be read", `help.rs:836-838`).

### F4. `worker open` cannot be used by the caller most likely to want it, and does not say so
`cmd_open` → `enter_agent` → `enter_session` → `switch_client`/`attach`
(`lifecycle.rs:494-513`). An agent harness has no client to attach; the failure
is tmux's, not mx's, and the page (`help.rs:682-688`) mentions neither the tty
requirement nor the finished-worker case (`session … is gone (start it again
with mx worker restart …)` — which for a `done` worker is itself refused,
`restart.rs:60-76`). Add a `--print`/`--json` form that emits `session` +
`socket` (already on the record and in `list --json`) so the verb is scriptable,
or state plainly that it is interactive-only. `open` is also the only verb in
this slice with no `--json` and no output at all on success.

### F5. Four different table shapes for the same workers
`list` prints `NAME HARNESS STATUS AGE TASK`; `children` prints
`NAME STATUS SESSION`; `status` prints one prose line; `capture --json` prints
`{name,session,status,output}`; `list --json`/`children --json` print the full
record. None of the plain forms is a prefix of another, so a script that wants
"name + parent + health + session" must use `--json`, and a human that wants
"health for all of them" has no column at all. Cheapest improvement: one shared
row renderer plus `--columns` (or at least add `PARENT`/`HEALTH` to `list` and
`-O objective` to `children`).

### F6. The subtree read restriction is applied to one verb out of six
`children` refuses a parent outside the caller's subtree with the readable list
(`list.rs:161-198`); `inbox --all` and the channel reads do the same
(`channel.rs:38-56`, `commands/mod.rs`). But `find_agent` (`lifecycle.rs:463-492`)
has no caller scope, so run: from inside the `observe` worker,
`mx worker list --json` shows the orchestrator and all four siblings, `mx worker
capture <sibling>` reads any pane, `mx worker status <sibling>` reads/writes any
record, and `mx worker open <sibling>` would hijack the client. `wait` is
likewise unscoped (`wait.rs:99-108` has no caller filter). Either the boundary is
real (then list/capture/status/wait need it) or it is not (then `children` should
stop pretending). Today the answer depends on which verb you happen to use.

### F7. `--lines` promises a cap it does not implement
`tmux/capture.rs:21` turns `--lines N` into `capture-pane -S -N` (a scrollback
offset), the output is `N + viewport`, and the alternate-screen probe
(`tmux/capture.rs:32`) ignores the flag. Run: `--lines 3` → 6 lines, `--lines 0`
→ 26 lines. For a TUI harness (every harness mx ships) `--lines` therefore
changes almost nothing. Either rename it (`--scrollback`) and document "plus the
visible screen", or truncate the result to `N` in `capture.rs:84-89` where the
edge trimming already happens. The page (`help.rs:710`) is careful ("how much
scrollback is read"); the flag name is what misleads.

### F8. The index the `--help` reader sees hides every short form of this slice
`surface.usage` rows: `list` omits `-O` (`surface.rs:150`), `children` omits `-D`
(`:165`), `wait` omits `-O` and `-t` (`:398-399`), `capture` omits `-n`
(`:264`). The pages have them, and the guard at `help.rs:1973` only checks pages. Since the
index is the "read this before working around a missing feature" surface the
brief points at (`instructions.rs:118-120`), the short forms are effectively
invisible until someone opens the full page — and untested (§2.2).

---

## 4. Table/page/test drift found in passing

- `worker open` and `worker status` are the only two verbs in this slice with an
  empty `flags` array; both are also the ones whose behaviour depends on a tty
  or on `MX_AGENT`/`MX_WORKER`, so the table cannot express their requirements.
  `status`'s `fixed_positionals: 0` understates the arity (0, 1 or 2
  positionals with different meanings) — harmless today because
  `takes_free_text: false`, but it is why the post-command `--root` strip applies
  to a verb whose positional may be a status word.
- No verb here accepts `--flag=value` (`ArgCursor` matches whole tokens,
  `status.rs:96-105`, `capture.rs:30-41`); the globals do (`globals.rs:57-74`).
  `mx worker capture --lines=40 NAME` is an unknown-option error.
- `wait` re-reads `Config` on every call to decide whether to sweep approvals
  (`wait.rs:160`), and `list`/`children`/`status`/`capture --json` pass the
  config they were given. A plain `capture` deliberately does not refresh
  (`capture.rs:63-74`) — so the one verb an agent loops for content is also the
  one that keeps a stale record, by design.
- `capture --json`'s `status` is `status_label()` (idle → `waiting`,
  `capture.rs:98`), while `status` prints `status_label()` too
  (`status.rs:58`) — consistent; `list --json` prints the raw `status` field, so
  `list --json` and `capture --json` disagree on an idle worker. Read both
  files: `list.rs:74-78` adds `(idle)` only in the *plain* output, while the
  JSON carries `idle: true` beside `status: "running"`.
- `wait` accepts worker names that start with `-` only when a record carries the
  name (`named_in`, `lifecycle.rs:138-143`); `list`/`capture`/`children` have the
  same rule. Consistent, and worth keeping.
- `mx worker children` with no name outside a worker is an error ("needs
  MX_AGENT or MX_WORKER", `list.rs:145-150`) even though `mx worker list` works
  from the same shell — the error is correct for the default, but the two verbs
  read as a pair and only one of them is usable bare from a human shell.

---

## 5. Suggested follow-ups (ordered, smallest first)

1. Fix the brief example: `--timeout 600` → a value inside `1..=120` (F1), and
   add a test that `brief_lines()` examples parse (`every_example_names_a_known_verb`
   at `surface.rs:1343` checks the verb, not the flag values).
2. Split the empty states in `list` ("No workers yet" vs "No worker matches
   `--objective X`") (F2).
3. Add the short forms to `surface.usage` and extend the page guard to the index
   (F8).
4. Make `--lines` a real cap, or rename it (F7).
5. Give `wait` a `--json` verdict (`{finished,pending,errors,pending_approval,
   disappeared,timed_out}`), which the structured `WaitOutcome` already carries
   (`wait.rs:73-77`) and only `lifecycle.rs:171-190` turns back into prose (F4/§2.4).
6. Decide the read boundary once: add a caller scope to `find_agent` and to
   `list`/`wait`, or drop it from `children` (F6).
7. `open --print`/`--json` (session + socket) so a non-tty caller can attach
   through its own tmux (F4).
8. Fold `status` read into `list --name` and keep `status` as the write path
   (F3), or document the split as deliberate.
9. Unify the listing shapes behind one row renderer (F5).

---

## 6. What this audit did not verify

- No tmux session was attached to (`worker open` was read, never run) and no
  worker was spawned, killed or restarted; `capture`/`wait`/`list`/`status` were
  run read-only against live workers.
- The `--timeout` clamp was established from `wait.rs:82`, not by waiting 600 s;
  the deadline behaviour under `--idle` (`wait.rs:306-390`) was not exercised.
- Health classification (`stalled`/`error`) and its effect on `wait`'s `errors:`
  bucket were not exercised — `tests/team.rs:484` and `tests/lifecycle.rs:1505`
  cover them.
- Whether `capture` can read a *non-active* pane of a multi-pane session was not
  tested; `Tmux::capture_pane` exists (`tmux/capture.rs:16`) but only the pane
  lock in `send_as` uses it, so `worker capture` cannot address `%N`.
- The dashboard gaps in §2.4 were read from `tui/keys.rs`, `tui/filter.rs` and
  `tui/paint/rows.rs`; the TUI itself was not launched.
