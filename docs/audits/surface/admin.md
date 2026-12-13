<!-- Audit snapshot, read-only. Source: target/scratch/surface-audit/admin.md,
     written by a worker at commit a999fb6. Line numbers drift; findings stand. -->

# Surface audit — the remaining verbs: objective, feedback, lock, orchestrator-*

Verbs in scope: `objective list|show|write|rm`,
`feedback report|list|prune|path`,
`lock acquire|status|release`,
`orchestrator-prompt`, `orchestrator-skill [--checklist]`.

Review only; no source was edited. Verdicts come from reading the parser
(`src/commands/{objective,feedback,lock}.rs`), the bodies (`src/objective.rs`,
`src/feedback/`, `src/lock/`, `src/skill.rs`), the table (`src/cli/surface.rs`),
the pages (`src/help.rs`), the two agent-facing documents
(`docs/agent-tools.md`, `.opencode/skills/orchestrator-supervision/**`) and the
tests that pin them. Where "in practice" is claimed, it is backed by this
machine's own state (`~/.local/share/mx/feedback.jsonl`, `~/.mx/projects/*/locks`,
`~/.mx/projects/*/mx.log`), and the handful of probe runs named in §8.

Legend: **live** = parsed and consumed on the path that matters;
**conditional** = live only under a documented mode; **gated** = refused for a
caller mx recognises as a worker; **undiscoverable** = implemented and tested
but absent from every surface an agent actually reads; **dead weight** =
undiscoverable *and* with no use on record.

---

## 1. Is it used in practice? (evidence, not impression)

### feedback — used, but by exactly one caller, not the one it is designed for

`~/.local/share/mx/feedback.jsonl` holds **10 reports**:

| ts | worker | parent | harness | text |
|---|---|---|---|---|
| 2026-12-06 ×8 | `""` | `""` | `""` | real harness/MCP/`submit-result` defects |
| 2026-12-13 ×2 | `""` | `audit-cli` | `""` | `f`, `m` (junk) |

Every field the design leans on for triage is empty: no worker name, no parent,
no harness. The box's stated purpose (help page: "reports from every project …
a worker may report, never read") assumes workers file reports; **all ten were
filed by an orchestrator-shaped caller**. Two of them are single letters, which
is what the box looks like when nothing prunes it.

The gate works: as a worker, `mx feedback list` and `mx feedback prune` both
refused (run from this audit session, which carries `MX_WORKER`), and the same
commands succeed with those variables stripped — see F7.

### lock — zero use on record, and the one real invocation was a failed `--help`

Before I probed it, this machine had **no `slot-*.lock` anywhere** under
`~/.mx`: `src/lock` writes `…/locks/NAME/slot-N.lock`, and the only `locks/`
directories were one empty `probe/` left by a test root and the unrelated
internal `~/.mx/locks/mcpconfig-*.lock` (config sidecars, not `mx lock`).

Every project log under `~/.mx/projects/*/mx.log` contains exactly **one**
`mx lock` invocation:

```
2026-12-12T21:13:19Z cmd=lock acquire build --help
  error cli unknown lock option `--help`
```

i.e. the only recorded attempt to use `mx lock` was a help read, on build
`0.1.0+691`, and that build answered with an error. The current
build answers `mx lock acquire --help` with the lock page (verified), so the
bug is fixed — but the usage record stands: nobody has ever taken a token.

### objective — used, and used the way the playbook says

Six objective documents exist under `~/.mx/projects/unharnessed-…/objectives/`
plus one under this repo's project store. `mx objective write` is the verb the
playbook names twice. `rm`, `show` and `list` have no use on record.

### orchestrator-* — the prompt and the skill are both reachable, neither is cited

`mx orchestrator-skill` is the document the playbook itself, the prompt, the
help page for `mx init`, `docs/agent-tools.md` and the `<!-- mx:begin -->`
project block all point at. `mx orchestrator-prompt` is pointed at by nothing
except `mx --help` and `mx init`'s output line; it is the same function
`mx init` uses to write `ORCHESTRATOR.md`, so it is not orphaned, just
second-hand.

