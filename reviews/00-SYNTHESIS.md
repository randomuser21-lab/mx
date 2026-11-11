# Review — multiplexeur (`mx`), 8-slice synthesis

Method: one scout sliced the tree into 8 independent briefs (`reviews/brief/01..08`), 8 codex
workers reviewed one slice each in its own tmux session, then every claim that changes a
decision was re-checked against the source or re-run live by the orchestrator. 43 tests pass
(`cargo test --offline`: 29 unit + 14 integration, 0.3 s); the review is about what the tests
cannot see.

## Verdict

The core design holds up: exact-match tmux targeting everywhere, single-pass placeholder
expansion, atomic registry writes, cascade kill deepest-first, and a TUI that sanitises every
record-derived string. What is broken is the *seam* between mx and its consumers — the MCP
transport, the shipped codex configuration, the launch path's argv handling, and the
server-wide tmux state mx mutates without asking. Three defects stop the advertised workflow
outright; four more destroy state.

## P0 — the advertised workflow does not run

### P0-1 `tools/list` is invalid JSON, so no MCP client can discover mx
`src/mcp.rs:336-348` returns pretty-printed text; the framing at `src/mcp.rs:36-48` writes one
`\n` per response and joins nothing, so every response is line-delimited.

```
$ printf '%s\n' '{"jsonrpc":"2.0","id":2,"method":"tools/list"}' | ./target/debug/mx mcp
→ 10 non-empty lines; json.loads of line 1:
  Expecting value: line 1 column 44
```
Whole payload parses only when concatenated. `src/mcp.rs:353-357` parses `tools_json()` itself,
so the unit test passes while every real client fails at discovery. **Verified by execution.**
Fix: compact the JSON on one line and assert line count = 1 in the test.

### P0-2 The codex harness mx generates stalls on its first shell command
`src/config.rs:95-102` defaults codex to `args: vec![]`, and `default_config_text`
(`src/config.rs:721-767`) writes `args = []` into every generated project config. Codex then
asks "Would you like to run the following command?" and waits.

**Observed in this very run:** 8 codex workers, one per slice, all sat at `Working` for ~11
minutes with zero files written and zero output; `mx worker capture` showed the approval prompt
in each pane. Adding `args = ["-a", "never", "-s", "workspace-write"]` and `mx worker restart`
made all 8 proceed immediately. Impact: the flagship harness is unusable out of the box, and the
failure is silent — the worker looks busy, not blocked. Fix: ship non-interactive codex args by
default (or a `--non-interactive` preset), and have `doctor` warn when a harness's flags leave it
prompting. **Not found by any of the 8 slices; found by operating them.**

### P0-3 One deeply nested file in `workers/` aborts every command
`src/registry.rs:388` — `JsonParser::value` recurses through `array`/`object` with no depth
counter; `Json::parse` (`src/registry.rs:318-323`) sets no budget.

```
$ python3 -c "n=20000; open('.multiplexeur/workers/deep.json','w').write('['*n+']'*n)"
$ mx --root R --socket S worker list
thread 'main' (859281) has overflowed its stack
fatal runtime error: stack overflow, aborting      # exit 134
```
Bisected by the slice author: debug aborts at 14 970 brackets, release at 74 843 (~550 B/frame).
Blast radius: `doctor`, `spawn`, `kill --forget` — the documented recovery path for a bad record
(`src/worker.rs:337-341`) — plus the TUI and MCP `list_workers`. Contrast: a *truncated* file is
skipped cleanly (`src/registry.rs:97-99`), so parse errors are tolerated but recursion is not.
**Verified by execution.** Fix: thread `depth: usize`, return `Err` past 64; existing `let Ok(..)
else { continue }` then handles it.

### P0-4 A harness that dies instantly is reported as a successful launch
`src/tmux.rs:145-184` polls `list-panes -F '#{pane_dead}'` up to 6 times with 10/20/40/80/160 ms
backoff, but `src/tmux.rs:160-162` breaks out of the loop on the **first** `dead == 0` reading.
`remain-on-exit on` takes a few ms to apply, so the first poll always sees `0` and the loop exits
before the harness has had time to fail. The `harness exited immediately in …` error at
`src/tmux.rs:166-181` is therefore unreachable for exactly the case it was written for.

