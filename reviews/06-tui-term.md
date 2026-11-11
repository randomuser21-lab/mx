# Review — TUI / terminal

## Verdict
Escape injection is closed on every path that goes through `Line::push` and on the toast, but the header bypasses both and is exploitable. `Drop` restores the terminal on normal exit and on panic. The holes that remain: the header renders the root path and orchestrator name with no sanitising, so `\x1b[2J` / `\x1b]0;…\x07` from a directory name, `orchestrator_session`, or `$MX_ORCHESTRATOR` reach the terminal; bracketed paste is neither enabled nor filtered, so pasting `Xy` or `rg -n 'x' src` deletes or restarts the selected worker; width math disagrees for VS16/heart and flag glyphs, pushing list rows into the preview column; and `wrap` corrupts task text with wide-space indentation.

## Findings (ranked by severity)

### [S6-1] Header writes raw escape sequences from root path and orchestrator name
- `src/tui.rs:200-225` · input `root = "/tmp/\x1b[2Jpwn"`, or `orchestrator_session = "mx-\x1b[2Jpwn"` in `.multiplexeur/config.toml` (loaded unvalidated, `src/config.rs:155-157`, `:238` validates only `session_prefix`) · observed: `render(&app,120,30,false)` contains `\x1b[2Jpwn` (probe against the real crate). `shorten_path` returns `clip(path,max)` untouched when the path fits (`src/util.rs:366-368`); `right` is never passed through `display_safe`.
- source is untrusted: `MX_ORCHESTRATOR` is inherited from whichever harness launched `mx` (`src/worker.rs:432-436`), and `mx --root DIR` / cwd come from the filesystem. Impact: `\x1b[2J` blanks the dashboard every frame, `\x1b]0;owned\x07` retitles the window (confirmed in-frame), `\x1b[?7h` re-enables autowrap mid-frame. `visible_width` (`src/util.rs:320-338`) skips `ESC[…` so the injection costs 0 columns and the layout math never notices.
- fix: run `display_safe(…, false)` over `app.root.display()` and `app.orchestrator` in `draw_header` (or give `fill_line` a sanitised input), and reject control bytes in `orchestrator_session` during `Config::validate`.

### [S6-2] Pasted text triggers destructive actions; bracketed paste is not enabled
- `src/tui.rs:1204-1240`, `src/term.rs:41-46`, `src/term.rs:222-289` · input: paste `Xy`, `fix X/Y`, or `rg -n 'x' src` while a worker is selected · observed on the real `KeyParser`+`handle_key`: `Xy` → `Delete(victim)` (the `X` opens the dialog, the `y` confirms); `fix X/Y` → `Kill(victim)`; `export X=1\nrm -rf /tmp/X` → `Kill(victim)` plus two `Restart(victim)`; `rg -n 'x' src` → `Restart(victim)`. `xy` gives `Kill(victim)`; `d` marks done, `q` quits. `enter_screen` never emits `\x1b[?2004h` and `next_key` has no paste mode, so every pasted byte is a keystroke.
- Impact: one paste of copied task text can permanently delete the selected worker, with no deliberate confirmation; `ConfirmDelete` also accepts `Y` (`src/tui.rs:1235`) and `ConfirmKill` accepts `Enter` (`:1223`), so a pasted line ending in `y` is enough.
- fix: enable bracketed paste (`\x1b[?2004h`/`h`…`l` in `enter_screen`/`leave_screen`), swallow everything between `ESC[200~` and `ESC[201~`, and ignore `x`/`X`/`r`/`d`/`p` inside a paste burst (or require 50 ms of quiet before accepting the `y`).

### [S6-3] `clip_text` and `display_width` disagree on VS16 and flag glyphs, so list rows spill into the preview
- `src/tui.rs:797-810` vs `src/util.rs:197-268,271-318` · input: worker name `❤️❤️…` (30 × `U+2764 U+FE0F`) or preview line of the same · observed: `char_width('❤')=1`, `char_width(U+FE0F)=0`, but `display_width("❤️")=2`. `clip_text(name,41)` returns 41 glyphs measuring 82 columns; the rendered row measured **71 columns inside the 46-column list box** and a preview row measured **89 inside 50**. `clip("🇫🇷",1)="🇫"` still measures 2; `pad_right(s,1)` pads on top of that.
- Impact: rows overwrite the gutter and the first columns of the preview, and `Line::used` (incremented from `display_width`, `src/tui.rs:333`) desynchronises from the clip budget, so the right-hand `harness · age` column is pushed off or overlaps.
- fix: make `clip`/`clip_text` measure with `display_width` on grapheme-ish clusters (consume base+VS16+ZWJ+modifier as one unit) and abort on zero-width leading marks; have `Line::push` clip with the same routine it measures with.