---

## 2. Where each group is discoverable

Nine surfaces matter; a verb that is on none of the agent-facing ones is
invisible no matter how well it is tested.

| Surface | objective | feedback | lock | orchestrator-prompt | orchestrator-skill |
|---|---|---|---|---|---|
| `mx help` / `mx --help` index | `list\|show\|write\|rm` on one line, `write` again on the next | all four, one line each | all three, one line each | yes | yes |
| `mx <group> --help` page | all four | all four | all three | — | — |
| `mx help <group> <verb> --help` | group page | group page | group page | own page | own page |
| `mx orchestrator-prompt` (41 lines) | no | no | no | — | yes (as the pointer) |
| `mx orchestrator-skill` playbook (102 lines) | `write` only (§33, §79) | `report` only (§74, §84) | **no** | no | itself |
| `--checklist` (87 lines) | `write` (§21, §84) | `report` (§76) | **no** | no | no |
| `docs/agent-tools.md` (human doc) | all four (444–447, 590–601) | all four (457–476) | **no** | **no** | yes |
| `<!-- mx:begin -->` project block (`src/config/instructions.rs`) | no | no | no | no | yes (1 line) |
| worker brief (`src/config/brief.rs`) | only the shared objective text, no verb | **no** | no | no | **no** (`mx --help` only) |

Two asymmetries fall out: `mx lock` is on **every** human/CLI surface and on
**no** agent surface, and `mx feedback report` is the reverse — named by the
playbook but never by the brief or the project block, so the one caller that
*would* benefit from it (a worker in a broken harness) has no pointer.

---

## 3. Flag inventory — every verb and flag

23 flags across 13 verbs (40 spellings once aliases are counted).
`src/cli/surface.rs` rows and the parsers agree on every flag below (checked
line by line); the verdicts are about value, not existence.

### `objective` (626 lines: `src/objective.rs` 382 + `src/commands/objective.rs` 244)

| Flag / spelling | Read where | Verdict |
|---|---|---|
| `objective list` | `commands/objective.rs:21` | **live** — table + worker counts, plus an orphan section (`:69`) for slugs a worker carries with no document |
| `--json` (list) | same, `write_json_array` | **live** — `{"objective","workers","path"}`, pinned |
| `ls`, `objectives list/ls` | `surface.rs:490–492` | **live** aliases, hidden from the index on purpose |
| `objective show` | `:103` | **live**, strict one name, empty document answers "the document is empty" at exit 0 |
| `cat`, `objectives show/cat` | hidden aliases | **live** |
| `objective write NAME [TEXT…]` | `:143` | **live** — the verb the playbook tells the orchestrator to run |
| `--stdin` | `:152` | **live** — ignores TEXT words, refuses empty text |
| `--force`, `-f` | `:153` | **live** — the only way to replace an existing document; the refusal names both the slug and the path |
| `--root` / `-C` / `--socket` **inside the text** | `:159–170` | **live, deliberately** — treated as payload so a goal quoting a flag is storable. Unusual but correct; not discoverable from the page |
| `objective rm` | `commands/objective.rs:212` → `objective::remove` | **live but ungated** — see F3 |
| `remove`, `delete`, `objectives rm/remove/delete` | hidden aliases | **live** |
| (no flags on `rm` / `show`) | — | correct: both are strict, surplus words are refused before anything is removed |

### `feedback` (779 lines: `src/feedback/` 468 + `src/commands/feedback.rs` 311)

