<!-- Audit snapshot, read-only. Source: target/scratch/surface-audit/talk.md,
     written by a worker at commit a999fb6. Line numbers drift; findings stand. -->

# Surface audit — talking to workers and reporting back

Slice: `worker send`, `worker broadcast`, `worker inbox`, `worker messages`,
`worker submit-result`. Review only; no code was changed.

## What the slice actually is

| Verb | Table (`src/cli/surface.rs`) | Page (`src/help.rs`) | Implementation |
|---|---|---|---|
| `worker send` | 241–253 | `WORKER_SEND_HELP` 690 | `commands/lifecycle.rs:50` → `worker/status.rs:230 send_as` |
| `worker inbox` | 269–289 | 715 | `commands/channel.rs:346` → `cmd_channel` 143 |
| `worker messages` | 291–311 | 749 | `commands/channel.rs:398` (same `cmd_channel`, `Channel::Messages`) |
| `worker broadcast` | 313–331 | 782 | `commands/channel.rs:404` → `worker/broadcast.rs` |
| `worker submit-result` | 348–382 | 840 | `commands/status.rs:268` |

Inbox and messages share one body: `Channel` (channel.rs:86–108) differs only in
labels and which `has`/`read_pending` it calls. So the *read* surface is one
command with two names; the *write* surface underneath (message log, rotation,
maildrop drain, reclaim) is 2,563 lines in `src/messages/`.

## Verdicts, one line each

**Commands**

- `worker send` — keep; it is the only steering primitive. No flags to prune.
- `worker inbox` — keep; it is the completion channel and the one read every
  brief and every generated instruction block names.
- `worker messages` — keep, but stop treating it as inbox's peer: it is the only
  reader of the message log, it is never taught, and it is the reason ~1.2k
  lines of rotation/drain/reclaim exist. (Detail below.)
- `worker broadcast` — keep; both scopes are exercised in tests, and it is the
  only fan-out to a wave.
- `worker submit-result` — keep, but it is the heaviest flag set in the slice
  for the least consumer support. `--artifact` is the good part; `--files` is
  the part nobody reads.

**Flags**

| Flag | Where | Verdict |
|---|---|---|
| `inbox/messages --json` | both | **Keep.** Load-bearing: it is the only way to obtain a cursor token for `--since` (encoded into `"cursor"`), and the parent-read tests depend on it. |
| `inbox/messages --since CURSOR` | both | **Keep.** Replay-without-consuming; the counterpart of `--json`'s cursor. |
| `inbox/messages --reset` | both | **Keep, document the difference.** Not redundant with `--since <zero>`: `--reset` persists the new position (`persist: since.is_none()`), `--since` never does. Neither page says that; both only say "give one". |
| `inbox/messages --all` | both | **Keep.** Used; on `messages` it is the only way to see everything you sent. Note the asymmetry it exposes: `mx worker list --json` has `has_outbox` but no `has_messages`, so `messages --all` stats each log by guessing. |
| `inbox/messages --follow` | — | **Does not exist.** `grep -rn "\-\-follow" src/ docs/ tests/` returns nothing. There is no streaming read; agents poll inbox or block on `mx worker wait`. Either commit to the flag or drop it from the audit question — it is not a surface to trim, it is a missing one. |
| `broadcast --objective` | both | **Keep.** Used; `--objective` wins when both scopes are given. |
| `broadcast --parent` | both | **Keep.** Used (tests/messages.rs:142–171); "steer my direct children" has no other spelling. |
| `broadcast -O` | — | **Deliberately absent** and documented as such (unlike `wait`/`list`/`spawn`). Keep the refusal. |
| `submit-result --ok` / `--fail` / `--error` | both | **Keep.** Three spellings, two states; `--error` is a pure alias of `--fail`. Cheap, tested, nobody is misled by it. |
| `submit-result --ok=true|false`, `--fail=true|false` | parser only (status.rs:288–296) | **Keep, but it is invisible to the table.** `surface.rs` lists `--ok`/`--fail` without the `=` forms, so anything deriving the flag set from the table (help index, docs tests, future completion) misses them. Same for `--artifact=PATH`. |
| `submit-result --summary` | both | **Keep.** The only submit flag any generated text teaches (`config/brief.rs:226`). |
| `submit-result --files` | both | **Unread by mx.** Rendered nowhere: the dashboard consumes `ok`, `summary`, `artifact` only (`dashboard/refresh.rs:110–146`); `files` is a comma string with no validation, no existence check, and a *different* list convention from `--artifact` on the same command. **Narrow**: either make it repeatable like `--artifact` or stop advertising it. |
| `submit-result --blocked` | both | **Keep, weakest link.** Written to the line, never rendered, never validated as fail-only. Harmless, but it is the third way to say "this went badly" (`--fail`, `status error`, `--blocked`). |
| `submit-result --artifact` (repeatable, `=PATH`) | both | **Keep — best-specified flag in the slice.** Validated (non-empty, ≤512 bytes, newline escaped), covered by `tests/artifact-protocol.rs`, and the only submit payload the dashboard draws. Caveat: the path is recorded as given, never checked, so a row can point at nothing, and the row clips it to a column budget. |
| `submit-result --stdin` | both | **Keep.** Refuses with `--summary`, folds newlines. Gap: it feeds only `--summary`; there is no stdin/file path for a long `--blocked`. |
| `submit-result [NAME]` | both | **Keep.** Orchestrator-only; a worker may only submit its own (status.rs:380–400). Note it takes an **exact registry name**, unlike `send`, which also accepts a session name. |

