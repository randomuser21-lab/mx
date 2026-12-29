<!-- Audit snapshot, read-only. Sources: target/scratch/arch-audit/state.md,
     written by a worker launched at commit 74b886c. Line numbers are from that tree
     and may have moved since; the findings, not the numbers, are the record. -->

# Audit: persistence and concurrency

Slice: `src/registry` (records, flock, atomic write), `src/inbox` (cursors,
at-least-once), `src/messages`, `src/log`, `src/lock`, `src/feedback`.
Review only — no code was changed. Everything below is read from source;
line numbers are from the tree at the time of the pass.

---

## 1. Verdict in one paragraph

There is **one** write primitive (`util::atomic_write` = unique temp + rename
+ fsync), but **several** storage conventions layered on it, and the decision
of *what* to lock is made per module rather than per store. The registry is the
most disciplined store (one project flock, conditional writers, atomic
renames, read-lock-free readers). Inbox/messages are the second convention
(per-(emitter, reader) flock, append-only channel, cursor + generation). `mx
lock` is a third (kernel flock on slot files + FIFO tickets). `log` is a fourth
(sidecar flock that is never renamed). `feedback` is a fifth and the odd one
out: a machine-wide append-only box with **no lock anywhere**, whose rotation
and prune are the two places where two mx processes can actually lose durable
user data. Record state is duplicated into sidecars (status channel, approval
deadline, root marker) by design, with the ordering rules living in the merge
code rather than in the data.

---

## 2. Storage conventions actually in the tree

### 2.1 Store root

One resolver, `util::paths::project_state_dir(root)`:

- default (shipped): global `state_home()/projects/<slug>-<fnv64(canonical root)>`
- `MX_STATE_MODE=local` (and every `cfg(test)` build): `<root>/.mx`
- `state_home()` = `MX_STATE_HOME` or `~/.mx`

Every per-project file named below lives under this directory — except the two
deliberate exceptions in 2.2 and the worker-owned files in 2.3.

### 2.2 Two machine-wide exceptions

| File | Location | Why |
|---|---|---|
| `feedback.jsonl` | `$XDG_DATA_HOME/mx/` or `~/.local/share/mx/` (`feedback/mod.rs:52`) | feedback must survive the project/worktree |
| `history.log` | `state_home()/history.log` (`log.rs:130`) | cross-project audit trail |

### 2.3 One project-external convention: worker-owned channels

`OUTBOX.jsonl` and `MESSAGES.jsonl` live in the worker's **workspace**, not the
state dir: `<worker.dir>/sandbox/<component>/` (`inbox/path.rs`,
`messages/paths.rs`). This is a deliberate policy (LC-07: `sandbox/` is
user-visible and never truncated by mx), but it means the same logical channel
is spread across two storage roots: append-only data in the project tree,
the consumed position (cursor) in the state dir. Anything that copies, moves or
deletes the project tree silently changes the channel; the cursor then fails
the generation check and resets (loss of position, not of data).

### 2.4 Suffix conventions (five families, not one)

| Suffix | Meaning | Built by | Swept/removed by |
|---|---|---|---|
| `<stem>.json` | worker record | `registry/write.rs` | `registry::remove` |
| `<stem>.inbox.cursor`, `<stem>.inbox.<reader>.cursor` (+ `.lock`) | inbox position | `inbox/cursor.rs` | `remove_cursor`; **exempt** from GC |
| `<stem>.messages.jsonl` (+ `.1`), `<stem>.messages[.<reader>].cursor` (+ `.lock`) | message log + position | `messages/paths.rs` | `messages::forget`, `gc_cursors` (1 h age bar) |
| `<stem>.status`, `.<stem>.status.claiming-<pid>-<seq>-<id>` | status sidecar + claim staging | `registry/status.rs` | merge claims/removes; stale staging after 60 s |
| `<stem>.tmp.<pid>.<rand>` | crash-orphaned `atomic_write` temp | `util/fs.rs:65` | `sweep_temp_files`, **only** for `workers/`, `agents/`, `status/` |
| `<queue>.draining-<pid>-<idx>` | maildrop claim | `messages/drain` | `reclaim_stale_draining` (pid dead or 60 s) |
| `<name>.lock` / `slot-<i>.lock` / `ticket-<seq>-<pid>` / `slots` / `held-<i>` | `mx lock` | `lock/tickets.rs` | `reap_tickets`, `release` |

**The temp sweep is not applied everywhere `atomic_write` is used.** It runs
from `ensure_state` over `workers/` and `agents/`, and from the status merge
over `status/` (`registry/lock.rs:88-89`, `registry/status.rs:232`). Temps left
by a crash are therefore never reclaimed in `objectives/` (`objective.rs:111`),
`approvals/` (`worker/approve.rs:238`) or `locks/<name>/`
(`lock/tickets.rs:175`). Low impact (small files), but it is the one place
where "one atomic-write convention" is not matched by one hygiene convention.