| Flag | Read where | Verdict |
|---|---|---|
| `feedback report` | `commands/feedback.rs:45` | **live**, **not gated** — the design decision that a broken worker can always speak |
| `--feedback TEXT` | `:52` | **live**, required unless `--stdin`, empty refused |
| `--message TEXT` | `:52` | **live** alias of the same field, documented on the page |
| `--context TEXT` | `:59` | **live**, optional, opaque (option-looking values stay payload — `tests/cli-parsing.rs`) |
| `--stdin` | `:64` | **live**, exclusive with `--feedback`/`--message` (explicit error before stdin is read) |
| `submit`, `feedbacks report/submit` | `surface.rs:547` | **live** aliases; unlike `objective`, these are *not* hidden — the page documents `submit` |
| `feedback list` | `:106` | **live**, **gated** |
| `--json` (list) | `:112` | **live** — array of the stored lines, not a re-render |
| `--limit N` | `:115` | **live** — last N, `0` refused |
| `feedback prune` | `cmd_feedback_prune` (`:207`) | **live**, **gated** |
| `--before DATE` | `:215` | **live** — `YYYY-MM-DD` = midnight UTC or RFC 3339; shared parser with the Prime roster |
| `--worker NAME` | `:224` | **live but a trap** — matches `Entry.worker`, which is `""` for every report on this machine; `--worker ""` therefore drops **all 10** (see F2) |
| `--dry-run` | `:231` | **live** — prints the drop set and writes nothing |
| `--json` (prune) | `:234` | **live** — `{"kept","dropped","path"}` |
| `feedback path` | `:169` | **live**, **gated**, strict tail |

### `lock` (1191 lines: `src/lock/` 910 + `src/commands/lock.rs` 244)

| Flag | Read where | Verdict |
|---|---|---|
| `lock acquire NAME` | `commands/lock.rs:27` | **undiscoverable** — works, tested (`tests/lock.rs`, 60 assertions), cited by nothing |
| `--slots N` | `:58` | **live**; grows capacity, never shrinks (`a_later_acquire_grows_the_reported_capacity`) |
| `--ttl D` | `:73` | **live** — the only way a wedged-but-alive holder yields; ignored with `-- CMD` (documented) |
| `--wait D` | `:67` | **live** — gives up instead of queueing forever |
| `--owner NAME` | `:79` | **live, but reads only `$MX_WORKER`** → defaults to `cli` where feedback prefers `$MX_AGENT` first (`feedback::new`). Two identity conventions in one slice |
| `--json` | `:82` | **live but redundant** — the token is printed as JSON on **stderr unconditionally** (`:121`) and again on stdout when there is no `-- CMD`, so `--json` changes nothing an agent couldn't already parse, and with `-- CMD` it changes nothing at all (documented, so by design) |
| `-- CMD …` | `:49` | **live** — runs under the token, exits with CMD's code (1 if killed) |
| park-without-`--ttl` (no flag) | `:104–110` | **conditional** — refused in a non-interactive shell, parks in a terminal. The refusal message is truncated mid-sentence: "…no terminal to stop it from" (F5) |
| `lock status NAME` / `ls` | `cmd_lock_status` | **live**; an unknown name is **not** an error — it prints `NAME 0 token(s), 0 held, 0 waiting` (F8) |
| `--json` (status) | `:206` | **live** — `held[{slot,owner,pid,age_secs}]`, `waiting[{pid,seq,age_secs}]`; waiters carry no owner, so a queue is unreadable beyond "someone waits" |
| `lock release NAME --token ID` | `cmd_lock_release` | **live** — refuses a live holder's token and a reentrant `seq 0` token; idempotent for a dead holder |
| `--token ID` | `:173` | **live**, required |

### `orchestrator-prompt` / `orchestrator-skill` (52 lines `src/skill.rs` + 194 lines of Markdown)