## Are cursors, `--follow`, `--json` all used?

- **Cursors: yes, and they are the contract.** Per-(emitter, reader) cursor files,
  at-least-once, commit-after-flush (`channel.rs:337`, `inbox/cursor.rs`). Two
  naming schemes per channel (legacy `<stem>.inbox.cursor`, named
  `<stem>.inbox.<reader>.cursor`) so two parents advance independently. This is
  the most-tested part of the slice and the only reason `--since`/`--json` exist.
- **`--json`: yes.** Tests use it almost exclusively, and it is the cursor
  transport. On `messages` its consumer is tests plus a parent that wants the
  raw log; nothing inside mx parses it.
- **`--follow`: no.** It was never implemented. The gap it names is real (there
  is no way to wait for the next outbox line — you poll or wait for the whole
  worker), but nothing in the code or docs promises it, so it is a missing
  feature, not a stale flag.

## Is `messages` needed next to `inbox`?

Half yes, half no, and the two halves point opposite ways.

*For keeping it:*
- It answers a question inbox cannot: what did **I** send to this worker, and
  when. That is otherwise lost in tmux scrollback.
- The log is not just a read-back toy: a worker that cannot write the shared
  workers dir queues beside its own OUTBOX (`messages/append.rs:100–124`) and
  the dashboard refresh drains it (`worker/refresh.rs:44`). Rotation (8 MiB),
  stale-claim reclaim and the drain exist to make that durable.
- The command cost is low — one `Channel` arm over the same `cmd_channel`.

*Against keeping it as a peer of inbox:*
- **Nothing teaches it.** `surface::brief_lines` (surface.rs:1090–1108) lists
  spawn/list/status/send/wait/inbox/submit-result/restart/kill/back — no
  `messages`, no `broadcast`. `config/instructions.rs:108–118` names only
  spawn, list, wait, submit-result, inbox. So a worker reading its own brief
  can read every outbox line and never discover that its sends were logged.
  Its only documentation is `mx --help`, `docs/agent-tools.md` and the OpenCode
  skill.
- **It is circular as a feature**: the write side exists to serve this reader,
  and this reader is the only consumer. If the command went away, the log,
  rotation, drain and reclaim went with it (~1.2k lines + 482 lines of tests).
- **Its page is stale**: `WORKER_MESSAGES_HELP` (help.rs:754) says "Every
  message `mx worker send` delivers", but broadcast also logs through `send_as`
  (`worker/broadcast.rs:298`). `docs/agent-tools.md:284` has it right; the
  help page does not.

