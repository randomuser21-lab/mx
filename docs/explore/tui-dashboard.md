# tui-dashboard

## Purpose (2-4 sentences)
src/tui.rs is the entire dashboard UI of mx: an ANSI, dependency-free, full-screen view of the
worker registry with a live tmux capture preview. It renders one string per frame and turns raw
terminal keys into actions; src/main.rs owns the event loop, the 2s refresh timers and every
side effect (spawn/restart/kill/delete/attach). The dashboard is opened by running `mx` with no
arguments or `mx tui`, and quitting it with `q` leaves every worker running.

## Key files (path — one-line role)
- src/tui.rs — all rendering (render/draw_*), input mapping (handle_key), form state, wrap/status styles; 16 unit tests.
- src/main.rs — run_tui loop (1542-1708) and handle_action (1715-1847); CLI dispatch `tui|dashboard` (513).
- src/term.rs — /dev/tty raw mode, alt screen, size, KeyParser incl. bracketed-paste swallowing (219-353).
- src/registry.rs — list()/tree_order() give the dashboard its ordering (160-216, 458-486); Worker struct.
- src/worker.rs — refresh_statuses (640-720), kill/restart/set_status/spawn the dashboard calls.
- src/tmux.rs — capture-pane (301-324), panes snapshot (343-364), switch-client/attach (212-233).
- src/util.rs — display_safe/sanitize_terminal_text (135-202), char_width, display_width, shorten_path, human_age.