### [S6-4] `wrap` splits escape sequences before sanitising, leaving payload text on screen
- `src/tui.rs:1097-1145` (called at `:585`), sanitisation only later in `Line::push` (`src/tui.rs:329`) · input task `"x"*48 + "\x1b[31mSECRET"`, pane width 50 · observed: `wrap` yields `["x…x\x1b[3", "1mSECRET"]`; the frame then shows `1mSECRET` as ordinary text at row 10 (probe frame), and `"x"*52` variants drop the `1m` entirely.
- Impact: no control effect survives, but attacker-controlled text is printed mangled/cut and can be made to look like dashboard chrome; `wrap` does not split UTF-8 (it iterates `chars()`), but it does split ZWJ clusters (`"👨‍👩‍👧"` → `"👨‍👩‍"`, dangling ZWJ, `src/util.rs:299-302`).
- fix: sanitise once before `wrap` (`display_safe(&task, true)`), keep cluster boundaries in the long-token loop, and never split at a `U+200D`.

### [S6-5] `wrap` mixes byte and char offsets for indentation, duplicating and dropping task text
- `src/tui.rs:1109-1112` · `indent_len = expanded.len() - expanded.trim_start().len()` is a **byte** count, `expanded.chars().take(indent_len)` takes that many **chars**, then `expanded[indent.len()..]` slices by the resulting byte length · input `"\u{3000}"*6 + "abc def"`, width 8 · observed `wrap` → `["　　　　　　a", "　　　　　　ab", "　　　　　　ac", "　　　　　　a", …]` (letters duplicated, `b`/`c`/`d`/`e`/`f` re-emitted). With `"\u{3000}"*4 + "世界 hello"`, width 10 → `["…世界 he", "…世界 hel", "…世界 hel", "…世界 heo"]`.
- Impact: a task that starts with wide spaces (CJK full stop indentation, pasted formatted text) renders garbled and repeated in the preview; with `indent_w > width` the break loop also emits one line per character.
- fix: compute the indent as `expanded.chars().take_while(|c| c.is_whitespace()).count()` and slice with `char_indices()`; clamp `indent_w` to `width-1`.

### [S6-6] A lone or split `ESC` is consumed immediately, so a split arrow key cancels the new-agent form
- `src/term.rs:228-231` returns `Key::Esc` as soon as the buffer holds exactly one byte, and `:263-264` turns `ESC x` into `Esc`+`Char('x')` · observed on the real parser: `push(b"\x1b")` → `[Esc]`; a later `push(b"[A")` → `[Char('['), Char('A')]`. Over ssh/tmux with `min 0 time 1`, an arrow key or Alt-chord routinely arrives in two reads.
- Impact: a slow Up/Down in `Screen::New` drops the form and the typed task (`src/tui.rs:1253-1256`), and a split arrow in `ConfirmKill` cancels the dialog; the reverse never happens (a real Esc cannot become an action).
- fix: hold `ESC` for one tick (~25-50 ms) before yielding `Key::Esc`, or treat `ESC [`… with an incomplete sequence as pending until the next read.

### [S6-7] Preview capture and status refresh run inline with no timeout; a wedged tmux freezes the dashboard
- `src/main.rs:891-930` calls `tmux.capture` (`src/tmux.rs:316-345`) through `Command::output()`; `refresh_statuses` (`src/main.rs:797`) calls `tmux.panes()` every second · there is no timeout, no non-blocking read, no worker thread. While it blocks, `read_input` (`src/main.rs:949`) is not reached, so keystrokes queue up and `q` is ignored. Each idle iteration also spawns `stty size` (`src/term.rs:99-110`) ~20×/s at the `time 1` read timeout.
- Impact: `tmux` blocked on a full pty, a stopped server, or a slow NFS-backed socket makes the whole UI unresponsive with no drawn "busy" state; `dirty` also gates the whole refresh block, so the 1.5 s capture check runs on every keystroke as well.
- fix: refresh on a background thread with a channel and a deadline (e.g. 500 ms), render `last-good` preview meanwhile; cache the terminal size from `SIGWINCH` instead of forking `stty`.

### [S6-8] Raw mode is not restored on SIGTERM/SIGQUIT, and `enter_raw` claims success when `stty` fails
- `src/term.rs:52-58` sets `self.raw = true` even if the `stty` child failed, so `leave_raw` may run `stty` against a terminal it never changed; `Drop` (`:112-118`) is the only cleanup besides the explicit `terminal.leave_raw()` at `src/main.rs:980`. Kill/TERM bypasses `Drop`.
- observed: no signal handler anywhere (`rg 'signal|SIGTERM|sigaction'` → nothing). Panics are covered because unwinding drops `Terminal`; `std::process::exit` is only reached after `run_tui` returns.
- Impact: `kill <pid>` (or a closed ssh connection that delivers SIGTERM) leaves the user's shell in raw mode and the alternate screen with the cursor hidden, requiring `stty sane` + `reset`.
- fix: record `raw` only on a successful `stty` (`status.success()`), install SIGTERM/SIGQUIT/SIGHUP handlers that restore the tty and re-raise, or at minimum write the reset sequence to `/dev/tty` from a guard.

