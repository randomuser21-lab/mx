# Agent tools: what a worker can use

This page lists every capability an agent started by mx has, both as a parent
(an agent launched by the orchestrator) and as a child (an agent that agent
spawns). The tools are the same set; only the reachable workers, the recorded
tree position and the optional `--mx-tools` policy differ.

Three layers stack in every harness started by `mx worker spawn`:

1. **The harness's own tools.** Untouched. Claude's subagents, Codex's shell,
   Pi's and OMP's built-in tools all still work. mx workers are an *extra*
   capability, not a replacement.
2. **The twelve mx tools** (eleven gated plus the always-on `report_feedback`): `spawn_worker`, `spawn_team`, `wait_workers`,
   `list_workers`, `list_models`, `read_worker`, `message_worker`,
   `message_parent`, `message_children`, `message_objective`,
   `set_worker_status`, delivered
   per harness as MCP tools or, for OMP, as in-process tools — plus the
   always-available `report_feedback` tool described below.
3. **The `mx` CLI**, which the harness can also run from a shell. A restricted
   worker is gated there too, so it cannot route around the tool policy, except
   for the feedback box (`mx feedback report`), which is deliberately ungated.

The declaration of record is `TOOL_NAMES` in `src/mcpconfig/`; the tool
schemas are in `src/mcp/`; the policy is in `src/policy/`. `report_feedback`
is the one tool outside `TOOL_NAMES` on purpose: it is served by every policy.

## The twelve tools

Every tool returns text (MCP wraps it in one `text` content block). The JSON data
tools (`list_workers`, `list_models`, `spawn_team`) and `read_worker` also attach
the same JSON as `structuredContent` (raw, validated against their
`outputSchema`), so a client can parse it without re-reading the text. Business
errors come back as `isError: true` results, not JSON-RPC errors; a malformed
request is a JSON-RPC `-32602` instead.

| Tool | Arguments | What it does |
|---|---|---|
| `spawn_worker` | `name`, `task` (required); `harness`, `directory`, `model`, `mx_tools`, `objective` (optional) | Start a worker: a detached tmux session running its own harness. The caller is recorded as the child's parent. |
| `spawn_team` | `workers` (required array of `{name, task, harness?, model?, memory_mb?, mx_tools?}`); `objective`, `directory`, `mx_tools`, `harness`, `max_in_flight`, `memory_budget_mb`, `stream_timeout_secs` (all optional) | Start a whole team in one call: every member shares the parent, the directory, the objective and the default tool policy. Returns `{"created": [...], "failed": [...]}`; see below for the partial-failure contract. |
| `wait_workers` | `names` (string array, optional), `objective`, `parent`, `idle_settle` (optional), `timeout_seconds` (1-120, default 45) | Block server-side until workers settle. |
| `list_workers` | `objective`, `parent`, `limit` (optional) | Every worker in the project as JSON, with refreshed statuses. Either filter narrows the list before the status probe, so a big team does not pay for the members you did not ask about. `limit` caps the returned workers (default 200); `count` is the total and `truncated` is true when more exist. |
| `list_models` | `harness` (optional) | The model names a harness offers, from its `models_command` or static list. Omit `harness` for `general.default_harness`. |
| `read_worker` | `name` (required); `inbox`, `messages`, `since`, `response_format` (optional) | The last 80 lines of a worker's terminal, sanitized (`response_format: concise` returns the last 20). With `inbox: true`, the result lines it appended to its outbox since this reader's stored cursor - per-reader, at-least-once (a crash between delivery and commit replays the lines for the same reader; never exactly-once). With `messages: true`, the messages delivered to it since that reader's cursor, from the log `send` appends to. |
| `message_worker` | `name`, `message` | Type a message plus Enter into a running worker and mark it `running`. Sends to one pane are serialised by a per-pane lock and verified against the located pane incarnation; a lock failure, an incarnation change, or a text still parked in the composer after re-submit is an error, not a delivered message. A settled worker (`done`, `error`, `paused`, `killed`) stays settled: a confirmed delivery does not revive the record, so a broadcast to a finished team does not hang every wait. |
| `message_parent` | `message` | Message the worker that spawned this session, without knowing its name. |
| `message_children` | `message`, `depth` (optional, default 1) | One message to the children of this session: its direct children, or with `depth` N every worker N parent hops below it. The log line names the caller (`from`), so a parent can tell its children apart. |
| `message_objective` | `message` (required); `objective` or `parent` (one required) | One message to every live worker of a scope: an objective's workers, or the direct children of one worker. The caller and its ancestors are never targets. Runs the sends concurrently (at most 8 at once). |
| `set_worker_status` | `name`, `status` | Set `running`, `waiting`, `done`, `error` or `paused`. `killed` is not a label: it is the record of a closed tmux session, so only `mx worker kill` sets it. |
| `report_feedback` | `feedback` (required), `context` (optional) | Append a problem report to the machine-wide feedback box. Always available, whatever the policy. |

### Behaviour annotations

Every tool carries MCP `annotations` so a client can auto-approve the safe ones
and confirm the mutating ones. The hints are advisory (never a security
boundary) but a missing `readOnlyHint` defaults to `false`, which is wrong for a
read-only tool, so all four are always present.