| Flag / spelling | Read where | Verdict |
|---|---|---|
| `orchestrator-prompt` | `dispatch.rs:292` | **live** — prints `config::orchestrator_instructions()`, i.e. **byte-identical** to the `ORCHESTRATOR.md` `mx init` writes (`commands/install.rs:118`). One source, two delivery paths — correct |
| `prompt` | `surface.rs:784` | **live** alias; has its own page because the alias used to answer with the generic overview |
| (extra word) | `reject_extra_args` | **live** — `mx orchestrator-prompt extra` refused |
| `orchestrator-skill` | `skill::playbook()` | **live** — `SKILL.md` body with the YAML frontmatter stripped |
| `--checklist` | `skill::checklist()` | **live** — the full reference, a *different* document (see §4) |
| `supervision` | `surface.rs:798` | **live** alias |
| (extra word / repeated `--checklist`) | dispatch | **live**, refused with the usage line (`tests/cli-parsing.rs:168–204`) |

---

## 4. Do `orchestrator-prompt` and `orchestrator-skill` print different things?

Yes — and by construction, not by accident.

| | `orchestrator-prompt` | `orchestrator-skill` | `--checklist` |
|---|---|---|---|
| Length | 41 lines | 102 lines | 87 lines |
| Source | `config::orchestrator_instructions()` | `SKILL.md` minus frontmatter | `references/supervision-checklist.md` |
| Content | "you are the orchestrator", one spawn example, a 10-row command table generated from `surface::brief_lines()`, one-task-per-worker advice, where the config file actually is | when a worker is the right tool, the supervision loop, non-negotiables, its own quick-reference table | before the first spawn, delegation quality, while workers run, collecting, failure recovery, anti-patterns |
| Unique job | cold-start orientation + the authoritative path to the config file | the rules you follow while running | the deeper reference |
| Overlap | shares only blank lines with either other text (checked with `grep -Fxf`); the command tables overlap in *intent*, not in rows |

The two are complementary and non-contradictory. The overlap that does exist is
three-way: the spawn line and the "read the playbook" pointer appear in the
prompt, in `ORCHESTRATOR.md` (same bytes, see above) and in the
`<!-- mx:begin -->` block. That is duplication of *pointer* text, which is the
cheap kind, and the prompt at least stays behind one function.

One document defect: the last paragraph of the playbook is written for an
OpenCode reader and is wrong for everyone who reaches it through the CLI —

```
For the longer checklist — … — read `references/supervision-checklist.md`
(relative to this skill directory).
```

`mx orchestrator-skill` prints that sentence in any project, where no skill
directory exists. The correct instruction for a stdout reader is
`mx orchestrator-skill --checklist` (F4).

---

## 5. Verdicts against the supervision playbook

| Verb / group | Verdict |
|---|---|
| `objective list` / `--json` / `ls` | **live** — keep |
| `objective show` / `cat` | **live** — keep; also the only way to read the document without opening the state dir |
| `objective write` / `--stdin` / `--force` / text | **live** — the playbook's own step (§33, checklist §21) |
| `objective rm` | **live but ungated** — the one destructive verb in the slice with no caller check, while `docs/agent-tools.md:663` promises workers do not rewrite an objective |
| `feedback report` / `--feedback` / `--message` / `--context` / `--stdin` | **live** — but worker discovery is broken (F1); keep the flag set |
| `feedback list` / `--json` / `--limit` | **live**, correctly gated, correctly absent from the playbook (human tooling) |
| `feedback prune` / `--before` / `--dry-run` / `--json` | **live**; `--worker` is **dead weight on this machine** — it selects a field that is empty in every report (F2) |
| `feedback path` | **live**, tiny, gated — keep (it is the only way to find a machine-wide file) |
| `lock acquire` (+ `--slots`, `--ttl`, `--wait`, `--owner`, `--json`, `-- CMD`) | **dead weight against the playbook** — 910 lines of correct, tested implementation with no playbook line, no `agent-tools.md` entry, no brief mention, no project-block mention, and zero use on this machine |
| `lock status` / `ls` / `--json` | **dead weight** — nothing on record creates the thing it reports on |
| `lock release` / `--token` | **dead weight** — same; also `Token::drop` never clears `held-N`, so this verb is the only cleanup path (F9) |
| `orchestrator-prompt` / `prompt` | **live, low value** — one function, already written to `ORCHESTRATOR.md` by `mx init`; keep |
| `orchestrator-skill` / `--checklist` / `supervision` | **live** — the one document every other surface defers to; keep, fix §107 |