### [S6-9] `r` restarts (kills) a running worker without confirmation, and README omits `o`/`g`/`G`/Delete
- `src/tui.rs:1192-1195` → `Action::Restart` → `worker::restart` kills the old session first (`src/worker.rs:250-256`); `d` (`:1196`) and `p` (`:1200`) only write statuses. README's table (`README.md:42-45`) lists `enter n r d p x X q`; `o`, `g`, `G`, `Delete` and the `y` confirm key are undocumented, and the docs do not say `r` discards in-flight work.
- Impact: a single stray `r` (or a paste containing `r`) tears down a live harness with no prompt, while the equally destructive `x`/`X` do prompt.
- fix: route `r` through a `ConfirmRestart` screen, and update the README table.

## Sanitisation audit

| render path | source | sanitized? |
|---|---|---|
| header root path, `tui.rs:208-218` | `--root`/cwd | **NO** — raw `ESC`, OSC survive `shorten_path`→`clip` |
| header orchestrator, `tui.rs:200-207,219-225` | config `orchestrator_session`, `$MX_ORCHESTRATOR`, tmux session name | **NO** |
| footer toast, `tui.rs:274-291` | toasts/error strings | yes — `clip_text` drops `ESC` as a control char |
| footer keys, `tui.rs:241-270` | static | n/a |
| list name/task/harness/age, `tui.rs:406-443` | worker record | yes — `Line::push` → `display_safe` (`:325-333`) |
| preview title/status/dir/session, `tui.rs:549-573` | worker record | yes |
| preview task, `tui.rs:585-590` | worker record | yes per line, but `wrap` splits escapes first (finding above) |
| preview pane lines, `tui.rs:601-610` | `tmux capture-pane` | yes twice — `main.rs:913` then `Line::push` |
| form labels/fields/harness/error, `tui.rs:678-793` | keystrokes + config | yes |
| confirm dialog names, `tui.rs:993-1044` | worker record | yes |
| tiny-screen message, `tui.rs:163-167` | dimensions | n/a |

## Width probe results

| string | `display_width` | expected | `clip`/`pad_right` verdict |
|---|---|---|---|
| `世界` | 4 | 4 | `clip(…,2)="世"` ok |
| `e\u{301}` | 1 | 1 | ok (`clip(…,0)=""`) |
| `👨‍👩‍👧` | 2 | 2 | `clip(…,2)="👨‍"`, dangling ZWJ |
| `❤️` | 2 | 2 | `clip(…,1)="❤️"` = **2 cols in a 1-col budget** |
| `🇫🇷` | 2 | 2 | `clip(…,1)="🇫"` = **2 cols** |
| `\t` | 0 | 8 (or expanded) | counts 0; `wrap` expands to 4 spaces at `tui.rs:1104` |
| `\x1b[2J` | 3 | 0 | `display_width` counts the CSI as text; `visible_width` = 0 |
| `clip_text("❤️"*10, 10)` | — | ≤10 | returns 10 glyphs = **20 columns** |
| `pad_right("世", 1)` | 1 | 1 | glyph dropped, space instead |

## Questions answered
1. Sanitised everywhere except the two header fields; table above. Pane preview is sanitised twice.
2. Do not agree: VS16 hearts (`clip_text` budget halved) and flag pairs (`clip` step 1). CJK, combining marks, tabs agree within `display_width`.
3. `wrap` never splits UTF-8 (iterates `chars()`), but does split escape sequences and ZWJ clusters; residue is visible plain text.
4. Lone `ESC` is returned at once (`term.rs:228-231`), so `\x1b[` split across reads becomes `Esc`,`[`,`A`; a same-buffer split works. Double-ESC is two `Esc`s, harmless. Pasted `x`+`y` / `X`+`Y` reach kill/delete; no bracketed paste.
5. `Drop` restores on panic/unwind and `main.rs:980` on normal exit; `process::exit` happens after the guard. SIGTERM skips it, and `raw` is set even when `stty` fails.
6. `x`/`X` prompt (`tui.rs:1204-1220,1222-1240`); `r` does not despite killing the session; `d`/`p` write status; docs omit `o`, `g`, `G`, `Delete`.
7. Yes: capture is synchronous and unbounded (`main.rs:911`), and refresh is triggered again by any dirty frame; a hung tmux freezes input entirely.