| Tool | readOnly | destructive | idempotent | openWorld |
|---|---|---|---|---|
| `list_workers`, `read_worker`, `wait_workers` | yes | no | yes | no |
| `list_models` | yes | no | yes | yes |
| `spawn_worker`, `spawn_team` | no | yes | no | yes |
| `message_worker`, `message_parent`, `message_children`, `message_objective` | no | yes | no | yes |
| `set_worker_status` | no | yes | yes | no |
| `report_feedback` | no | no | no | no |

The design rationale and the 2026 MCP recommendations behind these choices are
in [`docs/mcp-tool-design-research.md`](mcp-tool-design-research.md).

### spawn_worker

- `name` is unique per project, at most 48 characters, and becomes the tmux
  session name and the dashboard label.
- `task` must be non-empty. An empty task is rejected rather than spawning a
  harness that sits waiting for input.
- `harness` defaults to `general.default_harness` (built-ins: `claude`,
  `codex`, `pi`, `omp`, `freepi`, `opencode`, `unharnessed`;
  `mx config` lists configured ones).
- `directory` defaults to the project root.
- `model` pins a model on the harness command line. The flag lands where the
  harness's `model_args` template says; a harness without `model_args` rejects
  it. `list_models` reports what a harness offers, and the record keeps the
  choice for a restart.
- `mx_tools` narrows the child's policy (`all`, `parent-only`, `none`, or a
  comma-separated list). It may only be a subset of the caller's policy.
- `objective` names the shared goal this worker belongs to. The slug is
  recorded on the worker and the text of `.mx/objectives/NAME.md` is
  folded into its brief, so a whole team starts from one document instead of a
  task string repeated by hand. See "Shared objective" below.
- The MCP server always records the caller as the parent, so a grandchild
  appears under the worker that actually spawned it.
- Nesting is bounded by `general.max_depth` (default 4, `0` disables spawning
  from inside an agent). Exceeding it fails with "agent nesting limit reached".

### spawn_team

One call, one team. The members are validated *before* any tmux session is
created: an invalid or duplicate name, an empty task, an unknown harness, a
member that would widen the
caller's tool policy, two names that map to one session, or a member that
already exists all fail the call with nothing started.

A failure *after* that point is reported, not undone - a tmux session cannot be
rolled back, so the report is the contract:

```json
{"created":[{"name":"a","session":"mx-a","harness":"omp"}],
 "failed":[{"name":"b","error":"worker `b` already exists"}],
 "warnings":[{"name":"a","warning":"could not bind tmux return key: ..."}]}
```

