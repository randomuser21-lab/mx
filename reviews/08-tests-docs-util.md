# Review — tests, docs, utils

## Verdict

The suite proves the CLI lifecycle; it does not prove the tmux layer the README sells. The fake tmux
(tests/integration.rs:29-41) implements 7 of the 18 subcommands the binary calls and exits 0 for the
rest, so remain-on-exit, the return key, switch-client and send are unobservable. 43 tests pass in
~0.3 s, but the integration half is not hermetic: it merges the developer's real
~/.config/multiplexeur/config.toml and rewrites a project found through MX_PROJECT, and its collision
test passes only because the chosen names happen to hash apart. Two defects reproduce outside the
suite: long names collide on session names, and README's full-command-line form cannot spawn.

## Test suite reality

| area | tested? | can fail? | gap |
|---|---|---|---|
| spawn/list/kill/status/restart | yes (137-264) | yes, argv text | set-option effects ignored |
| capture | yes (175-177) | no | canned string (line 38) |
| restore | yes (343-367) | partly | sessions file; restore_on_start untested |
| delete cascade | yes (267-296) | weakly | parent_env discarded (272,280) |
| install codex/omp | yes (299-340) | yes | one path; merges untested |
| doctor | failure only (419-431) | yes | happy path, spaced paths (3) |
| send / send_text | no | - | multiline paste path uncovered |
| remain-on-exit, bind-key, switch-client, -L | no | - | fake no-ops (line 40) |
| TUI run_tui/handle_action/render | helpers (tui.rs:930-985) | - | no end-to-end keys |
| mcp server | init/list/list (mcp.rs:349-392) | yes | spawn_worker, message_* |
| mcp install | no | - | "not supported yet" (main.rs:194) |

Weakest three: long_names_do_not_collide_on_session_names (390-402) picks a pair that does not
collide while the neighbouring pair does; spawn_list_capture_and_kill (156,177) checks a canned
string and the absence of --mcp-config, which no code path emits; the cascade test discards the env
it builds (272-280).

## Findings (ranked by severity)

### [S8-1] Long worker names collide on tmux session names
- src/worker.rs:55-62 · disambiguator is (fnv1a(name) as u32) >> 16, i.e. 16 bits · probe:
  "...shared-prefix0" and "...shared-prefix1" both map to mx-reviewer-...-shared-pre-1ec4, which the
  duplicate-session guard (101-108) refuses. Fix: full hash (as registry.rs:177-182) or 32 bits.

### [S8-2] Separator folding makes different names share a session slug
- src/util.rs:39-60 · "auth_tests", "auth.tests" and "auth tests" all slugify to "auth-tests"
  (probe); worker.rs:56-62 adds no hash because nothing was truncated · the second spawn fails at
  worker.rs:104-108 naming an unrelated worker. Fix: hash whenever slugify changed the name.

### [S8-3] first_token ignores quoting, so doctor reports a working harness missing
- src/util.rs:422-429 splits on whitespace and trims edge quotes · probe: "/opt/My Tools/claude"
  quoted yields "/opt/My" · used by which() at main.rs:434,718. With that command, doctor says
  "missing" and exits 1 while spawn runs it fine via shell_quote (config.rs:319).

### [S8-4] README promises a full command line in command, which cannot run
- README.md:94-95 vs src/config.rs:315-319 ("command is one executable, not a shell snippet") ·
  probe: build_command yields '/claude --model opus' as one word, so new_session reports "harness
  exited immediately" (tmux.rs:170-183). A documented configuration is silently unusable.

### [S8-5] The fake tmux hides 11 of the 18 subcommands the binary uses
- tests/integration.rs:29-41 implements -V, has-session, new-session, list-sessions, list-panes
  (pane_dead format only), capture-pane, kill-session; all else exits 0. src/tmux.rs also calls
  set-option (116,201), set-environment (119), respawn-pane (130), bind-key (216), switch-client
  (235,237), attach-session (250), send-keys (304,309), load/paste/delete-buffer (279,298,300),
  display-message (384,397).
- Impact: deleting remain-on-exit (116) keeps the suite green although README.md:103-104 sells it;
  return key, client targeting, send and multiline paste are untestable; the -L prefix is stripped
  (line 30) and never asserted, so project_socket (main.rs:243-253) has no test; panes()/sessions()
  (tmux.rs:343-381) pass only through the fake's sed hack.

### [S8-6] Integration tests read the user's global config
- tests/integration.rs:53-73 clears MX_* and TMUX but not XDG_CONFIG_HOME/HOME; config.rs:128-132
  always merges ~/.config/multiplexeur/config.toml.
- Impact: with global brief = false, spawn_list_capture_and_kill fails at tests/integration.rs:159;
  with the default home it passes, so the assertion tests the machine. Fix: point XDG_CONFIG_HOME and
  HOME at the temp project (also 232, 322, 334).

### [S8-7] The install tests ignore MX_PROJECT and rewrite a project outside the temp dir
- tests/integration.rs:302,318-336 run mx install with current_dir = temp project but never
  env_remove("MX_PROJECT") (Project::run does, 62-65); main.rs:307-318 gives MX_PROJECT priority over
  cwd, and mcpconfig.rs:219,239 rewrite ROOT/AGENTS.md (plus CODEX_HOME/config.toml).
