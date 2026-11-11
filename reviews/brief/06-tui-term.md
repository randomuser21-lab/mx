# Slice 6 — TUI rendering, unicode width, key parsing, terminal safety

Project: `/home/user/multiplexeur` (Rust, zero third-party crates, binary `mx`).
You are a code REVIEWER. Read-only: do not edit `src/`, `tests/`, `README.md`. Your only write is your report file. You MAY compile throwaway probes in `/tmp` to test width math.

## Mission
The TUI renders *untrusted* text: worker names, task descriptions, and live pane content captured from arbitrary harnesses. Verify that (a) escape sequences cannot be injected into the dashboard, (b) width math agrees across `display_width`/`clip`/`pad_right`/`wrap`, (c) raw mode is always restored, and (d) no key sequence can trigger a destructive action by accident.

## Read first
- `src/term.rs:1-175` — `Terminal::new`, raw-mode setup, `Drop`, `stty`, `stty_size`
- `src/term.rs:176-370` — `Key`, `KeyParser` (`feed`/read loop), `utf8_len`, `map_csi`
- `src/tui.rs:1-145` — `Screen`, `App`, `Field`, `NewAgentForm`
- `src/tui.rs:145-370` — `render`, `draw_header`, `footer_keys`, `draw_footer`, `fill_line`, `Line`, `place`, `clear_row`
- `src/tui.rs:370-635` — `draw_agents`, `TreeRow`, `tree_rows`, `draw_preview`
- `src/tui.rs:635-1147` — `draw_new_form`, `draw_field`, `clip_text`, `draw_confirm`, `draw_delete_confirm`, `dim_background`, `draw_box`, `status_style`, `wrap`
- `src/tui.rs:1148-end` — `handle_key`, `Action`
- `src/main.rs:823-1101` — `run_tui`, `ActionFlow`, `handle_action` (which actions kill/delete)
- `src/util.rs:127-386` — `sanitize_terminal_text`, `display_safe`, `char_width`, `display_width`, `visible_width`, `clip`, `pad_right`

## Questions to answer with evidence (file:line)
1. Is `display_safe`/`sanitize_terminal_text` applied to EVERY string that reaches the terminal, including preview content captured from a pane? Enumerate the render paths and mark sanitized / raw. A missing one is an escape-injection bug (a task text can contain `\x1b[2J`).
2. Do `display_width`, `clip`, and `pad_right` agree for: CJK wide chars (`世`), combining marks (`e\u{301}`), ZWJ emoji (`👨‍👩‍👧`), variation selectors, and tabs? Any disagreement misaligns the agent list. Test with a small program if useful and quote results.
3. Does `wrap` break inside an escape sequence or split a multi-byte char?
4. `KeyParser`: how does it disambiguate a lone `ESC` from the start of a CSI sequence, and a `\x1b[` split across two `read` calls? Can a fast double-ESC or a pasted sequence be misread as `x`/`X` (kill/delete)? Is bracketed paste handled?
5. `Terminal::drop`: is raw mode restored on panic and on `SIGWINCH`/resize error? Is there any path (`process::exit`, `expect`) that skips `Drop` while in raw mode?
6. `handle_action` in `src/main.rs`: which keys reach destructive operations, and is there a confirmation for each? Compare against README's key table (`enter`, `n`, `r`, `d`, `p`, `x`, `X`, `q`) — any documented key missing or wired differently?
7. Preview refresh: block on capture every 2s? Can a slow/hung `tmux capture-pane` freeze the whole UI (synchronous call in the event loop)?

## Definition of a real finding
A concrete string or key sequence produced by an untrusted source (worker name, task text, pane content) that corrupts the screen, injects a control effect, misaligns a column, hides a row, or triggers a destructive action. Quote the input.

## Output
Write `reviews/06-tui-term.md`, max 110 lines:

```
# Review — TUI / terminal
## Verdict
## Findings (ranked by severity)
### [S6] Title
- file:line · input (literal, with \x escapes) · observed · impact · fix
## Sanitisation audit
| render path | source | sanitized? |
## Width probe results
(table: string | display_width | expected)
## Questions answered
```

End with `mx worker status done` from your shell. Do not modify any other file.