### 2.5 Path conventions re-derived instead of reused

Three call sites rebuild a path another module already owns, so a rename of a
file or directory is a silent miss rather than a compile error:

- `worker/kill.rs:443` — `project_state_dir(root).join("agents")` instead of
  `registry::legacy_agents_dir(root)`.
- `commands/logcmd.rs:24` — `project_state_dir(root).join("mx.log")` instead of
  `log::candidate(root)`.
- `master.rs:64` — literal `"workers"` when scanning the global store (cannot
  use `workers_dir`, which is root-based, but the literal is a second copy of
  the convention).

Also duplicated by construction: `inbox/cursor.rs::channel_file_stem` re-parses
the cursor/log naming convention that `cursor_path_for_reader` and
`log_path` build — the naming rule is written twice and must stay in sync.

---

## 3. Concurrency model (five locks, one ordering rule)

1. **Project registry flock** — `<state>/workers.lock`, exclusive,
   `registry::lock` (`registry/lock.rs:188`), 10 s timeout
   (`LOCK_TIMEOUT_SECS`, line 272), thread-local reentrant depth table.
   Guards every record write (`save`, `update`, `remove`, `save_if_*`) and,
   by convention, several sidecar writes. Readers take no lock: every record
   write is a rename, so a read sees old or new bytes.
2. **Per-(emitter, reader) cursor flock** — `<cursor>.lock`
   (`inbox/cursor.rs:261`), held from cursor load across the scan until
   `commit`/drop (`inbox/read.rs` pending API). Different readers never block
   each other.
3. **Per-pane send flock** — `<state>/send-locks/<socket>-<session>.lock`
   (`worker/status.rs:136`), so host/CLI/worker/dashboard serialise on the
   same tmux pane.
4. **Diagnostics-log sidecar flock** — `<path>.lock`, never renamed, so
   rotation cannot split two appenders across two inodes (`log.rs:400-441`).
5. **`mx lock` slot flocks + ticket FIFO** — `locks/<slug>/slot-<i>.lock`,
   `ticket-<seq>-<pid>`, `slots`, `held-<i>` (`lock/tickets.rs`).
6. **Feedback — none.**

**Ordering:** cursor-pair lock, then registry lock (`inbox/read.rs:120-128`).
`Cursor::forget_incarnation` is the documented exception: registry lock only,
because taking the pair lock there would invert the order
(`inbox/cursor.rs:159-240`). Send path: pane send lock + registry lock.
Drain: registry lock taken per worker, not across the sweep
(`messages/drain/mod.rs:104`).

---

## 4. Where two mx processes can corrupt each other

Ranked by "does durable data get lost or silently diverge".

### C1 — `feedback prune` is an unlocked read-modify-write of a shared file (real loss)

`feedback/prune.rs:19-38` reads the whole box, filters, then
`atomic_write`s the whole file back. There is no lock (the box has none) and
no compare-and-swap. A `mx feedback report` appended between `read` and the
rename is **silently dropped** — the report was acknowledged to the agent, and
nothing warns. Two concurrent prunes likewise lose each other's kept set. This
is the clearest correctness defect in the slice: an atomic *write* wrapping a
non-atomic *transaction*.

### C2 — `feedback append` rotation is not atomic as a pair (loss, no reader can see it)

`feedback/report.rs:21-25`: `remove_file(path.1)` then `rename(path, path.1)`,
with no lock and no fsync. Window: another appender writes to the inode that
is about to become `.1`; that line is then in `.1`, and `feedback::read`
(`feedback/list.rs`) reads **only** the live file, so the line is never
delivered to `mx feedback list` — permanent loss. Also: unlike the inbox
appender, this open uses `create(true).append(true)` with no `create_new`,
no `O_NOFOLLOW` and no `sync_all` — a planted symlink at the box path is
appended through, and a report can be reported as filed before it is on disk.

### C3 — approval deadline sidecar and the record can disagree (split state, no shared lock)

`worker/approve.rs:221` writes/removes `approvals/<name>` with
`atomic_write`/`remove_file` and **no registry lock**. The "pending" fact is
split between the record's `status: pending` and this sidecar. Two processes
(`approve`/`deny` vs the refresh sweep) can interleave clear-then-set, so a
denied worker can keep (or regain) a deadline that the sweep will later act on.
Crash between the record write and the sidecar write/clear leaves the two
permanently out of step (`kill --forget` compensates, `approve`/`deny` do not
have a repair pass).

### C4 — `mx lock` capacity is a read-check-write without a lock (coordination bug)