**Verdict:** keep the command, but stop growing it, add one line to the
generated brief/instructions so a worker can find it, and fix the page to say
broadcast is logged too. If it stays untaught instead, the honest move is the
other direction: drop the verb and the log machinery rather than maintain a
2.5k-line subsystem for a command the agent contract never mentions.

## Does `send` accept a target form nobody uses?

Yes, two of them, plus one documented-then-invalid spelling:

1. **Session name.** `cmd_send` → `find_agent` (lifecycle.rs:463–474) resolves an
   exact worker name, then falls back to matching `worker.session`. So
   `mx worker send mx-auth "..."` works while `mx worker send auth "..."` is the
   documented form. Nothing warns, and the send page (help.rs:690) never
   mentions it. It is shared with open/capture/kill, so it cannot be removed
   from send alone without a semantic split — the cheap fix is one sentence on
   the page.
2. **Four spellings.** `worker send`, `worker message`, `mx send`, `mx message`
   (surface.rs:242–243, with `worker message`/`message` hidden). No doc, test or
   example uses `mx send` or `mx message`; `docs/agent-tools.md` and the brief
   only ever write `mx worker send`. The legacy top-level pair is dead weight
   kept for compatibility.
3. **Inverse bug.** `docs/architecture.md:513` names `mx messages` among the
   control verbs, but `messages` has no `top_level_aliases`, so `mx messages`
   is an unknown command. A doc pointing at a spelling the parser rejects.

Also asymmetric, not unused: `send` takes free text only (rest of the line,
joined with spaces) while `submit-result` takes `--stdin`. A long steering
message has to be quoted; there is no `--stdin` on send.

## Is `submit-result`'s artifact/`--files` contract too heavy?

`--artifact`: **not too heavy.** Repeatable, validated, tested, and actually
rendered by the dashboard row. Leave it.

`--files`: **too heavy for what it buys.** It is a comma-split string that
- no mx surface renders (dashboard reads only `ok`, `summary`, `artifact`),
- is never validated (no trimming rules beyond split/trim/filter, no existence),
- uses a second list convention inside one command (`--files a,b` vs repeatable
  `--artifact`),
- and is not taught anywhere in generated text (`config/brief.rs:226` teaches
  `--summary` only; `docs/agent-tools.md:393` is the sole place both appear).

The line itself is not heavy: `inbox/line.rs:148` writes every key always,
which is the right call for a parsed record. The inconsistency is at the edges,
where `--artifact` is strict and `--files` is a free string.

**Documentation defect found while checking this.** `WORKER_SUBMIT_HELP`
(help.rs:879) says "`artifact` is absent unless `--artifact` was given." That is
false: `result_line` always writes `"artifact":[]` (inbox/line.rs:173–183), and
`tests/artifact-protocol.rs:52–56` pins the always-written empty array. The doc
comment on `result_line` contradicts itself in the same breath — the prose above
the body says the key is omitted when empty, the comment at the write says it is
always written. Three sources, one bug: the prose needs to match the code.

## Ranked, minimal next steps (not applied)

1. Fix `WORKER_SUBMIT_HELP` and the `result_line` doc comment to say `artifact`
   is always written (`[]` when empty) — a doc that contradicts a pinned test.
2. Fix `WORKER_MESSAGES_HELP` to say broadcast deliveries are logged too.
3. Fix `docs/architecture.md:513`: `mx messages` is not a spelling.
4. Decide `messages`: add it to `brief_lines`/`instructions.rs` (one line) or
   stop maintaining it. Do not leave it as a peer of inbox that no brief names.
5. Add `--artifact=` / `--ok=` / `--fail=` value forms to the `surface.rs` flag
   table, or stop accepting them.
6. Pick one list convention: make `--files` repeatable like `--artifact`, or
   delete it from the page and keep accepting it silently.
7. Add a sentence to `WORKER_SEND_HELP` about session-name targeting, or drop
   the fallback for send.
8. Delete the `mx send` / `mx message` top-level aliases, or use them once in a
   doc; nothing else does.
9. If the "wait for the next line" need is real, `--follow` is the gap to
   design; today its absence costs a poll loop, not a stale flag.
