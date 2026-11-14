# multiplexeur

A tiny terminal home for coding harnesses. You keep the orchestrator in one tmux
session; each subagent gets its own tmux session, its own harness (Claude Code,
Codex, Pi, Prime Agent, OMP, or anything you configure), and its own working
directory. `mx` is the dashboard above them.

```
┌─ orchestrator ─────────────┐      ┌─ mx ───────────────────────────────┐
│ claude / codex / …         │      │ AGENTS                             │
│                            │      │ ● auth     claude · 4m             │
│ $ mx spawn --name auth \   │─────▶│ ◐ tests    codex  · 12m            │
│     --task "audit login"   │      │                                    │
└────────────────────────────┘      │ harness claude · status running    │
                                    │ dir ~/src/project                  │
                                    │ ─ live output ─────────────────    │
                                    │ …                                  │
                                    └────────────────────────────────────┘
```

## Build

The project has no third-party dependencies and builds offline:

```sh
cargo build --release --offline
install -m 755 target/release/mx ~/.local/bin/mx
```

Requirements: Rust 1.85+ (the registry binds POSIX `flock` directly), tmux 3.2+,
and the harness binary you want to use.

`mx --version` prints the build identity. It is composed at compile time by
`build.rs` from the Cargo version plus the git commit count and short hash
(for example `mx 0.1.0+15.c9fb147d`), so it changes with every commit; a
checkout without git falls back to the plain Cargo version. The MCP
`serverInfo` reports the same string, and uncommitted changes add `.dirty`.

## Use

```sh
cd ~/src/project
mx init                       # .multiplexeur/config.toml + orchestrator notes
mx worker spawn --name auth --harness claude --task "Audit the auth flow"
mx worker spawn --name tests --harness codex --task "Add tests for parser.rs"
mx                           # the dashboard
```

In the dashboard: `j`/`k` selects, `enter` jumps into the tmux session, `n`
creates an agent, `r` restarts, `d` marks done, `p` pauses, `x` closes the
session (history stays listed), `X` deletes the record permanently, `q` quits.
The preview refreshes every two seconds.

On restart, an OMP worker resumes its last conversation automatically, and a
Prime Agent worker resumes the same session file. Pass `--fresh` to start a new
conversation without deleting the worker or its old sessions:

```sh
mx worker restart auth --fresh
```

From inside an agent, these shortcuts know who they are:

```sh
mx worker status done                # uses MX_AGENT
mx back                       # returns to the orchestrator session
mx worker send reviewer "one more look at the tests"
mx worker capture reviewer    # what the agent currently shows
mx worker wait reviewer       # wait until it finishes
```

`mx worker list --json` and `mx worker capture NAME --json` are meant for automation. A
typical orchestrator loop can spawn work, poll `mx worker list --json`, then read a
finished agent with `mx worker capture NAME`.

## Configuration

`mx init` writes `.multiplexeur/config.toml`. Project settings override the
global file at `~/.config/multiplexeur/config.toml`.

```toml
[general]
default_harness = "claude"
session_prefix = "mx-"
return_key = "O"        # prefix + O in an agent returns home
status_hint = true      # adds a return hint to the agent status bar
# orchestrator_session = "main"
# socket = "default"

[harnesses.claude]
label = "Claude Code"
command = "claude"
args = []
prompt = "{task}"       # empty string opens the harness interactively

[harnesses.codex]
label = "Codex"
command = "codex"
args = ["-a", "never", "-s", "workspace-write", "--no-alt-screen"]
prompt = "{task}"

[harnesses.omp]
label = "OMP"
command = "omp"
args = []                   # extra flags, e.g. ["--model", "sonnet"]
prompt = "{task}"
brief_args = []             # the mx extension reads MX_BRIEF instead

[harnesses.prime]
label = "Prime Agent"
command = "prime-agent"
args = []
prompt = "{task}"
brief_args = ["--append-system-prompt", "{brief}"]
```

Claude, Codex, Pi, Prime Agent and OMP are built in. `mx init` writes these
built-in blocks; select one with `--harness`.

`mx init` writes every harness's real `args`, not a blanket empty list. The
Codex defaults run unattended (`-a never -s workspace-write`) so a worker never
stalls on its first command, and add `--no-alt-screen` so Codex keeps its
scrollback in the tmux pane. Without it, `mx worker capture`, `read_worker` and
the `wait_workers` output heuristic only see the visible screen. Projects created
by an older mx inherit those defaults unless their config pins `args`.