`lock/tickets.rs:170-179`: `record_slots` reads `declared_slots`, returns if
already ≥, else atomic-writes. Two processes declaring capacity concurrently
both read the old number; the later writer can write the **smaller** value,
so a "growth-only" counter shrinks. Slot mutual exclusion still holds
(kernel flocks), but `status` under-reports and `acquire`'s capacity probe
(`max(declared, slots)`) can be capped below what a holder believes the lock
has. Not data loss; it is a lock whose reported shape is wrong under races.

### C5 — status channel in-place fallback vs the claim rename (narrow torn report)

`registry/status.rs:52-88`: the primary write is temp+rename, but when the
rename is refused the code falls back to `truncate(true)` + `write_all` on the
existing regular file. A merge that claims the channel by rename
(`claim_channel`, line 138) after the writer's `symlink_metadata` check but
before its `open` can leave the writer truncating and rewriting the *claimed
staging inode* the merge is reading. `remove_claimed` will not delete it
(stamp changed), so the loss is bounded, but the merge can apply a torn report.
The primary path is correct; the fallback is the non-atomic hole.

### C6 — `remove_cursor` deletes cursor files without the pair lock (replay after forget+respawn)

`inbox/cursor.rs:335` (and `remove_cursor_for_reader`) removes the cursor and
its `.lock` for every reader while holding only the registry lock. A reader
that already has the pair lock and is mid-`commit` will recreate the cursor
file **after** the forget, with its own old offset and old generation, for a
name that now belongs to a successor. Net effect: a successor can replay the
predecessor's kept `OUTBOX.jsonl` for that reader, which is exactly what LC-07
seeding exists to prevent. The seeded-reader case is safe (`max()` keeps the
EOF seed); the freshly-deleted-reader case is not.

### C7 — the registry lock covers the write, not the read-modify-write

`registry/store.rs:143-151` states it plainly. `update`, `save_if_identity`,
`remove_if_identity` and `save_if_absent` exist precisely because plain
`save` is not a transaction. Every in-tree caller I checked wraps
`find`+mutate+`save` in `crate::registry::lock` (reentrant) or uses `update`
(`worker/status.rs:49`, `:316`; `worker/kill.rs:280-310`;
`worker/status.rs:343`), so today there is no live unlocked RMW on records —
but the invariant is caller discipline, not a type, and `save` is visible to
the whole crate. This is the one to keep an eye on when adding paths.

### C8 — self-report delete races the merge's put-back (benign, but by timestamp only)

`worker/status.rs:64` deletes the status channel after a direct record write.
A merge that claimed an older report can `put_back` (hard_link) after that
delete, so a superseded report reappears at the channel path. It is then
dropped by `updated < record.updated` (`registry/status.rs:398`), so the
delete is an optimisation, not the guarantee — worth knowing because the
guarantee rests on `updated` being second-granular.

---

## 5. Writes that are not atomic and/or not locked

| Write | Atomic? | Lock | Consequence if it races |
|---|---|---|---|
| `feedback::append` (`report.rs:11`) | no fsync; rotation = remove+rename | **none** | rotation can move a fresh report into `.1`, never read (C2) |
| `feedback::prune` (`prune.rs:31`) | yes (atomic_write) | **none** | loses a concurrently appended report (C1) |
| `write_status_channel` fallback (`status.rs:67`) | **no** (truncate+writes in place) | none | torn report read by a merge (C5) |
| `lock::tickets::record_slots` (`tickets.rs:175`) | yes | **none** | capacity can shrink (C4) |
| `set_approval_deadline` (`approve.rs:238`) | yes | **none** | sidecar/record split (C3) |
| `messages::append_to` → `inbox::rotate_past` (`messages/append.rs:145`) | rename is atomic | only the caller's registry lock | a new caller that appends without the lock can rotate inside another's batch; with one `.1` slot a double rotation loses the middle generation (documented at `inbox/append.rs:196-206`) |
| `inbox::append_line_path` (outbox + message log) | single `write_all` + `sync_all`, `O_APPEND` | **none** | relies on O_APPEND write atomicity; a reader can see a torn tail, which it correctly refuses to consume — safe today, assumption not enforced |
| `objective::write` (`objective.rs:111`) | yes | none | last writer wins; no corruption |
| record write in the status merge (`status.rs:513`) | yes, `durable=false` | registry lock | a crash can lose the merge; the channel is the recovery copy (intended) |
| `log::append_limited` (`log.rs:400`) | append under flock | sidecar flock, never renamed | correct — the model the other append-only logs should follow |
| `root` marker (`registry/lock.rs:109`) | yes | none | best effort by design; `master` falls back to records |
| `sweep_temp_files` (`registry/lock.rs:115`) | `remove_file` | none | safe by the 1 h age bar |

---

## 6. State duplicated between record fields and sidecar files