```
$ printf '[harnesses.fake]\ncommand = "true"\n' > /tmp/pg/.multiplexeur/config.toml
$ mx --root /tmp/pg --socket pg worker spawn --name g --harness fake --task hi
mx-g  g  fake                          # exit 0
$ mx --root /tmp/pg --socket pg worker list
g   fake   exited   0s   hi            # stored status is still "running"
```
20/20 spawns of a `true` harness returned success; the same holds for `/bin/false`,
`/tmp/pv/nosuchbin` (`pane_dead=1 status=127`) and a full command line that cannot exec. Wall
time 96-98 ms — the loop exits on the first iteration, before any backoff. The record is written
`status: "running"`, so `list` only shows `exited` because it infers from the pane; `read_worker`
and `status` report `running` forever (this is the same surface as P1-5's missing reconcile).
**Verified by execution on 4 harness forms + 20 repetitions.** Fix: poll until `dead` is observed
or a deadline elapses (do not break on the first live sample), and treat `pane_dead=1` at any
point in the window as failure.

## P1 — state is destroyed or the wrong object is acted on

### P1-1 `restart` kills the session before validating its replacement
`src/worker.rs:250-256` kills `old.session`, then `respawn_record` validates dir and harness
(`src/worker.rs:269-280`) and only re-saves the record on failure (`:297-302`). Move the
directory or remove the harness, then restart: the running worker is gone and only a record
remains. Fix: validate and resolve first; or start a temp session and swap.

### P1-2 `restart` reparents to the caller, creating a cycle that inverts `kill`
`src/worker.rs:141-146` — `parent` falls back to `env::var("MX_AGENT")` whenever
`request.parent` is empty, and only self-parenting is filtered. Restarting a root from inside its
child writes `root.parent = child`. `mx worker kill child` then also kills `root`; `depth_of`
silently stops at 64 hops (`:36-45`), `descendants` at 1000 (`:372-377`). Fix: keep an explicit
"no parent" distinct from "inherit", and reject a parent that is a descendant of the worker.

### P1-3 tmux format injection, and a live stale binding proving two slices at once
`src/worker.rs:207-219` splices the orchestrator straight into the status bar;
`src/tmux.rs:195-207` hands it to `set-option -a status-right`, where tmux expands `#()` with
`/bin/sh`. `src/tmux.rs:215-223` then binds `prefix KEY` **server-wide** with no existence check.

**Observed:** `tmux set-option -t '=mx-review:' status-right '#(touch /tmp/PWN9)'` on an attached
session created the file — `#()` execution is real, not theoretical. The orchestrator name is not
user-typed: `orchestrator_session()` (`src/worker.rs:406-420`) falls back to
`tmux display-message -p '#S'`, so *any* session name becomes the payload, and
`MX_ORCHESTRATOR` is inherited from whichever harness launched mx.

**Left in live state by one slice's probe, found during synthesis:**
```
bind-key -T prefix O  switch-client -t =mx-\033[2Jpwn
```
A worker spawned with an escape sequence in the orchestrator name permanently rewrote the
server-wide `prefix O` binding — pointing at a session that no longer exists, with an ESC in the
target. Both `bind_return_key` overwriting a user binding *and* unsanitised escape injection, in
one artefact. It also shows the binding is never undone on kill, so stale global keys accumulate.
Orchestrator action: unbound and restored `prefix O` to `=mx-review`. Fix: `#{l:...}` literal
modifier + escape `#`; refuse control bytes in `orchestrator_session`; `list-keys` before
binding; unbind on kill.

**Re-verified independently, including the fallback branch (which the first synthesis got half
right).** Two channels reach `status-right` with a `#()` payload; the fallback needs care:

- `MX_ORCHESTRATOR='#(touch /tmp/fmtinj2/PWNED_STATUS)'` → `status-right "  mx | prefix O returns
  to #(touch /tmp/fmtinj2/PWNED_STATUS)"`; after one pty attach the file exists.
- Same via `config.toml` `orchestrator_session` → file exists.
- **Fallback branch** (`MX_ORCHESTRATOR` unset, `orchestrator_session()` falls through to
  `tmux.current_session()` = `display-message -p '#S'`): a tmux session *created with*
  `-s 'victim##(touch /tmp/fd/PF)'` stores the literal name `victim#(touch /tmp/fd/PF)`;
  `display-message -p '#S'` returns it **unexpanded**, mx writes it into `status-right`, and the
  first attach of the worker creates `/tmp/fd/PF`. So any session name — including one an
  attacker or a careless script creates — is a payload.
- A name given as `-s '#(touch /tmp/zz2)'` (single `#`) is **not** stored: tmux expands it at
  creation time and the session becomes the empty string, so that spelling produces no file.
  Escaping the `#` as `##` is what carries it through. Do not "reproduce" with a single `#` and
  conclude the channel is dead.
- `#()` fires only when a client renders the status line. `set-option` alone,
  `display-message -p '#(…)'`, `list-sessions -F`, `capture-pane` and a client-less server do
  not fire it. `run-shell`/`if-shell` fire unconditionally. `tmux -V` 3.8.



### P1-4 The "safe command" tail scan retargets a real `--root`/`--socket`
`src/main.rs:86-124` re-scans the tail of listed commands (`spawn` at `:95`, `worker
spawn|new|start` at `:100`).

```
$ mx --root /tmp/sp13 --socket sp13probe worker spawn --name r2 --task fix --root /tmp/sp13alt
exit 0; record landed in /tmp/sp13alt/.multiplexeur/workers/, not /tmp/sp13
```
A task whose text contains a bare `--root` or `--socket` token silently moves the worker to
another tree or tmux server. A quoted task is safe, which is why it looks fine in casual use.
`back` is not in the list, so `mx back --socket zz` treats `zz` as the session name while
`doctor --socket zz` honours it. **Verified by execution.** Fix: delete the tail scan; options
apply pre-command only (`src/main.rs:260-262`).

### P1-5 `RegistryLock` is taken at exactly one call site
`src/registry.rs:51-52` promises a lock "around read-modify-write sequences"; `lock()` is called
only from `worker::spawn` (`src/worker.rs:97`). Unlocked: `set_status` (`src/worker.rs:398-402`),
`cmd_send` (`src/main.rs:587-590`), `kill` (`:356,:358-361`), `respawn_record` (`:282,:300`), and
the MCP paths that funnel into them. Two concurrent writers lose the earlier update —
reproduced deterministically 5/5 with two threads; the final record kept `status=running
updated=100` over `status=done updated=200`. Bytes are never torn (writes are atomic renames),
so this is lost-update, not corruption: `mx send` can erase a concurrent `done`, a restart can
resurrect `killed`. Fix: `registry::lock` across each read-modify-save; flock dies with the
process, so it costs one syscall.

### P1-6 A paste in the dashboard deletes or restarts workers without confirmation
`src/term.rs:36-50` never emits `\x1b[?2004h` (`grep -n 2004 src/*.rs` → no matches) and
`next_key` has no paste mode, so pasted bytes are keystrokes. On the real parser + `handle_key`:
`Xy` → `Delete(victim)`; `fix X/Y` → `Kill(victim)`; `rg -n 'x' src` → `Restart(victim)`.
`ConfirmDelete` accepts `Y` (`src/tui.rs:1235`), `ConfirmKill` accepts `Enter` (`:1223`), and
`r` → `Action::Restart` with **no** dialog at all (`src/tui.rs:1192-1195`) while the equally
destructive `x`/`X` do prompt. **Verified against source.** Fix: enable bracketed paste, drop
`ESC[200~..ESC[201~` bursts, and route `r` through a `ConfirmRestart`.

### P1-7 The header prints raw escapes from an unvalidated path and name
`src/tui.rs:200-225` formats `app.orchestrator` and `shorten_path(&app.root…)` with no
`display_safe`; `src/util.rs:378-398` only clips, and `visible_width` ignores `ESC[`, so the
payload costs 0 columns and the layout never notices. Sources are untrusted: `--root`, cwd, and
`$MX_ORCHESTRATOR`. `\x1b[2J` blanks the dashboard every frame; `\x1b]0;…\x07` retitles the
window. Every other render path is sanitised — this is the single hole in an otherwise correct
audit (`reviews/06-tui-term.md` has the full table). Fix: sanitise both fields in `draw_header`.

## P2 — correctness and honesty

| # | finding | file:line | evidence |
|---|---|---|---|
| P2-1 | `capture` returns `Ok("")` on failure; list readers return `Vec::new()`; `session_live` returns false → a dead socket renders every worker as `exited` | `src/tmux.rs:324-340,345-365,82-92` | only spawn errors propagate via `?`; `src/main.rs:797-811` shows the result |
| P2-2 | CLI `capture` gates on `session_live` (false when `pane_dead=1`) but MCP `read_worker` gates on `has_session` → the crash log `remain-on-exit` preserves is unreachable from the CLI | `src/main.rs:605-607` vs `src/mcp.rs:190` | fake-tmux repro with `pane_dead=1`: CLI "not running", MCP returns the output |
| P2-3 | `done` is not terminal: `status running` on a `done` record plus a dead session makes `restore` relaunch a finished worker | `src/worker.rs:389-403`, `:321-323` | repro: spawn → done → running → kill session → `mx restore` |
| P2-4 | `atomic_write` creates the temp with `File::create` and renames, so target mode is lost | `src/util.rs:438-464` | 0600 record became 0644 after `mx worker status NAME done`. **Verified** |
| P2-5 | Session slugs: 16-bit suffix added only on truncation, so separator folding collides | `src/worker.rs:55-63`, `src/util.rs:36-59` | `auth_tests` / `auth.tests` / `auth tests` → `mx-auth-tests`; `日本語` / `кириллица` → `mx-agent`; 48-char pair → same `-1ee1` |
| P2-6 | `command` is quoted as one executable, so "a full command line" (README:94) cannot exec, while `first_token` (`src/util.rs:422-429`, whitespace + quote trim) makes `doctor` report it ok | `src/config.rs:315-319`, `src/main.rs:434,718` | `command="fakeharness --always-approve"` → argv `['fakeharness --always-approve' 'hi']` → exit 127; `doctor` says ok. Found independently by 3 slices |
| P2-7 | Config parser boundary bugs: backslash before the closing quote yields a different value silently; an apostrophe in a bare value swallows the comment; nested arrays flatten to one item; `\uXXXX` is not decoded; duplicate keys overwrite; text after a header is discarded | `src/config.rs:610-660,465-476,668-720,369-391` | `command = "abc\"` → `abc\` (no error); `prompt = fix it's bug # note` keeps `# note`. **Both verified** |
| P2-8 | OMP `message_children` parses `{workers:[…]}` but the CLI emits a **bare array**, so it always reports "no children"; `message_parent` sends to `""` when `MX_PARENT` is unset | `tools/mx-omp.ts:197-207`, `:173` | `mx worker list --json` → `[{"name":"review",…`. **Verified** |
| P2-9 | `install codex` appends `developer_instructions` at EOF, so a later `[history]` table captures the key; `toml_string` escapes only `\` and `"`, so a root with a newline breaks the file | `src/mcpconfig.rs:186-215,154-156` | tomllib shows `history.developer_instructions` |
| P2-10 | `write_instructions` needs *both* markers, so a lone `<!-- mx:begin -->` duplicates the block | `src/mcpconfig.rs:53-63` | two begin blocks after one run; the test starts clean so it cannot see it |
| P2-11 | `cmd_list` and 4 other sites print untrusted name/task raw | `src/main.rs:476-486,438-439,654,692-694,723-726` | `\u001b[31mred` in a task reaches the terminal; `sanitize_terminal_text` is already used at `src/main.rs:609` |
| P2-12 | A task starting with `-` is appended as the final argv with no `--`, so it is parsed as a harness flag | `src/config.rs:333-336` | `--task '--dangerously-skip-permissions …'` → `claude: unknown option`; `--task --help` opens help |
| P2-13 | Non-UTF-8 argv panics; a non-UTF-8 working directory becomes an empty `-c` (tmux then uses its own cwd) | `src/main.rs:61`, `src/worker.rs:160,180,203` | exit 101 with a backtrace; `[respawn-pane] … [-c] []` |
| P2-14 | `install` reads only `args.first()` and silently ignores every other token, so any unknown flag (including `--dry-run`) is treated as consent to write. Unlike `spawn`, which rejects unknown options | `src/main.rs:358-381` | `mx install codex --dry-run` rewrote the real `~/.codex/config.toml` (command → target/debug/mx, root → the probe root) and exited 0. **Verified; config restored from backup** |

## P2 — documentation drift (all verified against source)

| README claim | reality | where |
|---|---|---|
| `command` may be a full command line | quoted as one executable | `README.md:94-95` vs `src/config.rs:315-319` |
| Six MCP tools | eight served (adds `message_parent`, `message_children`) | `README.md:188-190` vs `src/mcp.rs:342-343` |
| MX files are project-local; `mx` writes nothing into `~/.codex` | `install codex` writes `CODEX_HOME/config.toml`; `install omp` writes `.omp/extensions/`, not `.multiplexeur/omp/` | `README.md:206-209` vs `src/mcpconfig.rs:177-228` |
| Rust 1.70+ | `File::lock` is stable in 1.89 | `README.md:30` vs `src/registry.rs:66` |
| status states `running/waiting/done/error/paused` | `killed` also accepted | `README.md:229` vs `src/main.rs:640` |
| Commands block | omits `mcp`, `install`, `restore`, `config`, `tui` | `README.md:219-235` vs `src/main.rs:146-223` |
| `mx delete` exists | `mx worker delete` only | `README.md:237` vs `src/main.rs:177-185` |
| TUI keys `n r d p x X q` | also `o g G Delete`, and `r` is undocumented as destructive | `README.md:42-45` vs `src/tui.rs:1178-1240` |
| restore recreates "parents first" | sorts a *stored* `depth`, not live links; a child of a `done` parent restores alone at depth 0 | `README.md` vs `src/worker.rs:314-315` |

## P3 — latent, low impact

- Oversized spawn: a transport failure (E2BIG) inside `respawn-pane` returns before the
  kill-on-failure branch, leaving a live untracked session that burns the name until manual
  `tmux kill-session` (`src/tmux.rs:129-141`, `src/worker.rs:203-204`). No size check on the MCP
  path (`src/mcp.rs:117-134`).
- SIGTERM/SIGQUIT skip `Drop`: raw mode and the alternate screen survive (`src/term.rs:112-118`);
  `raw` is set even when `stty` fails (`:52-58`); no signal handler anywhere.
- `wrap` mixes byte and char offsets for indentation, duplicating task text
  (`src/tui.rs:1109-1112`); `clip`/`pad_right` disagree with `display_width` on VS16 and flag
  pairs, so list rows overflow into the preview column (`src/util.rs:340-362` vs `:271-318`).
- Preview capture and status refresh run inline with no timeout; a wedged tmux freezes input
  (`src/main.rs:891-930`), plus a `stty size` fork ~20×/s (`src/term.rs:99-110`).
- A lone `ESC` is returned immediately, so a split arrow key cancels the new-agent form
  (`src/term.rs:228-231`).
- `remain-on-exit` failure is ignored (`src/tmux.rs:116`), disabling the crash log silently.
- Error classification parses English stderr (`can't find session`, `no server running`) and
  `kill_session` treats "already gone" as success (`src/tmux.rs:68-75,263`).
- `mx init` overwrites a config that fails to load (`src/main.rs:396-406`) — with strict
  unknown-key errors, one typo plus one `init` loses the file (a backup is kept).
- Dead/duplicated: `harness_kind` in two places (`src/main.rs:379-387`,
  `src/mcpconfig.rs:144-152`), unused `_cfg` in `enter_agent` (`src/main.rs:779`),
  `Json::Bool` with no reader (`src/registry.rs:395-400`).

## What the 8 slices got right (kept, no action)

Exact-match targeting at all 18 tmux call sites (no bare prefixes anywhere, so `mx-a` vs `mx-ab`
cannot cross); `expand` is genuinely single-pass, so `{task}` = `document {dir}` stays literal;
`shell_quote` neutralises `;`, `$( )`, backticks and newlines (probe: `a; touch /tmp/P1` arrived as
one argv, no file created) — tmux *does* run its command through a shell (`default-shell=/usr/bin/zsh`,
verified: unquoted `echo A; touch /tmp/injA` created the file, the `shell_quote` form did not), so
quoting is the only thing preventing injection and it holds; `atomic_write`'s temp is
pid+24-bit-random with fsync before rename and a parent dir fsync after (no torn writes, no
truncation window); `tree_order` terminates on cycles; `json_string` escapes all `< 0x20`;
`find` re-checks the name so the 64-bit file stem cannot alias; kill cascades deepest-first;
`Display`/`Drop` restores the terminal on panic and on normal exit.

## Contradiction to record: the "empty capture for full-screen harnesses" bug does not exist

Slice 3 was briefed on a report that `mx worker capture` returns nothing for full-screen
harnesses. It does not reproduce: on the live socket `capture-pane -p -J -t '=mx-rev1:' -S -30`
returned 24 lines (18 alphanumeric), `-a` returned the same 24, and `list-panes -a` showed
`alt=1 dead=0 hist=0` for all eight workers. Why: `src/tmux.rs:324-340` already captures plain
first and falls back to `-a`, with a comment saying exactly that. The slice correctly reported
this as stale rather than inventing a bug — worth keeping as the pattern for the remaining
"known bug" folklore in the repo.

Two further claims were *not* reproducible in this environment and are recorded as
documented-but-unproven, not as findings: `#()` execution at *format-expansion* time did not fire
on a detached session (`display-message -p '#(touch …)'` returned empty, no file), although it
does fire for an attached session's `status-right` (P1-3) and `run-shell` works unconditionally.

`set-environment MX_AGENT -u` **settled**: tmux assigns the literal value `-u` and does not unset
(`show-environment` → `MX_AGENT=-u`; `--` is rejected: `too many arguments (need at most 2)`).
Reproduced through mx with `MX_ORCHESTRATOR='-u'` and `'--t'`: the session carries
`MX_ORCHESTRATOR=-u` / `MX_ORCHESTRATOR=-t`, worker spawns fine. So slice 2's F7 is not a finding
— the last positional is always the value. Related: harnesses have **no configurable env** at all;
`[harnesses.echo.env]` is rejected with ``unknown key `-u` in harness `echo.env` (known: label,
command, args, prompt, brief_args)``, so the eight `MX_*` variables in `src/worker.rs:189-202` are
the entire injection surface for a session.

## Coverage cross-check (10 modules × 8 slices)

Mentions of each source file per report — every module is owned by at least one slice, and the
two heaviest files are covered by the slices built for them:

| module | lines | fn count | slices mentioning it |
|---|---|---|---|
| `src/tui.rs` | 1370 | 51 | 06 (×9), 03 (×1), 08 (×0) |
| `src/main.rs` | 1101 | 28 | 03 (×5), 05 (×5), 02 (×3), 07 (×3), 01 (×2), 06 (×2) |
| `src/config.rs` | 954 | 28 | 01 (×11), 02 (×2), 06 (×1), 08 (×1) |
| `src/registry.rs` | 600 | 32 | 05 (×3), 07 (×1) |
| `src/worker.rs` | 477 | 15 | 03 (×5), 04 (×5), 05 (×5), 02 (×3), 06 (×2), 08 (×1) |
| `src/util.rs` | 474 | 26 | 06 (×4), 08 (×4), 05 (×1) |
| `src/tmux.rs` | 416 | 20 | 03 (×17), 02 (×2), 04 (×1), 06 (×1), 08 (×1) |
| `src/mcp.rs` | 392 | 16 | 05 (×3), 07 (×3), 04 (×2), 03 (×1) |
| `src/term.rs` | 370 | 20 | 06 (×4) |
| `src/mcpconfig.rs` | 302 | 13 | 07 (×2) |

The split held: no module orphaned, no slice reviewing another's territory. The two thin spots are
`src/mcpconfig.rs` (only slice 07) and `src/term.rs` (only slice 06) — both small files with a
single natural owner, and both produced findings (P2-9/P2-10 and P3's raw-mode items
respectively). The empirical proof the split was right: the defects that actually stop the tool
(P0-1 framing, P0-3 depth, P0-4 liveness poll, P2-14 flag swallowing) all came from *executing*
the binary, not from reading a module in isolation — every P0 was found by whoever was driving
`mx`, which is why the verification pass mattered more than better slicing would have.

## Fix order

1. **P0-1** one-line compaction + a line-count assertion — unblocks every MCP consumer.
2. **P0-2** ship non-interactive codex args — unblocks the flagship harness; add a `doctor` warning.
3. **P0-3** depth counter in the parser — stops a single file from bricking the CLI.
4. **P0-4** stop breaking the liveness poll on the first live sample; honour `pane_dead=1` at any
   point in the window — a harness that cannot start must not report success.
5. **P1-1/P1-2** validate before kill; explicit "no parent" — stops destroying running workers.
6. **P1-4** delete the tail scan — stops silent retargeting.
7. **P1-5** take the lock in the five unlocked mutators — cheap, removes lost updates.
8. **P1-3/P1-7** sanitise the orchestrator and root, `#{l:}`, check `list-keys` first.
9. **P1-6** bracketed paste + confirm on `r`.
10. **P2-5/P2-6/P2-7** slugs, `command` handling, parser boundaries — one config module pass.
11. **P2-14** make `install` reject unknown flags (`--dry-run` included) — a typo must not write.
12. Everything in the P2 table, then the docs pass (the drift table is a single README rewrite).

## State left behind

- 8 reports in `reviews/01..08`, briefs in `reviews/brief/`, this file.
- Workers `rev1`..`rev8`: `done` (all). Registry records retained.
- Probe leftovers removed: `reviews/_probe.txt`, `reviews/_codex_probe.txt`, `.mxreview-tmp/`,
  `.tmp-review/`, 6 trailing newlines in `AGENTS.md`, and one global tmux binding overwritten by a
  slice's probe (restored to `switch-client -t =mx-review`).
- **One intentional config change:** `.multiplexeur/config.toml` `[harnesses.codex]` now carries
  `args = ["-a", "never", "-s", "workspace-write"]`. Without it every codex worker stalls (P0-2).
  This is the fix the report recommends shipping by default; revert it only together with P0-2.

## Orchestrator re-verification (second pass)

Everything in this file was already slice-reported; the entries below were re-run live by the
orchestrator, and three of them changed the verdict.

**Confirmed by execution:** P0-1 (11-line tools/list, 13 `rmcp_client` WARN rows in
`~/.codex/logs_2.sqlite`), P0-2, P0-3 (14 970/74 843 brackets), P0-4 (20/20 instant-death spawns
return success), P1-2 (`root parent 'kid' depth 2`, then killing `kid` killed `root`), P1-3
(three channels, incl. the `##`-escaped fallback), P1-4 (`--root` retargets *and* truncates the
stored task), P1-6, P1-7, P2-4, P2-5, P2-9, P2-10, P2-12, P2-14.

**Two corrections made during that pass:**
1. P1-3's fallback branch was first reported as non-injectable. Wrong: a session created with
   `-s 'victim##(touch …)'` stores the literal payload and `display-message -p '#S'` returns it
   unexpanded, so it reaches `status-right` unchanged. A *single* `#` is expanded at session
   creation and cannot carry a payload — that spelling is what produced the false negative.
2. P0-4 and P2-14 did not exist in the first synthesis: both were found while probing something
   else (`--dry-run` was assumed to exist because `install` ignores unknown flags).

**Not a finding:** `mx worker capture` works fine on the codex panes used here. The "empty capture
for full-screen harnesses" claim from an earlier session does not reproduce; see the section above.