Nothing in the slice is unused code. The dead weight is *reach*, not
implementation: 1191 lines of `mx lock` that no document a model reads will
ever mention.

---

## 6. Findings, ranked

**F1 — MEDIUM: `mx feedback report` has no worker-side delivery path.**
The playbook promises "This channel is always available, even to a worker whose
harness misbehaves", but neither the worker brief (`src/config/brief.rs`) nor
the `<!-- mx:begin -->` block (`src/config/instructions.rs`) mentions
`feedback`. Only the orchestrator's playbook does. Consequence on this machine:
10/10 reports are orchestrator-filed, none carries a worker name, and the
feature has never been exercised by the caller it was built for. Cheapest fix:
one line in `brief.rs` next to the `mx --help` pointer.

**F2 — MEDIUM: `--worker NAME` cannot select the reports that exist, and
`--worker ""` deletes all of them.**
`prune` refuses "no filter" precisely because that would empty the box, yet
`--worker ""` is a filter that matches every orchestrator-filed entry:
`mx feedback prune --worker "" --dry-run` → `would prune 10 of 10 reports`.
Either reject an empty `--worker`, or add `--orchestrator` / match on `root`
(also F6).

**F3 — MEDIUM: `mx objective rm` is ungated.**
`feedback` gates `list`/`prune`/`path` on `caller_name`; `objective` gates
nothing, so a worker can `mx objective rm` (or `write --force`) the document its
siblings are working from. `docs/agent-tools.md:663` says a worker does not
rewrite an objective — the doc claims a gate the code does not have. Either add
the `caller_name` guard the feedback verbs already use, or soften the doc.

**F4 — LOW: the playbook's last paragraph tells a CLI reader to open a file.**
`SKILL.md:107` says to read `references/supervision-checklist.md` "relative to
this skill directory"; `mx orchestrator-skill` prints it everywhere, including
projects with no such directory. Word it per-audience, or drop the sentence
from the body the CLI prints.

**F5 — LOW: a user-facing refusal is truncated mid-sentence.**
`src/commands/lock.rs:110`: "…without one it would park holding the token with
no terminal to stop it from". Missing "parking" / "and nothing would release
it". This is the one `lock` string a user is most likely to see first.

**F6 — LOW: there is no way to prune one project's reports.**
`Entry` stores `root` (`src/feedback/mod.rs`), but neither `prune` nor `list`
takes `--root`; the only filters are a timestamp and a worker name. On a box
where every report is orchestrator-filed, "delete the reports filed from
`/tmp/mxtest/empty` while testing" means reading the file by hand. Related,
same entry: a `--dry-run` lists every doomed report while a real prune prints
only counts, so the two outputs cannot be diffed before committing (intentional,
pinned by separate tests).

**F7 — INFO: the feedback gate is advisory, not enforced.**
Run from this audit session (which has `MX_WORKER` set), `mx feedback list` is
refused; `env -u MX_AGENT -u MX_WORKER -u MX_PARENT mx feedback list` succeeds.
Nothing about this is new — `caller_name` is env/pane-based by design — but
`SEC-02`'s comment ("a worker … never reads it back") reads stronger than the
mechanism supports. Worth one sentence in the comment, not a change.

**F8 — LOW: `mx lock status NAME` on a name that never existed succeeds with
`0 token(s)`.**
A typo reads exactly like an idle lock. `feedback path` and `objective show`
both refuse a name that does not resolve; `lock status` does not. Consider
"no such lock" when neither a `slots` file nor a slot file exists.