1. **status** — `Worker.status` *and* `<state>/status/<stem>.status`. Two
   writers (direct write, channel merge), ordered by `updated` in **whole
   seconds** (`now_secs`). Same-second ties are resolved by the
   `status != w.status` branch, so a tie does not drop the report, but the
   ordering is coarse enough that a merge can legitimately apply a report that
   arrives after a newer direct write and only be saved by the tie rule.
2. **pendingness** — `status: "pending"` *and* `approvals/<name>` (deadline).
   Two files, two write paths, no shared lock (C3).
3. **project root** — `workers/../root` marker *and* derivable from the
   records' `dir` (`master.rs::stored_root` fallback). Two sources of truth for
   which project a store belongs to.
4. **incarnation identity** — `incarnation` token (new) *and* the legacy
   `(session, created)` pair, unified only through `same_incarnation`.
5. **unknown record fields** — `PRESERVED_UNKNOWN_FIELDS`
   (`registry/record_io.rs:112`) keeps a record's forward-compatible fields in
   **process memory**, keyed by (name, session, created, token), not on disk.
   A rewrite by a process that never parsed that file re-emits nothing, so a
   newer mx's field can be dropped by an older mx that never read it — the
   exact downgrade this mechanism is meant to prevent. Entries are also never
   removed on `remove`, so the map grows for the life of a long-lived
   dashboard.
6. **directory listing** — `store::DIR_INDEX` (`store.rs:87`) and
   `snapshot::RECORD_STAMPS` are per-thread memos of what is on disk, keyed by
   (inode, len, mtime). Deliberate and stamp-guarded; listed here because they
   are the third representation of "which records exist".
7. **inbox position** — the cursor file *and* the channel's inode fingerprint
   stored in it. The position is therefore not a single number: it is
   (offset, line, generation). A truncate-in-place cannot be distinguished
   from an append (documented at `inbox/cursor.rs:690-700`), which is the one
   known hole in the at-least-once contract.
8. **worker liveness** — `health`, `last_output_secs`, `turn_failures`,
   `turn_retry_at`, `idle` are runtime-only fields on `Worker`
   (`registry/record.rs:160-180`), never persisted, while `status` is. The
   record's status and the tmux-derived health are two different answers to
   "is this worker alive", and only one of them survives a restart.

---

## 7. What is healthy, so a future change does not break it

- `util::atomic_write` is a single implementation, keeps the target mode,
  uses `create_new` temps, refuses a planted temp symlink, and retries name
  collisions (`util/fs.rs:45-130`). Records, cursors, objectives, deadlines
  and `slots` all go through it.
- Record readers are lock-free by construction (rename-only writes) and all
  readers (`record_io`, `snapshot`, `master`, status merge, cursor GC) apply
  the same hardening: `O_NOFOLLOW`, `O_NONBLOCK`, regular-file check on the
  opened inode, size caps.
- The inbox pending API is honest about at-least-once: cursor saved only after
  delivery, replay window stated, rotation loss stated, generation-blind
  legacy cursors stated (`inbox/read.rs:1-40`).
- The maildrop drain's claim-by-rename + stale reclaimer is the right shape for
  a worker-writable queue, and the one unavoidable duplicate window (kill
  between deliver and claim-drop) is documented at `messages/drain/mod.rs:47-58`.
- The diagnostics log is the only store that pairs rotation with a flock on a
  never-renamed sidecar. That is the pattern `feedback` should adopt.

---

## 8. Suggested follow-ups (not done — review only)

1. Give `feedback` an flock on `feedback.jsonl.lock` held across
   (rotate + append) and across (read + filter + rewrite), the way `log.rs`
   does. This closes C1 and C2 with one lock.
2. Either take the registry lock in `set_approval_deadline`, or fold the
   deadline into the record so pendingness is written once.
3. Make `record_slots` growth-safe under a lock (or write the max under the
   existing slot-0 flock).
4. Delete the status channel's in-place fallback, or document that it is for
   the read-only-directory case only and refuse to use it when the channel
   path is absent.
5. `remove_cursor` should take the per-pair lock, or refuse while a pair lock
   is held; otherwise the LC-07 seed can be undone (C6).
6. Sweep temps in `objectives/`, `approvals/`, `locks/<name>/` too, or move
   the sweep into `atomic_write`'s own directory on each call.
7. Replace the three re-derived paths (2.5) with the owning accessor.

---

## 9. Scope limits of this pass

Reviewed by reading: `src/registry/*`, `src/inbox/*`, `src/messages/*`,
`src/log.rs`, `src/lock/*`, `src/feedback/*`, plus `util/fs.rs`,
`util/paths.rs`, `objective.rs`, `worker/approve.rs`, `worker/status.rs`,
`worker/kill.rs`, `master.rs`. Not reviewed here: `src/tmux`, `src/dashboard`,
`src/harness`, `src/worker` beyond the call sites named above. No tests were
run and nothing was executed; all claims are static reading of the source.