## Structure & entry points (file:line)
- Screen enum (tui.rs:17-23): Browse, New(NewAgentForm), ConfirmRestart, ConfirmKill, ConfirmDelete; screen_id maps them to 0..4 (154-162) so a screen change forces a full clear (main.rs:1672-1675).
- App (tui.rs:25-39): root, cfg, workers, selected, screen, preview + preview_for, toast (msg, unix secs), orchestrator, quit, size (last rendered terminal size; guards key handling).
- Field (tui.rs:41-122): char-index cursor with insert/backspace/delete/left/right/home/end/clear_line/kill_word; byte_index is O(n) per edit.
- NewAgentForm (tui.rs:124-152): name, task, harness_idx, sandbox_idx (0 = "none"), mx_tools, focus 0..4, error.
- render(app, width, height, full_clear) -> String (tui.rs:164-207): header row 1, divider row 2, body rows 3..height-1, modals, footer last (footer repainted after modals dim the screen).
- draw_header 209; footer_keys 243; draw_footer 266 (toast shares the bottom line, reserves width/3); draw_agents 382; TreeRow/tree_rows 469-510; draw_preview 512-659; draw_new_form 661-825; draw_field 827-876; draw_confirm 1181; draw_restart_confirm 1208; draw_delete_confirm 1240; dim_background 1272; draw_box 1282; status_style 1304; wrap 1316; handle_key 1370-1630; Action enum 1632-1647.
- main.rs: run_tui 1542; App init 1574-1592; Terminal::new 1593; event loop 1607-1704; handle_action 1715.
- term.rs: Terminal::new 20 (opens /dev/tty; fails "mx needs an interactive terminal" without one — verified exit 1); enter_screen 42 (\x1b[?1049h alt screen); enter_raw 58-64 (`stty raw -echo min 0 time 1`); read_input 89-95; size 102-115 (stty size, fallback COLUMNS/LINES, defaults 100x30); Key 182-207; KeyParser 210.

## Behavior & data flow (end to end)
1. `mx` (no args) resolves the project root (cwd/MX_PROJECT upward search, main.rs:689-724), loads Config, requires tmux in PATH (1549), optionally runs worker::restore when general.restore_on_start (1554-1571), loads registry::list (1572), refreshes statuses (1573) and starts the loop.
2. Loop each iteration (1607-1704): read terminal size (stty, re-render on change); if dirty or 2s elapsed, re-read the registry (max once per second, 1617-1631), refresh statuses, pick the selected worker's session and re-capture the preview when >=1.5s old or the selection changed (1635-1668); render + draw when dirty; then read input bytes. read() returns after <=100ms because of `min 0 time 1` (term.rs:62), so the loop is a ~10 Hz poll, not an event-driven one.
3. Input: a read containing exactly the Ctrl-C byte 0x03 quits immediately before parsing (1683); otherwise KeyParser::push turns bytes into Keys (bracketed pastes are discarded whole, term.rs:216-252, 340-352) and handle_key returns an Option<Action>.
4. handle_action performs the side effect and re-loads the registry; results land in app.toast, which expires when now_secs() > t+4 (1700-1703); app.quit ends the loop and restore()s the terminal (1706).
5. Preview: tmux.capture(session, 60) = `capture-pane -p -J -t =session: -S -60` with an `-a` fallback (tmux.rs:301-324); the sanitized output is cut to its last 24 lines (main.rs:1643-1651). Missing session -> "session X is not running" (1660). While preview_for != session the hint reads "loading preview", else "refreshing every 2s" (tui.rs:647-658).
6. Tree: registry::list sorts by (created, name) then reorders with tree_order so children follow parents (registry.rs:204-214, 458-486). tui.rs independently recomputes per-row depth/guides (tree_rows 477) and draw_agents uses rows[i] for worker i, so the two orderings must stay in sync.
7. Attach: Enter/o -> Action::Open. Inside tmux: switch-client to the worker's socket then quit the dashboard (main.rs:1740-1743). Outside: suspend (leave raw + alt screen), attach, resume (1744-1749).

## CLI / API surface
- `mx` (bare), `mx tui`, `mx dashboard` all call run_tui (main.rs:384, 513). `mx tui --help` prints DASHBOARD_HELP (277-282) via command_help (325).
- No dashboard-specific flags: post-command `--root`/`--socket` are only honored for safe-listed commands (405-450), and `tui` is not in that list — verified: `mx tui --root DIR` run from another cwd ignored DIR, while `mx --root DIR tui` honoured it. Use the global form `mx --root DIR tui`.
- Env: MX_PROJECT (root when no --root), MX_TMUX_SOCKET (socket), MX_ORCHESTRATOR (header + return key target). Config: general.{socket,restore_on_start,return_key,orchestrator_session,default_harness,default_sandbox}, harnesses.*, sandboxes.* (config.rs:21-45).
- On start inside tmux, general.return_key (default "O") is bound as a prefix key to switch-client the orchestrator (main.rs:1595-1600, tmux.rs:191-210); failure becomes a toast.
- Actions: Quit, Open(session), Spawn{name,harness,task,sandbox:Option<String>,mx_tools:Option<String>}, Restart(name), Kill(name), Delete(name), Status(name,status) (tui.rs:1632-1647); Spawn maps to worker::spawn with dir/resume/fresh/created/orchestrator/parent/prime_* all None (main.rs:1759-1777).
- Spawn from the form: sandbox index 0 sends Some("none") (explicit override of default_sandbox), other indices send the profile name (tui.rs:1514-1517); mx_tools text must parse via ToolPolicy::parse (1522) and blank means None = inherit (1518-1528); name must start with an ASCII alphanumeric and be unique (1529-1542).

## Invariants & gotchas (verified)
- Key gates: the whole UI is replaced by "need 48x12, got WxH" below 48x12 (tui.rs:170-179; verified at 40x10); handle_key then only accepts Esc/CtrlC/q, and q quits only from Browse, otherwise it pops the overlay (1371-1382). The New form additionally needs 50x21; below that it shows "terminal too small ... (need 50x21)" and refuses Enter/Ctrl-S (664-676, 1475-1480).
- Ctrl-C quits the dashboard from any screen when it arrives as a lone read, because main.rs:1683 checks raw bytes before the parser; handle_key's CtrlC arms (1444, 1456, 1468, 1621) are shadowed in that common case.
- Confirm dialogs: Kill and Restart confirm with y/Y/Enter, Delete only with y/Y (1439, 1451, 1463); Esc/n/N/CtrlC cancel all three. `X` (or Delete key) is delete, `x` is kill.
- Kill cascades: worker::kill closes the whole descendants subtree deepest-first and marks each record "killed" (worker.rs:855-944); Delete (`X`) also removes the records (forget=true, 935-942).
- Refresh is mostly in-memory: status rewrites to "exited"/"waiting" (worker.rs:699-717) are not saved, but Prime identity adoption inside refresh_statuses does call registry::save (worker.rs:538-565) — so the dashboard can write records during its 2s tick.
- A dead/unreachable tmux server makes tmux.panes() return an empty vec (tmux.rs:343-347) and every non-terminal worker shows "exited" — observed live in this sandbox where the project socket was unreachable.
- All external text (names, tasks, paths) is sanitized in Line::push (tui.rs:333-347) and clip_text drops control chars; regression test at tui.rs:944-970. The preview additionally goes through util::sanitize_terminal_text (main.rs:1643).
- `q` is context-dependent: in the New form it is inserted into the focused field (verified under a pty — the name field showed "q"); the form is left with Esc only.
- In the form, Enter in the task field (focus 3) inserts a newline; Ctrl-S or Enter on any other row creates the worker (tui.rs:1495-1499). h/l switch harness (focus 1) or sandbox (focus 2) instead of typing.
- The Browse footer omits working keys: p (pause), o (open, same as Enter), g/G (top/bottom), Ctrl-A/Ctrl-E, Delete (tui.rs:243-263 vs 1385-1435).
- status_style covers running/waiting/done/error/paused/killed/exited; anything else renders a muted dot (1304-1314). The list shows harness · human_age(updated); the preview shows age of created.

## Tests & verification
- `cargo test --offline --bin mx` -> 96 passed. The 16 tui::tests (tui.rs:895-1179) cover full_clear, escape-injection, screen ids, task visibility at heights 18-24, toasts at 60-120 cols, wrap indentation, delete/restart confirm flows, the tiny-screen key gate and the explicit "none" sandbox. term.rs tests cover paste splitting and split UTF-8.
- Integration (tests/integration.rs) never drives the pty dashboard; it fakes tmux with a shell stub (lines 30-59). Full suite passes (`cargo test --offline` -> 96 + 41) only with this worker's MX_AGENT/MX_TOOLS/MX_PROJECT env scrubbed; otherwise 2 mcp and 2 integration tests fail on the inherited identity (they are env-sensitive, not broken).
- Manual: run under a pty, e.g. `(sleep 1.5; printf 'q') | script -qec './target/debug/mx --root .' /dev/null`. Verified: alt-screen enter/leave, header "multiplexeur <root>", empty-registry hint panel, "need 48x12" at 40x10, `n` opens the form, `q` typed into the name field.
- This sandbox blocks tmux sockets ("Operation not permitted" on /tmp/tmux-<uid>/*), so live attach/switch-client and real capture were not exercised; those paths are read-only verified from tmux.rs:301-324 and main.rs:1725-1751.

## Facts worth putting in AGENTS.md
- `mx` bare or `mx tui` opens the dashboard; it needs /dev/tty and tmux in PATH, and refuses to start otherwise (main.rs:1542-1551; verified "mx needs an interactive terminal").
- Post-command `--root` is ignored for `mx tui`: the global form `mx --root DIR tui` is the reliable way to point the dashboard at another project (main.rs:405-450, verified).
- Keys are defined in tui.rs handle_key: browse j/k/↑/↓/g/G/ctrl-a/ctrl-e, enter or o jump, n new, r restart, d done, p paused, x kill, X/Delete delete, q quit (1385-1435); confirmations y/Y (Enter also confirms kill/restart but not delete, 1439-1472).
- `q` while the New form is open types a "q" instead of quitting; only Esc exits the form (1603-1627; verified under a pty).
- The dashboard needs 48x12 and the form 50x21; below those sizes rendering and destructive keys degrade to a single message (tui.rs:170-179, 664-676).
- The event loop is a ~10 Hz poll (/dev/tty raw with min 0 time 1, term.rs:62) that re-reads workers >=1s, renders >=2s or on any key, refreshes the preview >=1.5s (last 24 lines of a 60-line capture), and expires toasts after ~4s (main.rs:1617-1703).
- Every rendered string passes through Line::push -> util::display_safe; the injection regression test lives at tui.rs:944-970 (keep it passing when adding rows).
- Killing a worker from the dashboard or CLI closes its descendants too, deepest-first, and leaves killed records in place; only delete (`X`, --forget) removes records (worker.rs:855-944).
- The dashboard list follows registry::list's tree order (registry.rs:204-214) and tui.rs draws its own guides from the same vector; keep rows[i] in sync with worker i (tui.rs:400-438).
- Running the dashboard has write side effects: return-key binding in the current tmux server (main.rs:1595-1600) and Prime identity adoption saving records (worker.rs:564).