`created` members are live and running. An orchestrator retries exactly the
failed members. The CLI exits 1 whenever the team was not fully started —
nothing started, any member failed after preflight, or a stream stopped
early with members `deferred` — while still printing the report (the MCP
tool returns the report text and has no exit code). A team is at most
12 members (`worker::MAX_TEAM`); split a bigger job into waves. The spec's
top-level keys include `harness` (the default for members that name none;
a member's own `harness` wins) and the streaming budget `max_in_flight`,
`memory_budget_mb` and `stream_timeout_secs`; through MCP a non-null budget
that is not a positive integer is rejected. The CLI side is
`mx worker spawn-team --file SPEC.json`, and the spec file is the interface -
the OMP extension writes it in a temp dir and removes it afterwards.

### wait_workers

A worker counts as finished when its status is `done`, `error` or `killed`.
The result is
`finished: <names>. pending: <names>. errors: <name (reason),...>. statuses: <name=status,...>`.
`errors:` lists workers whose health probe failed (a wedged pane or an error
tail), each as `name (reason)`; such a worker settles the wait and is never
counted under `finished:`.
Stable output for six seconds (with `idle_settle`) only ends the wait early: an
idle worker stays in `pending`, with `(idle)` in `statuses`, because its status
is still running. A false "finished" would invite a second wave over live
workers. An unknown requested name is an error, not a silent timeout.
`timeout_seconds` is clamped to 1-120, matching the schema and Codex's 130 s
tool timeout.

`names` is an explicit list. `objective` and `parent` are *selectors*, resolved
against the registry on every check, so a worker spawned while you wait joins
the watch instead of being missed. Every explicit selector - names, objective
or parent - turns the six-second idle rule **off**: a quiet worker is usually
one that is thinking, and reporting it as finished while it is still running
is the mistake the rule causes. Pass `idle_settle: true` to get it back, or
`--idle` on the CLI. A scope that matches no worker at all is an error rather
than a quiet success.

### list_workers

Returns `{"calling_agent": ..., "parent": ..., "workers": [...]}` where each
worker carries the same fields as `mx worker list --json`: `name`, `harness`,
`task`, `dir`, `session`, `created`, `updated`, `status`, `orchestrator`,
`parent`, `depth`, `socket`, `mx_tools`, `has_outbox`, `objective` and
`model`. Statuses are refreshed before the listing, using the same code as the
CLI.

`mx_tools` is `null` when the worker inherits its parent's policy and an array
when it carries its own - an
empty array is the explicit `none`, which is a different thing from inheriting.

### list_models

Returns `{"harness": ..., "models": [...]}` for one harness: the names come
from its `models_command` when configured, else its static `models` list in
`.mx/config.toml`. With no `harness` argument it answers for
`general.default_harness`. This is the discovery path for `spawn_worker`'s
`model` argument; `mx models` prints the same list.

### read_worker

Returns `Worker:`, `Harness:`, `Status:`, `Task:` and then the terminal output.
`remain-on-exit` keeps the pane after the harness exits, so this still works on
a finished worker and returns its final answer. Text passes through
`util::sanitize_terminal_text` before display.

With `inbox: true` it reads the worker's report channel instead: the header is
`Worker:`, `Harness:`, `Status:`, `Task:`, `Outbox:`, `Cursor:`, then a JSON
array of `{"line":N,"json":VALUE}` entries. Only complete new lines come back
(no half-written line while a worker is mid-append), malformed lines are
reported with `"json":null` rather than dropped, and a worker with no outbox is
an empty array with a null cursor, not an error. The cursor is per reader:
each named (resolved-caller) reader has its own persisted cursor file and
lock, and the legacy/orchestrator reader keeps the historical per-worker
file, so two parents reading the same worker advance independently.
Delivery is at-least-once, never exactly-once: the cursor is committed only
after the lines are handed back, so a crash between delivery and commit
replays those lines on the next read by the same reader; once committed, a
second read by the same reader returns only what is new. The optional
`since` argument replays from an explicit cursor without moving the stored
position. Gated as
`read_worker`, same as the terminal read and the `mx worker inbox` CLI verb.
Channel reads are scoped to the caller's subtree: `read_worker` with `inbox:` or
`messages: true`, `mx worker inbox` and `mx worker messages` (with or without
`--all`) read the caller itself and its descendants at any depth, and refuse a
sibling or an uncle by name, listing the names that are in range. The
orchestrator, and a caller no record owns, still reads every worker. Inside a
worker both verbs default to the caller's own log.

### message_worker / message_parent / message_children / message_objective

The first three go through `worker::send_as` with the caller's name in `from`;
`message_objective` fans one message out through `worker::broadcast`. A send
probes the registry lock first - a lock failure is an error with nothing
typed, there is no lock-free fallback - then holds a per-pane flock across
locate, type+Enter, the composer confirm and the final save, so two senders
to the same pane cannot merge their texts and a concurrent kill cannot
resurrect the record. The pane is located by its immutable `pane_id` and
re-verified before typing and after the confirm: an incarnation change is
an error with no keystroke to the successor pane, no status save and no
message-log line. The registry lock itself is not held across typing, which
is what lets a broadcast send to many different panes at once (see
`message_objective`). If the text is still parked in the composer after the
re-submit Enter, the send errors as not confirmed delivered (the text may
still be sitting there) before any status save or log append, instead of
reporting a parked message as sent.
Empty messages are rejected. A target whose session is not live
(`session_live`, not the weaker `has_session`) is refused. `message_parent`
errors with "this worker has no parent" for a worker spawned by the
orchestrator. `message_children` reports a dead child as `name: not running`
in the `Failed:` list and fails the call when nothing was delivered; it
returns `No children to message.` only when the worker has no direct children
at all.

Every successful send - tool or CLI - also appends one JSON line to the
worker's message log (`.mx/workers/<stem>.messages.jsonl`), shaped
`{"ts", "from", "to", "text", "kind"}` with newlines escaped so a message is
always one line. A failed send writes nothing. `read_worker` with
`messages: true` (and `mx worker messages NAME`, same flags as `inbox`)
reads that log with the same cursor discipline as the inbox: per reader
and at-least-once, a consuming read advances this reader's stored cursor
only after delivery (a crash between delivery and commit replays the lines
for the same reader), `since` replays without moving it, a
malformed line survives as `"json":null`. The cursor lives in its own file
(`<stem>.messages.cursor` for the legacy reader,
`<stem>.messages.<reader-stem>.cursor` for a named one);
`mx worker kill --forget` removes it with the
record. The log is append-only for the same reason the outbox is: a stored
cursor points into it by byte offset.

### message_objective

`objective` selects every worker spawned for that objective; `parent`
selects the direct children of one worker. The two selectors are mutually
exclusive on this tool: giving both is an error. (The CLI spelling,
`mx worker broadcast`, instead lets `--objective` win when both are given,
and has no `-O` alias.) The caller and its ancestor chain are never
targets, so an
orchestrator messaging its own team does not message itself, and the sends
run concurrently - bounded at 8 threads, never more than the target count -
because every `send_text` waits out a measured 100 ms gap before Enter.
A dead target is reported as `name: not running` in the `Failed:` list
rather than skipped. A per-target lock failure, incarnation change, or
text still parked in the composer after re-submit likewise lands in
`Failed:` with its reason, never in `Delivered:`; a scope whose every live
worker is dead, or that matches nobody but the caller and its ancestors, is
an error ("no worker matches objective `X`"), the `wait_workers` precedent: a
broadcast to nobody must not read as success.

### set_worker_status

Only five statuses are accepted — `running`, `waiting`, `done`, `error`,
`paused`; `killed` belongs to `mx worker kill` alone and `exited` is
synthesized by refresh, never persisted. A worker reports itself with
`mx worker submit-result` (status and a readable result line) or, when there
is nothing to report, `mx worker status done`; both take the caller's name
from the resolved caller (pane first; a no-tty env claim only when a record
backs it). On the host side a successful write
also deletes the worker's status channel, so a self-report that was
never merged cannot overwrite the newer record. The new status is affirmed
(`is now X` on this tool, `NAME X` on the CLI) only once the persisted
record carries it: when `set_status` could only queue the report in the
status channel, the reply says "queued" until the host merge lands (and
that merge may still refuse it). `set_worker_status` keeps the
historical any-target behaviour; the
policy value `set_worker_status:self` narrows it so the caller may only change
its own record. Both the MCP tool and the CLI refuse another target with
`tool set_worker_status:self does not allow setting another worker's status`.
The two spellings cannot be combined in one policy.

### report_feedback (always available)

An agent that hits a broken harness, a missing capability or a confusing tool
should call `report_feedback` with what happened and the context it had (task,
files, exact error, attempts). mx adds the worker name, parent, project root,
tmux session and harness, then appends one JSON line to a single file on the
machine:

  $XDG_DATA_HOME/mx/feedback.jsonl   (else ~/.local/share/…)

The box is machine-wide rather than per project: a worktree can be deleted
while its feedback survives. It is outside the tool policy on purpose — a
worker with `--mx-tools none` must still be able to say something is broken —
so `tools/list` advertises it for every policy, `call_tool` serves it before
the gate, and the Codex/OMP allowlists add it explicitly. Pi gets it through
tools/list like the other tools.

The other end is the CLI: `mx feedback report --feedback TEXT [--context TEXT]`
(or `--stdin`), `mx feedback list [--json] [--limit N]`, `mx feedback prune
(--before DATE | --worker NAME) [--dry-run] [--json]` and `mx feedback path`.
`MX_FEEDBACK_FILE` overrides the location. Reports are never sent anywhere:
they stay in that file, newest at the end, with a rotation at 4 MiB.

`prune` drops reports: `--before` takes `YYYY-MM-DD` as midnight UTC or an RFC
3339 stamp, the two filters narrow each other, and a prune with neither is
refused rather than emptying the box. `--dry-run` prints what would go and
writes nothing; the rewrite is atomic and keeps the file's mode. `report`
(also spelled `submit`, with `--message` as an alias of `--feedback`) is
ungated for every policy. Reading the box back is not: `list`/`ls`, `path`
and `prune` refuse a caller resolved as a worker — a worker may add to the
machine-wide file, never read or erase what other projects filed.

## How each harness receives the tools

`mx worker spawn` wires the server per launch, so the user's global harness
configuration is not required and worker identity is exact.

| Harness | Delivery | Identity |
|---|---|---|
| `claude` | Per-worker JSON at `.mx/mcp/claude-<slug>.json`, launched with `--mcp-config=<file> --strict-mcp-config --allowedTools=mcp__mx__*`. Tools are called `mcp__mx__spawn_worker`, etc. | `mx mcp --root R --self NAME [--parent P]` in the entry's args |
| `codex` | `-c mcp_servers.mx={...}` on the invocation, with `startup_timeout_sec=10`, `tool_timeout_sec=130`, `enabled_tools=[...]` filtered by the policy and `default_tools_approval_mode="approve"`. Runs embedded (`--no-daemon`) with `approval_policy="never"` and a private `mx-<slug>` profile carrying the project trust entry. | `--self NAME [--parent P]` in the server args, plus the inherited worker environment |
| `pi` | Project entry in `.pi/mcp.json` plus `-e <state>/pi/mx-pi.ts`, which registers the server with `exposure: "direct"` and a 130 s timeout. | `--self NAME [--parent P]` from `MX_AGENT`/`MX_PARENT` in the loaded extension |
| `omp` | In-process TypeScript extension passed with `-e` - the tracked `.omp/extensions/mx-omp.ts` when present and current, otherwise a private copy under `.mx/omp/`. Tools are native (no JSON-RPC), registered only if `MX_TOOLS` permits them. | `MX_AGENT`/`MX_WORKER`/`MX_PARENT` in `process.env` |
| `freepi` | Project entry in `.pi/mcp.json`, the same file Pi reads. No `-e`: free-pi parses its own argv and exits on `-e`, `--append-system-prompt` or a positional prompt before Pi ever runs. `.pi/` only counts after the project is trusted, so the driver also records the project in `~/.free-pi/agent/trust.json` (the prompt it replaces is one a worker cannot answer). | `--self`/`--parent` absent; identity comes from `MX_AGENT`/`MX_PARENT`, which the stdio child inherits |
| `opencode` | Project entry in `opencode.json` (read from the start directory and `.opencode/opencode.json`); there is no per-launch flag, so the entry is identical for every worker. | `--self NAME [--parent P]` in the server args, plus the inherited worker environment |
| `unharnessed` | Project entry in `.unharnessed/settings.json`, read by a standalone session walking up from its start directory. No baked identity: a standalone session has no worker. | none; `mx mcp` walks up to the nearest project root |

### Harnesses with no prompt argument

`freepi` refuses a positional prompt on its command line (free-pi exits on
anything it does not document). Its harness entry therefore ships `prompt = ""`,
and `worker::spawn` types the brief and the task into the pane once it has
painted (bounded wait, never longer than 15 s), which is the same path
`mx worker send` uses. free-pi is typed one line and pressed Enter ten times
over ~10 s, because it wedges on a bracketed paste and drops the first Enter
after painting; a `freepi` spawn therefore takes ~12 s. A text over 4000 bytes
is pasted through a tmux buffer instead of one `send-keys` (tmux rejects an
oversized client command with `command too long`); the single-line case is
pasted without the bracketed markers. See
`docs/sharp-edges.md`. A `freepi` restart resumes the saved conversation with
`resume_args = ["--continue"]` and sends nothing: the record keeps the original
task for the dashboard, and the worker restarts `waiting`.

Any other configured harness gets no mx wiring (`src/harness/` returns no args and
no files through the driver defaults); its agent can still use the CLI.

OMP appends `MX_BRIEF` to the system prompt in `before_agent_start`, so the
tools are known even when the project has no `AGENTS.md`; a session mx did not
start gets a short sentence instead.

The canonical capability text - when a worker beats a built-in subagent, how to
start one, and one entry per tool written the way a harness describes its own
tools (call shape, what it is for, when to reach for it) - lives once, in
`src/mcpconfig/` (`capability_rule_lines` / `capability_cli_lines` /
`capability_tool_lines_for`, the `TOOL_DOCS` table and the flattened
`capability_rule_paragraph`). Each surface renders the parts it can carry, so
none of them can drift:

| Surface | What it carries |
|---|---|
| The spawn-time brief (system prompt, `MX_BRIEF`) | the title, the rule, the CLI form when the worker's policy allows `spawn_worker`, and one `TOOL_DOCS` entry per tool that same policy allows: naming a tool every call refuses makes a model keep retrying it |
| `AGENTS.md`/`CLAUDE.md` `<!-- mx:begin -->` block written by `mx install` | everything, for a harness started outside mx and for every tool |
| Codex `developer_instructions` | the rule and the full tool inventory, flattened to one line (`toml_string` cannot escape newlines) |
| MCP `initialize.instructions` | only the tool list, or for a restricted worker only its allowed subset: the prose is already in the brief above it |
| `spawn_worker` tool description (MCP and OMP) | the flattened rule, because that is the text a model reads while deciding |
| OMP `before_agent_start` | the brief alone when mx started the session; otherwise the tool names this process registered plus the rule |

Which harnesses put the brief in the system prompt is a per-harness `brief_args`
question, not a wording one: claude, pi and unharnessed take
`--append-system-prompt`, codex takes `developer_instructions`, and OMP reads
`MX_BRIEF`. freepi and opencode expose no system-prompt flag (free-pi's parser
refuses every flag but its own), so for those two the `mx` block in the project
instructions file is the only channel - which is why `mx install` writes it.

A copy of the extension that still carries the `__MX_CAPABILITY_RULE__` sentinel
is treated as stale and refreshed: the header alone does not prove the rule was
injected, and without it the `spawn_worker` description falls back to a short
sentence. The committed `.omp/extensions/mx-omp.ts` therefore holds the injected
rule with the binary path left as its sentinel.

`mx mcp install` only prepares server wiring; it does not write instructions.

## Identity and environment

Every worker is started with:

| Variable | Value |
|---|---|
| `MX_AGENT` | this worker's name (harness-facing identity) |
| `MX_WORKER` | same name; stable fallback when a harness subagent drops `MX_AGENT` |
| `MX_AGENT_SESSION` | this worker's tmux session |
| `MX_PARENT` | the worker that spawned it (empty at depth 0) |
| `MX_DEPTH` | 0 for orchestrator-spawned workers, parent depth + 1 |
| `MX_ORCHESTRATOR` | the orchestrator session to return to |
| `MX_PROJECT` | project root |
| `MX_TOOLS` | the tool policy (`all` or a comma-separated list); informational - the MCP server and CLI gate read the record |
| `MX_BIN` | the absolute path of the mx binary that spawned it |
| `MX_TMUX_SOCKET` | the project's tmux socket, so nested calls stay on it |
| `MX_BRIEF` | the spawn brief, consumed by the OMP extension |

These variables are informational for the gate. The CLI gate and the MCP
server resolve the caller by pane tty first (see Trust model below); an env
name counts only for a process with no controlling tty, and only when a record
backs it. Spawn parentage likewise comes from the resolved caller, never from
an exported `MX_PARENT` alone, although the MCP server still carries
`MX_PARENT` as its declared parent string and the native extensions read the
environment they were launched with.

## Tool policy (`--mx-tools`)

- `all` (default) - every mx tool, and every gated CLI verb.
- `parent-only` - exactly `message_parent`. It cannot run
  `mx worker status done` (`set_worker_status` is not in the preset), but it can
  always run `mx worker submit-result` (the completion channel is outside the
  policy); that is how such a worker reports instead of settling on the idle
  timeout.
- `none` - no gated mx tools (`report_feedback` and the `submit-result`
  completion channel stay available; see the rule below). It is the explicit
  empty allowlist and is also what a record containing only retired tool names
  round-trips to.
- a list - `message_parent,read_worker` and so on; unknown names are rejected
  with the known set.
- `set_worker_status:self` - the status tool, narrowed to the caller's own
  record. It combines with other names: `set_worker_status:self,read_worker`.
  `set_worker_status` (any target) and `set_worker_status:self` are mutually
  exclusive in one policy.
- `navigate` - `mx back` and `mx worker open`/`attach`/`go`. It is a CLI-only
  capability, not an MCP tool, so it never appears in `tools/list`.

Rules:

- **Inheritance.** A worker spawned by another inherits that parent's recorded
  policy; a worker spawned by the orchestrator starts unrestricted.
- **Narrowing only.** `spawn_worker --mx-tools` must be a subset of the
  caller's policy, otherwise: "tool policy `...` widens what this worker's
  parent allows (allowed: ...)". A child can never gain a tool its parent
  lacked.
- **Completion channel.** `mx worker submit-result` is outside the policy for
  every record-backed worker (resolved by pane, or by a no-tty env claim a
  record backs): a worker that cannot report can never settle, and every wait
  on it blocks. It may only write that worker's own record - a restricted
  worker naming another worker is refused, and a pane or env claim with no
  record behind it cannot submit at all - and it is not a way to change a
  status (`mx worker status` stays gated).
- **Restart keeps it.** `mx worker restart` and `mx restore` reuse the recorded
  policy unless an option is given; `--mx-tools all` lifts the policy, and
  `--mx-tools none` removes every gated
  tool (the completion channel and `report_feedback` stay).
- **Enforced in four places.** `tools/list` hides disallowed tools; `call_tool`
  refuses them by name; the CLI gate refuses the equivalent `mx worker` verbs
  and `mx back`; and the OMP extension filters at registration time. A record
  that names a tool this mx no
  longer defines simply allows nothing under that name; the policy serializes
  as `none`, so the extension registers nothing either.

### Trust model

The policy is stored in the worker's record under `.mx/workers/`, and
a resolved worker's record is the host-side authority. The MCP server reads
it at connection setup instead of `MX_TOOLS`, and the CLI gate reads the same
record, so unsetting the environment does not widen a resolved worker's
policy. Caller resolution is the frozen SPEC-02 contract
(`docs/correction-spec-identity.md`): the controlling tty is matched against
tmux panes — never an exported `TMUX_PANE` (`MX_TMUX_SOCKET` only chooses
which server is asked first) — and a pane whose session has a record is that
worker. A pane with no record (`PaneWithoutRecord`: the record was deleted or
is unreadable) is restricted to no gated tools, never treated as the
orchestrator, until it is killed. With no controlling tty, `MX_AGENT` /
`MX_WORKER` is only a claim: it becomes a worker only when a record backs it,
and a claimed name with no record is likewise restricted to nothing. A tty
that matches no pane is the orchestrator, and the environment is ignored even
if it names a worker. Spawn parentage (single and team) comes from this
resolved caller, never from `MX_PARENT` alone. A worker that cannot write
its own record reports through its own status channel
(`.mx/status/<stem>.status`), which carries a status report only; the host
merges it into the record, re-judging the transition then.

DEC-C is ratified (`docs/correction-dec01-memo.md` §3, option C). The
remaining unresolved case — no controlling tty and no env claim
(`NoTty { env_name: None }`: a plain terminal, a pipe/script/CI caller, or a
worker that detached from its pane) — is treated as the orchestrator, but
never silently. On the CLI, mutating verbs warn that the caller identity is
unresolved and treated as the orchestrator (a `log::warning` on stderr and in
the project log; reads stay quiet, and `mx objective write` warns the same
way). `mx mcp` without `--self` warns once at startup, repeats the notice in
`initialize`, and allows every tool. `mx mcp --self NAME` is refused whenever
the identity is unresolved, unbacked, or does not match the declaration: the
flag is only for the MCP child mx spawns inside that worker's own session,
where the pane tty resolves the caller.

Two channels stay open by design. `report_feedback` / `mx feedback report`
are available under every policy, sentinel included. And
`mx worker submit-result` always remains possible for a worker backed by a
record — by pane, or by a no-tty env claim the record backs — under every
tool policy including `none`, writing only its own record (the orchestrator
may name a worker); a pane or claim with no record behind it is refused,
because there is no record for it to complete.

This boundary is advisory against a hostile same-uid process, and that limit
is assumed, not accidental. `--mx-tools` shapes a well-behaved agent and
stops accidental or prompt-injected misuse from inside the pane; it is not a
sandbox. A process running as the same uid can edit its own record, forge an
env claim, create a pty, or detach from its tty (`setsid`/`script` with the
env cleared lands in the warned unresolved case above). Confining such a
worker would need a boundary outside the process (a separate uid), which mx
does not provide.

### CLI gate

A worker with a restricted record that runs `mx worker <sub>` is mapped to the
tool it performs:

| CLI | Tool |
|---|---|
| `mx worker list` | `list_workers` |
| `mx worker children [NAME]` | `message_children` |
| `mx worker capture`, `tail`, `read` | `read_worker` |
| `mx worker inbox` | `read_worker` |
| `mx worker messages` | `read_worker` |
| `mx worker broadcast` | `message_objective` |
| `mx worker submit-result` | always allowed for a record-backed caller (completion channel; own record only — refused with no record behind the caller) |
| `mx worker status NAME`, `mx worker status` | not gated (a read) |
| `mx worker status NAME STATE`, `mx worker status STATE` | `set_worker_status` |
| `mx worker wait` | `wait_workers` |
| `mx worker spawn`, `new`, `start` | `spawn_worker` |
| `mx worker spawn-team`, `team` | `spawn_team` |
| `mx worker send`, `message` | `message_parent` when the target is the caller's recorded parent, else `message_worker` |
| `mx back`, `mx home` | `navigate` |
| `mx worker open`, `attach`, `go` | `navigate` |

Any other `mx worker` subcommand is refused for a restricted worker, as are the
legacy top-level spellings (`mx list`, `mx capture`, ...). An unrestricted
worker, a record without a policy, and the orchestrator are never gated.
`mx objective` is not part of the worker tool surface at all: the shared goal
document belongs to the orchestrator, so a restricted worker is refused even if
it holds `spawn_worker` - rewriting the objective mid-flight would move the goal
under a team that already read it.
`mx doctor`, `mx init`, `mx config` and `mx mcp` are not part of
the gate. Under `set_worker_status:self`, a `status` invocation that names a
target other than the caller is refused after the tool check.

## Parent and children

- **Same toolset by default.** A parent and every child it spawns get the
  eleven gated tools plus the always-on feedback tool, and the CLI. "Parent"
  is only a position in the tree, recorded as `MX_PARENT` and in the child's
  `parent` field.
- **The tree follows the caller.** `spawn_worker` sets the caller as parent, and
  a child's `spawn_worker` sets *that* child as the parent of its own children,
  so `depth` and the dashboard tree stay correct at any depth.
- **Reporting direction.** `message_parent` works from any depth; there is
  deliberately no `back_to_orchestrator` tool (it was removed so agents report
  to their actual parent).
- **Broadcast is one level by default.** `message_children` reaches direct
  children; `depth: 2` (or `mx worker children [NAME] --depth 2`; the optional
  name gives the orchestrator the read the MCP tool's `parent` argument already
  had) reaches grandchildren through the same upward `parent` walk, cycle-safe
  at any depth.
- **Depth limit.** `general.max_depth` (default 4) bounds nesting regardless of
  which harness asks; `0` disables spawning from inside an agent.
- **Lifecycle is shared.** `mx worker kill NAME` closes the worker and its
  children; killing through MCP is not exposed. A parent that exits does not
  stop its children - tmux owns them. A worker cannot close its own session
  (or an ancestor's) by accident: the kill is refused unless `--force` is
  passed, because the harness would die before it reported.
- **Status is shared.** Children appear in the parent's `list_workers` with
  `parent`, `depth` and their own tool policy, and `wait_workers` waits on them
  the same way.

## Shared objective

One document, one slug, many workers:

- `mx objective write NAME TEXT` (or `--stdin`, `--force` to replace) stores
  `.mx/objectives/<slug>.md`. `mx objective list [--json]` shows the
  documents and how many workers share each; `show` prints one; `rm` deletes it
  and leaves the workers that carry the slug alone. The slug is
  `util::truncate_slug(name, 40)`, so `De-risk mx` and `de_risk/mx` are the same
  objective and `--objective` accepts either spelling.
- `mx worker spawn --objective NAME` (or `spawn_worker`'s `objective`) records
  the slug on the worker and folds the document into its brief, truncated at
  2000 characters with an explicit marker when longer. A worker with no slug
  carries `"objective":""`.
- The document is read at spawn time, never watched. Rewriting it does not reach
  a team that is already running; write the objective first, then spawn.
- An objective that was never written is still recorded: the brief says the
  document does not exist yet, `mx objective list` reports the slug under
  "workers with no document", and the worker still shares the slug so a later
  `mx worker list --objective NAME` finds it.
- The file lives inside `.mx`; a worker can read the goal but the brief is
  the shared copy it answers to.
- `mx worker list --objective NAME` filters by slug. `mx worker restart`
  preserves a worker's objective.

## Reading a worker's report

A worker finishes by reporting a result, not just by stopping:

- `mx worker submit-result [--ok|--fail|--error] [--summary TEXT] [--files A,B]
  [--blocked TEXT] [--artifact PATH] [--stdin] [NAME]` (aliases
  `submit_result`, `submit`; `--ok=true|false` / `--fail=true|false` and
  `--artifact=PATH` are accepted too) - the one command that leaves a report
  behind. It gates the transition before any append - a refused submit
  leaves no orphan outbox line - then appends a single JSON line to the
  worker's outbox and sets
  the status: `--ok` (the default) means `done`, `--fail`/`--error` means
  `error`, and the CLI exits 1 for a recorded failure (the line is written
  either way). The status is affirmed only once the persisted record carries
  it; a channel-queued report is printed as "queued". The
  line is
  `{"kind":"result","ok":true,"status":"done","summary":…,"files":[…],"blocked":…,"at":<epoch>}`.
  A newline inside a line would split one report into two, so `--stdin` folds
  line breaks to spaces and an embedded newline is rejected. The name is
  optional inside a worker, where the resolved caller supplies it (pane
  first; `MX_AGENT`/`MX_WORKER` only with no controlling tty and a record
  behind the claim).
- `mx worker status NAME STATE` sets `running`, `waiting`, `done`, `error` or
  `paused` and nothing else. `killed` is refused: it is the record of a closed
  tmux session, so `mx worker kill` owns it.
- `mx worker status NAME` (or `mx worker status` from inside a worker) is the
  read: one line with the status, its age and the harness, plus
  `health stalled (no output for 320s)` or `health error (…)` when the pane is
  wedged. It is not gated by `set_worker_status`. A parent that only sees a
  status still has to read the terminal for the answer, but this is the cheap
  check that says whether it should.

Two channels read a report back, and one reads what was said:

- `read_worker` / `mx worker capture` - the terminal, including the final answer
  after the harness exits.
- `read_worker` with `inbox: true`, or `mx worker inbox [NAME]` - the outbox.
  A worker appends one JSON value per line to
  `<dir>/sandbox/<name>/OUTBOX.jsonl`; the inbox returns complete new lines and
  stores its cursor per reader in `.mx/workers/<stem>.inbox.cursor` (legacy
  reader) or `.mx/workers/<stem>.inbox.<reader-stem>.cursor` (named reader).
  Delivery is at-least-once, never exactly-once: the cursor is committed
  only after the lines are delivered, so a crash between delivery and
  commit replays them on the next read by the same reader (two parents
  reading the same worker advance independently). `--all`, `--json`,
  `--since` and `--reset` are
  available on the CLI, and `since` on the MCP argument replays without moving
  the stored position. Both are gated as `read_worker`, and `has_outbox` in the
  list JSON says whether a worker has one at all.
- `read_worker` with `messages: true`, or `mx worker messages [NAME]` - the
  message log. Every successful send (`message_worker`, `message_parent`,
  `broadcast`, `mx worker send`) appends the delivered text to
  `.mx/workers/<stem>.messages.jsonl`; this reads it back with the
  same flags and the same per-reader, at-least-once cursor discipline as
  the inbox, cursor held in `<stem>.messages.cursor` (legacy reader) or
  `<stem>.messages.<reader-stem>.cursor` (named reader). Gated as
  `read_worker`.

The brief tells every worker to finish with `mx worker submit-result`, which is
what makes `wait_workers` return without waiting for the idle timeout. It is the
completion channel: every policy may run it, even `none`, as long as the caller
is backed by its record, and it may only write that record (a restricted worker
naming another worker is refused; a caller with no record behind it cannot
submit). `mx worker status done` stays gated for a `parent-only` worker, which
reports its result instead.

## Not available

- No MCP tool for `kill`, `restart`, `open`, `doctor`, `restore` or `back`;
  those stay CLI verbs. The inbox is readable through `read_worker` with
  `inbox: true` rather than a tool of its own. `back` and `open` are gated as
  the CLI-only `navigate` capability.
- `back_to_orchestrator` is deliberately absent from the tool list; the MCP
  test suite asserts it stays out.
- `mx worker log`/`logs`, `mx worker rm --purge`, `--deadline`/`--warn-at`
  and `mx worker spawn --brief` are documented as not implemented;
  `mx worker capture` and `mx doctor` are the supported checks.
- Custom harnesses configured in `[harnesses.*]` receive no native tools until
  `src/harness/` learns them; they keep the CLI.

## Quick reference

| Capability | Parent (orchestrator-spawned) | Child (default policy) |
|---|---|---|
| Spawn its own workers | yes, until `max_depth` | yes, until `max_depth` |
| Restrict a child's tools | yes | yes, only narrower than its own |
| Wait for workers | yes, all or by name | yes, all or by name |
| List / read any worker | yes | yes, unless narrowed |
| Message a specific worker | yes | yes, unless narrowed |
| Message its parent | no (no parent) | yes |
| Message its own children | yes | yes |
| Set any worker's status | yes | yes, unless narrowed |
| Read its own inbox | via `mx worker inbox` | via `mx worker inbox` |
| Share a written objective | `mx worker spawn --objective NAME` | not scriptable; the parent passes the goal in the task |
| Write the objective document | `mx objective write NAME TEXT` | no (`mx objective` is orchestrator-only) |
| Report a result | `mx worker submit-result` (any policy) | `mx worker submit-result` (any policy) |
| Report a problem to the human | `report_feedback` / `mx feedback report` | same, under any policy |
| Return to the orchestrator | `mx back` | `mx back` |
| Native tool wiring | Claude, Codex, Pi, OMP | same harness as requested at spawn |

## Source map

| Concern | File |
|---|---|
| Harness identity, per-harness drivers, status source | `src/harness/` |
| Tool names, instructions text, per-harness wiring bodies | `src/mcpconfig/` |
| Tool schemas, dispatch, result text | `src/mcp/` |
| Policy parsing, inheritance subset check, CLI mapping | `src/policy/`, `src/worker/`, `src/policy/tool_for_command.rs`, `src/cli/dispatch.rs` |
| Shared objective document and slug | `src/objective.rs`, `src/commands/objective.rs` `cmd_objective` |
| Launch environment, depth limit, parent inference | `src/worker/` |
| Native OMP/Pi tools | `tools/mx-omp.ts`, `tools/mx-pi.ts` |
| Inbox/outbox | `src/inbox/` |
| Contract tests | `src/mcp/` (`#[cfg(test)]`), `tests/` |