- Impact: reproduced — running this suite as an mx worker rewrote this repo's AGENTS.md although
  assertions only covered the temp tree; the mx block is unchanged (one begin/end pair, 690 bytes)
  plus 6 trailing newlines my probe left. Fix: env_remove MX_PROJECT there; refuse a cwd mismatch.

### [S8-8] atomic_write drops file permissions
- src/util.rs:438-464 uses File::create, so the temp takes umask defaults · probe: 0600 becomes
  0644 (callers registry.rs:145, mcpconfig.rs:64,216,229). Fix: copy the target mode onto the temp.
  Sound otherwise: pid + 24-bit random_id (442-446), fsync, no truncation window.

### [S8-9] clip and pad_right overflow on VS16 and ZWJ clusters
- src/util.rs:340-352 clips per char, but display_width absorbs FE0F as an extra column (294-300) ·
  probe: clip(heart+VS16, 1) is width 2; clip(man+ZWJ+woman, 2) keeps a dangling ZWJ, contradicting
  util.rs:382-383; a TUI row can shift one cell.

## Docs drift table

Worst drift is the command-as-shell-line claim above; next is README.md:208 saying nothing is written
to ~/.codex while install codex writes CODEX_HOME/config.toml (mcpconfig.rs:177-217).

| documented | actual | file |
|---|---|---|
| Commands block omits mcp, install, restore, config, tui | all dispatched | README.md:219-235 vs main.rs:146-223 |
| status states running/waiting/done/error/paused | killed also accepted | README.md:229 vs main.rs:640 |
| older top-level commands "remain" | mx delete unknown; mx worker delete works | README.md:237 vs main.rs:177-185 |
| command may be a full command line | quoted as one executable | README.md:94-95 vs config.rs:319 |
| OMP file under .multiplexeur/omp/ | install omp writes .omp/extensions/ | README.md:208 vs mcpconfig.rs:223-228 |
| mx does not write into ~/.codex | writes CODEX_HOME/config.toml | README.md:208-209 vs mcpconfig.rs:177-217 |
| six MCP tools | eight served (adds message_parent, message_children) | README.md:188-190 vs mcp.rs:342-343 |
| help: capture NAME only | --lines and --json accepted | main.rs:35 vs main.rs:169-178 |
| help has no mx config | prints config and harness status | main.rs:26-58 vs main.rs:149,426 |
| Rust 1.70+ | File::lock (registry.rs:66) stable only in 1.89 | README.md:30 vs registry.rs:66 |
| AGENTS.md tool list (7 names) | matches | AGENTS.md:5-6 vs mcp.rs:342-345 |

## Dead code

- legacy_agents_dir (registry.rs:43): live, used at 72-76 and 151. Keep.
- Top-level aliases (main.rs:177-185): live but asymmetric — rm works, delete does not while worker
  has delete (169). Inconsistent, not dead.
- harness_kind duplicated (main.rs:379-387, mcpconfig.rs:144-152); enter_agent _cfg unused
  (main.rs:779); Json::Bool parsed with no as_bool reader (registry.rs:395-400).
- All util.rs functions have callers (display_safe once at tui.rs:324); parent_env
  (tests/integration.rs:272) is dead test scaffolding.

## Questions answered

1. Fake: -V, has-session, new-session, list-sessions, list-panes, capture-pane, kill-session. Binary
   adds 11 (set-option, set-environment, respawn-pane, bind-key, switch-client, attach-session,
   send-keys, load/paste/delete-buffer, display-message), so remain-on-exit, bind-key,
   switch-client, send/paste, full-screen capture and sockets are untestable (5).
2. 43 tests, 2 targets (bin unit + integration): 29 unit in 0.01 s, 14 integration in 0.27 s, all
   passing. Weakest three in the table.
3. Ranked: TUI (run_tui 823-982, handle_action 989-1100, render) and destructive keys; worker send
   (tmux.rs:270-314); mcp install and the Codex merge; mx back (658-678); doctor happy path; restore
   with live sessions / restore_on_start; orchestrator-prompt (trivial).
4. Eleven mismatches; two cost real time.
5. No. Session names lose 16-bit hash strength (1) and collide across separators (2). The registry
   file stem is safe: registry.rs:177-182 appends the full 64-bit hash.
6. Inconsistent: shell_quote is single-quote style and handles embedded quotes (util.rs:89-111;
   "a'b" -> 'a'\''b'), first_token does not parse quotes (422-429). Doc vs body: README.md:94-95 vs
   config.rs:317; atomic_write's "unique temp name" (440) overstates pid + 24 bits.
7. Unique enough; fsyncs file and dir; loses permissions (8); cannot truncate the target.
8. human_age(0) = "20768d"; future = "0s". shorten_path below max 8 hard-clips with no ellipsis,
   max 0 gives "". Width 0 gives ""; width 1 drops a wide glyph but keeps VS16 (9).
9. Nothing provably unreachable except the duplicated harness_kind and unused _cfg; legacy_agents_dir
   is live and safe to keep; the alias set is inconsistent rather than dead.