`mx doctor` warns when a configured Codex harness has no approval flag or no
`--no-alt-screen`.

Codex also stops on a `Trust this folder?` prompt for a directory it has not
seen, before the task runs. No CLI flag disables it, and overriding the trust
key with `-c` is not enough. Each Codex worker launch therefore writes a small
profile layer in `$CODEX_HOME/mx-<worker>.config.toml` (`[projects."<dir>"]`
with `trust_level = "trusted"`) and starts Codex with `--profile`. That trusts
only the directory the worker was launched in. `mx install codex` and read-only
inspections do not write it.

Available placeholders: `{task}`, `{name}`, `{dir}`, `{root}`, `{session}`,
`{orchestrator}`, `{parent}`, `{prime_session_file}` and `{prime_session_id}`.
`command` is a single executable; put options in `args`.

`resume_args` are used instead of the task prompt when `mx` resumes a worker.
The built-in Prime harness sets `["--resume", "{prime_session_file}"]`; the
other built-in harnesses leave it empty. `args`, the MCP arguments and
`brief_args` still apply to a resume. A custom alias for `prime-agent` must set
`resume_args` explicitly to get the same behavior.

## Sandbox profiles

A worker can run inside [bubblewrap](https://github.com/containers/bubblewrap).
Profiles live in the project config and are selected per launch:

```toml
[sandboxes.strict]
command = "bwrap"
read_only = ["/"]                # the whole system stays readable
writable = ["{dir}", "{home}/.codex", "{home}/.claude"]
network = true                    # false needs working --unshare-net
devices = true                    # fresh /dev and a private /proc
unshare_user = false              # --unshare-user --disable-userns
unshare_cgroup = false            # --unshare-cgroup-try
mask_sockets = true               # mask the D-Bus, docker and podman sockets
protect_repo = true               # .git/config, .git/hooks and .env stay read-only
extra_args = []
```

```sh
mx worker spawn --name audit --sandbox strict --task "Read the config"
```

`mx` always mounts the worker's directory, `.multiplexeur` and the tmux socket
directory read-write; without them the harness starts and then fails on its
first write, or cannot reach `mx`. Harness state directories such as
`{home}/.codex` belong in `writable`, because a harness writes its own config
and sessions there. Available placeholders in paths are `{dir}`, `{root}`,
`{home}`, `{session}`, `{name}`, `{uid}` and `{runtime}` (`XDG_RUNTIME_DIR`,
usually `/run/user/<uid>`, for profiles that mask sockets themselves).

Two protections are on by default, and both were measured against real escape
attempts. `mask_sockets` mounts over the host sockets that hand out privileges:
the systemd/D-Bus user bus (`systemd-run --user` runs a command on the host, so
it is a complete escape from bubblewrap alone), the Docker and Podman sockets,
containerd and the system bus. A directory is replaced by an empty `tmpfs`, a
socket by `/dev/null`, and only paths that exist are touched — bubblewrap would
otherwise create the mount point and leave a stray file behind on the host.
`protect_repo` mounts `.git/config`, `.git/hooks`, a worktree's `.git` file and
`.env` files read-only over themselves inside every writable directory: a
worker keeps reading them, and cannot leave a hook or a config behind for the
next command the user runs there.

`devices` mounts bubblewrap's private `/dev` and a private `/proc`; both land
after the recursive `--ro-bind / /` because mounts are applied in order, and a
`/dev` mounted first loses its devices (even `/dev/null` answers EACCES) while
a `/proc` mounted first still shows every host pid. `unshare_user` adds
`--unshare-user --disable-userns`, which stops a worker from creating a user
namespace of its own; it is off by default because it also stops bubblewrap
from starting inside the sandbox, and several harnesses wrap their own
commands (a measured `nested-bwrap:FAIL: bwrap: Creating new namespace failed:
nesting depth or /proc/sys/user/max_*_namespaces exceeded (ENOSPC)`).
`unshare_cgroup` adds `--unshare-cgroup-try`.
Note that `--new-session` is deliberately not used: it closes the TIOCSTI
keystroke injection but also takes away `/dev/tty`, which harnesses need.

`--sandbox none`, or no flag and no `general.default_sandbox`, launches
without a wrapper. A profile that asks for `network = false` is checked
before tmux starts: where the host forbids network namespaces, the spawn fails
with an explicit message instead of quietly running unsandboxed. `mx doctor`
reports the wrapper binary and the network probe for every profile.

## Tool policies

`--mx-tools` limits which mx tools a worker may call:

```sh
mx worker spawn --name audit --mx-tools parent-only --task "Report back"
mx worker spawn --name reader --mx-tools message_parent,read_worker --task "..."
```

`all` means unrestricted, `parent-only` is exactly `message_parent`, and a
comma-separated list selects tools by name. The policy is enforced on three
surfaces: `mx mcp` hides the tools in `tools/list` and refuses them in
`tools/call`, the OMP extension registers only the allowed ones, and Codex
receives the matching `enabled_tools` allowlist. `mx worker …` also refuses a
command outside the policy when it runs inside a restricted worker.

A worker that omits `--mx-tools` inherits its parent's policy, so a restricted
worker cannot grant more to its children; requesting a wider list fails the
spawn. `mx worker restart NAME --mx-tools all` (or `--sandbox none`) lifts the
restriction explicitly. The dashboard shows both values in the preview and
`mx worker list --json` exposes `sandbox`, `mx_tools` (`null` means all) and
`has_outbox`, which tells a script whether the worker has an inbox to read.

## Worker inbox

A sandboxed worker reports through a file instead of typing into its tmux
session: it appends one JSON value per line to
`<worker dir>/sandbox/<worker name>/OUTBOX.jsonl`. `mx worker inbox` reads the
complete lines that appeared since the last call and remembers where it
stopped, so a crash or a restart never loses or repeats a message:

```sh
mx worker inbox reporter             # human: "reporter:3  {...}" per message
mx worker inbox reporter --json      # {name, cursor, lines:[{line,json}], skipped}
mx worker inbox --all --json         # {workers:{NAME:{cursor,lines,skipped}}}
```

The cursor lives in `.multiplexeur/workers/<stem>.inbox.cursor` as
`{"byte_offset":N,"last_line":N}` and is written atomically. `--json` prints
it as an opaque base64 string; `--since CURSOR` replays from a value a caller
already holds without moving the stored cursor, and `--reset` starts over from
the beginning. `mx worker kill --forget` deletes the cursor with the record,
so a later worker reusing the name starts clean.

A line counts only once its newline arrived, so a half-written message is
never returned. A line that is not valid JSON is still returned, with
`"json":null` and `skipped` incremented, so nothing is dropped silently. A
missing `OUTBOX.jsonl` is not an error (`cursor` is null), and a file that was
truncated resets the cursor with a warning on stderr. The inbox only reads:
mx never rewrites, truncates or deletes an outbox. Because it reads a worker's
report, it needs the same capability as `capture`: `read_worker`.

## How isolation works

Each agent is a detached tmux session named `<session_prefix><slug>`, started in
the chosen directory with `MX_AGENT`, `MX_AGENT_SESSION`, `MX_ORCHESTRATOR` and
`MX_PROJECT` in its environment. `MX_PARENT` records the mx agent that created
it, which is what draws the tree in the dashboard. `MX_BRIEF` carries the
delegation brief to the OMP extension. The command is run through the tmux
server's shell, so the harness gets a real terminal. `remain-on-exit` is enabled,
which keeps the final output visible when a harness exits; `mx worker restart`
replaces it.

OMP workers store their conversations under
`.multiplexeur/omp/sessions/<session>/`. Each worker gets a separate directory,
so `--continue` cannot resume a sibling's conversation. `mx worker restart` and
`mx restore` resume that directory; `--fresh` skips the resume. The first
restart of an OMP worker created by an older mx starts a new session in the new
directory; the previous default OMP storage is left untouched.
Prime workers are different because the conversation lives in the user's Prime
daemon. When one is spawned, mx records the durable `sessionFile` and
`sessionId`; both appear as `prime_session_file` and `prime_session_id` in
`mx worker list --json`. The transient `activeSessionId` is resolved from the
daemon whenever it is needed and is never written to disk. A restart detaches
the old pane and runs `prime-agent --resume <sessionFile>`, so the conversation
continues under the same id. If that file has disappeared, restart or restore
starts a fresh Prime session and clears the stale identity.

`mx worker kill` first stops the resident Prime worker
(`prime-agent stop <activeSessionId>`) and then closes the tmux pane. If there
is no resident session, it just closes the pane. If `stop` fails, both the pane
and the record are kept so the operation can be retried. `kill --forget` uses
the same stop path, removes the mx record, and keeps the JSONL transcript for a
manual resume.

For Prime, `list`, `status` refreshes and `wait` follow the daemon rather than
the pane. A session that is working with no client attached stays `running`;
an idle resident session is `waiting`; an archived or crashed session is
`paused`; and a saved session with no pane and no resident worker is `exited`.
`wait` treats an idle Prime session as finished once its daemon state has been
stable for six seconds. The daemon itself is shared with the user: mx never
calls `prime-agent shutdown` and never deletes a transcript on its own.

The session model, discovery rules and current limits are described in
[`docs/prime-sessions.md`](docs/prime-sessions.md).

MCP's `default_tools_approval_mode = "approve"` only applies when Codex can ask
for approval at all. Under a worker launched with `-a never`, it is inert; it
still guards a globally installed server running with an interactive policy.

## Sessions, closing mx, and reboots

Workers live in the tmux server, not in the `mx` process. Quitting the
dashboard with `q` leaves every worker running; only the dashboard disappears.

What survives what:

| Event | Session | Record on disk |
|---|---|---|
| quit `mx` | keeps running | yes |
| close the terminal | keeps running | yes |
| reboot | gone | yes |

After a reboot, `mx restore` recreates every worker whose session disappeared.
Workers still alive are left untouched, and `done`/`killed` records are skipped.
Parents are restored first, so the tree is rebuilt in order.

```sh
mx restore
```

To run it automatically when the dashboard starts, add to
`.multiplexeur/config.toml`:

```toml
[general]
restore_on_start = true
```

The configuration itself is already project-local (`.multiplexeur/config.toml`,
plus the optional global file), so reopening the same folder reuses the same
harnesses, keys, and MCP wiring without any extra setup.

There is deliberately no background daemon: tmux is the supervisor, and `mx`
stays a short-lived client. That keeps one source of truth for process state
and avoids a second service to install, monitor, and secure.

## Delegation brief

`mx` appends a short system brief to each agent. It introduces **mx workers**
as an additional capability while leaving the harness's own subagents intact:

```
mx workers (an extra capability, alongside your normal subagents):
- A worker is an isolated tmux session with its own harness, visible in
  the mx dashboard and able to keep running after this turn.
- Start one with:
    mx worker spawn --name NAME --harness HARNESS --task "..."
- Your built-in subagents and task tool still work normally. Use them for
  quick in-process work, and mx workers when you want a separate session.
```

The distinction is deliberate: a **subagent** is the harness's internal
mechanism, while an **mx worker** is a persistent, separately visible session.
Workers are shown as a tree because each one records the agent that created it.

`brief = true` in `[general]` enables it. Most harnesses pass it through
`brief_args`, which receives the text through the `{brief}` placeholder:

```toml
[harnesses.codex]
brief_args = ["-c", "developer_instructions={brief}"]
```

OMP is the exception. `--append-system-prompt` would hide
`.omp/APPEND_SYSTEM.md`, so mx exports the brief as `MX_BRIEF` and the native
extension adds it to the system prompt at `before_agent_start`. Generated
configs therefore write `brief_args = []` for OMP. The old vector
`["--append-system-prompt", "{brief}"]` is migrated to `[]` when a config is
loaded; a custom OMP vector is left alone.

Set `brief = false` to launch harnesses without it, or use `brief_extra` to add
project rules.

## Native mx tools (MCP)

`mx` ships its own integration layer, so a worker can create other workers the
same way it calls any other tool:

```sh
mx mcp            # stdio MCP server used by the harnesses
mx mcp install    # write the per-harness wiring and show what was set up
mx install claude # add the mx server to the project .mcp.json and CLAUDE.md
mx install codex  # add the mx server to CODEX_HOME/config.toml
mx install prime  # merge the mx server into the user-level agent settings.json
mx install pi     # add the project MCP entry and extension under .pi/
mx install omp    # add the extension to .omp/extensions
```

The tools are `spawn_worker`, `wait_workers`, `list_workers`, `read_worker`,
`message_worker`, `message_parent`, `message_children` and `set_worker_status`.
`spawn_worker` records the calling worker as the parent, which is what draws the
tree. Its schema carries every argument the CLI accepts — `name`, `task`,
`harness`, `directory`, `sandbox` and `mx_tools` — so a caller can select a
sandbox profile or narrow a child's tool policy without leaving the tool.

Each harness gets the mechanism that fits it best. None of them loses its
built-in subagents:

| Harness | Integration | Built-in subagents |
|---|---|---|
| Claude Code | MCP stdio via per-worker `--mcp-config` + `--strict-mcp-config` | untouched |
| Codex | MCP stdio via `-c mcp_servers.mx=...` | untouched |
| Prime Agent | `mcpServers.mx` in `$PRIME_AGENT_CODING_AGENT_DIR/settings.json` | untouched |
| Pi | project `.pi/mcp.json` plus a session extension loaded with `-e` | untouched |
| OMP | native TypeScript extension loaded with `-e` | untouched |

OMP gets a native extension because it runs extension tools in-process: exact
names such as `spawn_worker`, no JSON-RPC bridge, and no prefixed `mcp__` name.
The five mutating mx tools keep their real tier (`exec` or `write`) and also
declare `policy: "allow"`, so a headless worker with
`tools.approvalMode: always-ask` can still use them without a dialog.
`list_workers`, `read_worker` and `wait_workers` stay at the `read` tier. Codex
has no equivalent extension API for tools, so MCP stdio is its native surface;
the launch adds `tool_timeout_sec` and an `enabled_tools` allowlist.

`spawn_worker` accepts any harness name configured in `.multiplexeur/config.toml`,
so aliases such as `prime-fast` or a project-specific wrapper work the same way
as the built-in names. Omit it to use `general.default_harness`.

Workers started through mx never depend on those installs: Claude gets a private
JSON file under `.multiplexeur/mcp/` carrying the worker's own name in argv,
because Claude does not guarantee that an MCP child inherits the worker's
environment. Prime ignores project-scoped `mcpServers` by design, so all Prime
workers share the one user-level entry; each launch still reports its own
identity and project through `MX_AGENT`/`MX_PARENT`/`MX_PROJECT` environment
references, which Prime resolves from the worker's environment.

The Codex and Prime installs live in *user-level* files (a machine may have one
of each), so those entries never pin a project root: Codex hands the stdio child
the working directory of the session that started it, and `mx mcp` walks up to
the nearest project from there. Pinning a root in a global file would send every
Codex or Prime session on the machine — in any project — to the registry of the
directory where `mx install` first ran.

`mx install omp` writes `.omp/extensions/mx-omp.ts` in the project. `mx install
codex` writes the `[mcp_servers.mx]` table and `developer_instructions` into
`CODEX_HOME/config.toml` (usually `~/.codex`). `mx install claude` merges the
server into the project `.mcp.json` and appends the worker notes to `CLAUDE.md`;
`mx install prime` merges it into the user-level agent `settings.json` without
touching the user's models, packages or UI settings. `mx install pi` writes the
project `.pi/mcp.json` and extension.

State lives in `.multiplexeur/workers/*.json` and is intentionally simple to
inspect and to commit or ignore as you prefer. A killed worker keeps its record
so its task and session name remain readable; `mx worker kill NAME --forget` removes it.

The tmux `return_key` is bound globally for the current tmux server. Set it to
an empty string to leave your key bindings alone.

## Commands

```
mx                             dashboard
mx init                        write config and orchestrator notes
mx worker list [--json]        list workers
mx worker spawn ...            start a worker session
mx worker open NAME            jump to a session
mx worker send NAME TEXT       send a prompt
mx worker capture NAME [--lines N] [--json]
mx worker inbox [NAME] [--all] [--json] [--since CURSOR] [--reset]
mx worker status NAME STATE    running|waiting|done|error|paused|killed
mx worker wait [NAME...]       wait for workers to finish
mx worker restart NAME [--fresh]
mx worker kill NAME [--forget]  close it; --forget deletes the record
mx back                        return to the orchestrator
mx doctor                      check tmux, harnesses and state
mx sandbox --help              how [sandboxes.NAME] profiles work
mx orchestrator-prompt         print the notes intended for your orchestrator
```

Every command answers `--help` with its own page, and `mx help COMMAND` prints
the same text. Those pages are the authoritative interface: they list the
exact options and name the capabilities that are not implemented yet, so an
agent never has to read mx's source tree to find out whether a flag exists.

The older top-level commands (`mx spawn`, `mx list`, `mx kill`, ...) remain
available as aliases.

Run `mx doctor` first when something does not start; it checks tmux, every
configured harness, and the number of live sessions.