**F9 — LOW: `held-N` outlives a `--ttl` holder.**
`Token::drop` (`src/lock/mod.rs:57`) clears only the thread-local depth stack;
`mx lock release` is the only thing that removes `held-N`
(`src/lock/release.rs:38`). After `mx lock acquire probe --ttl 200ms` the probe
directory keeps `held-0` forever (the `slot-0.lock` and `slots` files stay by
design — they are the lock's shape, not a holder's residue). `status` is not
misled (flock is the truth), so this is residue, not a bug — unless someone
counts files.

**F10 — INFO: `mx lock acquire --json` prints the token twice.**
Once on stderr unconditionally (`:121`, so a caller can always recover it) and
again on stdout when there is no `-- CMD`. Documented, so it is intentional; it
does mean `--json` is a no-op flag for a strict consumer, and the page is honest
about that.

---

## 7. Recommendations, cheapest first

1. One line in the worker brief and the project block naming
   `mx feedback report --feedback TEXT` (F1). Highest value per byte in the
   slice.
2. Refuse `--worker ""` and stop promising a worker filter that cannot match
   (F2).
3. Add the `caller_name` gate to `objective write --force` and `objective rm`,
   or fix `docs/agent-tools.md:663` (F3).
4. Fix the truncated `lock` refusal and the playbook's file-path sentence
   (F4, F5).
5. Decide `mx lock`'s fate deliberately: either three rows in the playbook
   quick reference plus a section in `docs/agent-tools.md`, or delete
   `src/lock/` (910), `src/commands/lock.rs` (244) and `tests/lock.rs`. Right
   now it is a fully tested feature that no agent-facing document admits
   exists, which is the most expensive state for it to be in.

Two smaller notes for whoever takes the list: `objective rm` prints
`removed <slug>` with no count of workers still carrying the slug, although
`objective list` goes to the trouble of reporting those orphans after the fact
(`commands/objective.rs:69`) — one line ("N worker(s) still carry it") would
close that loop; and the `--owner` default (`$MX_WORKER`) disagrees with
feedback's identity order (`$MX_AGENT` first), which will show up as `cli` in
`lock status` in any harness that exports only `MX_AGENT`.

---

## 8. Provenance

Read: `src/help.rs` (OBJECTIVE/FEEDBACK/LOCK/ORCHESTRATOR_* pages),
`src/cli/surface.rs` (rows 487–664, 783–812, GROUPS),
`src/commands/{objective,feedback,lock}.rs`, `src/objective.rs`,
`src/feedback/*.rs`, `src/lock/*.rs`, `src/skill.rs`, `src/config/brief.rs`,
`src/config/instructions.rs`, `dispatch.rs:292`, `commands/install.rs:118`,
`docs/agent-tools.md`, `.opencode/skills/orchestrator-supervision/**`,
`tests/{lock,feedback,objective}.rs`, `tests/cli-parsing.rs`.

Ran (debug binary, this checkout): `mx help`, `mx orchestrator-prompt`,
`mx orchestrator-skill`, `mx orchestrator-skill --checklist`,
`mx help objective rm --bogus`, `mx objective rm` (extra word, missing name),
`mx lock status nosuchlock [--json]`, `mx lock acquire probe --ttl 200ms --json`,
`mx lock acquire parkme` with stdin closed, `mx feedback list|prune` as a worker
and with `MX_*` stripped, `mx feedback prune --worker "" --dry-run`.

State inspected: `~/.local/share/mx/feedback.jsonl` (10 lines),
`~/.mx/projects/*/locks`, `~/.mx/projects/*/objectives`, `~/.mx/projects/*/mx.log`.

Not verified: behaviour under a real tmux session; `mx lock` under contention
across processes (only from `tests/lock.rs`); the OpenCode skill auto-load path
(no OpenCode session was started). One environment note: this checkout's
`MX_STATE_MODE=local` config is currently broken for every command (`prime`
placeholder `{prime_session_file}`), so all probes ran in the default global
state mode; that defect is unrelated to this slice and is reported here only so
the numbers can be reproduced.
