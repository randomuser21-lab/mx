//! Terminal sanitization: strip ANSI/OSC/DCS escapes and control characters.
//!
//! Untrusted text (worker names, tasks, paths, captured panes) must never move
//! the cursor or inject escapes when drawn in the frame.

/// Remove ANSI escapes and control characters from a captured terminal pane,
/// keeping newlines.
///
/// This is an alias for [`display_safe`] with `keep_newlines = true`: both
/// route through the same [`sanitize_into`] walk, so they cannot drift. The
/// name exists for call sites that read as "sanitize this capture" and to
/// preserve the line structure of multi-line terminal output (the preview
/// joins captured lines before drawing). Use [`display_safe`] directly when
/// you need the flattened, single-line form (`keep_newlines = false`).
pub(crate) fn sanitize_terminal_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    sanitize_into(&mut out, input, false);
    out
}

/// Bidirectional control characters: the embedding/override controls
/// U+202A..=U+202E and the isolates U+2066..=U+2069. They are format
/// characters (Cf), not C0/C1 controls, so `char::is_control` misses them,
/// yet a terminal honours them: a U+202E in untrusted text reorders what
/// follows on screen and can make one string look like another. Both
/// sanitizer implementations (`sanitize_into` here and `SanitizedChars` in
/// `width.rs`, the streaming twin behind `push_display`) route through this
/// one predicate, so the "keep" test for a character cannot drift between
/// the buffered and streaming walks. The legitimate directional marks
/// U+200E/U+200F are not in these ranges and are kept.
pub(super) fn is_bidi_control(ch: char) -> bool {
    matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// Skip the body of an escape sequence whose leading `ESC` the caller already
/// consumed. CSI (`ESC [`) runs to a final byte in `@..=~`; OSC (`ESC ]`) and
/// DCS/SOS/PM/APC (`ESC P/^/_/X`) run to BEL or ST (`ESC \`). This is the one
/// copy of the skip state machine: both [`sanitize_into`] and
/// [`crate::util::width::SanitizedChars`] route through it, so the buffered and
/// streaming sanitizers cannot drift apart and leak an injection.
pub(super) fn skip_escape(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    match chars.next() {
        Some('[') => {
            for c in chars.by_ref() {
                if ('@'..='~').contains(&c) {
                    break;
                }
            }
        }
        Some(']' | 'P' | '^' | '_' | 'X') => skip_string(chars),
        _ => {}
    }
}

/// Skip an OSC/DCS/SOS/PM/APC string body up to BEL or ST (`ESC \`).
fn skip_string(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    while let Some(c) = chars.next() {
        if c == '\x07' {
            break;
        }
        if c == '\x1b' && chars.peek() == Some(&'\\') {
            chars.next();
            break;
        }
    }
}

/// Shared walk behind the sanitizer and [`display_safe`]. `flatten_newlines`
/// turns `\n` into a space; the sanitizer only ever emits `\n` as its sole
/// surviving control character, so folding it here is equivalent to a second
/// pass over the cleaned text.
fn sanitize_into(out: &mut String, input: &str, flatten_newlines: bool) {
    // Fast path: when the input is pure printable ASCII (every byte >= 0x20,
    // not DEL) there is no escape, control, tab or newline to rewrite, so the
    // sanitized form is the input verbatim. This is the common case for worker
    // names, tasks and paths, and skips the char walk. The `is_ascii` guard is
    // load-bearing: a non-ASCII char (e.g. the 8-bit CSI U+009B, bytes
    // 0xC2 0x9B) has bytes >= 0x20 but is a C1 control the walk must strip, so
    // anything non-ASCII has to take the slow path.
    if input.is_ascii() && input.bytes().all(|c| c >= 0x20 && c != 0x7f) {
        out.push_str(input);
        return;
    }
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\x1b' => skip_escape(&mut chars),
            '\n' if flatten_newlines => out.push(' '),
            '\n' => out.push('\n'),
            '\t' => out.push_str("    "),
            '\r' => {}
            // C1 controls (U+0080..U+009F) include the 8-bit CSI and are just
            // as dangerous as their ESC equivalents. Bidi controls are not
            // `is_control`, so they need their own exclusion (see
            // `is_bidi_control`); the fast path above cannot leak them
            // because they are non-ASCII and always take this slow walk.
            c if !c.is_control() && !is_bidi_control(c) => out.push(c),
            _ => {}
        }
    }
}

/// Make any external string safe to place in the frame: strip ANSI/OSC and
/// control characters, expand tabs, and optionally flatten newlines.
///
/// Worker names, tasks and paths come from state files and config, so they
/// must be treated as untrusted display data.
pub(crate) fn display_safe(input: &str, keep_newlines: bool) -> String {
    let mut out = String::with_capacity(input.len());
    display_safe_into(&mut out, input, keep_newlines);
    out
}

/// Append the [`display_safe`] form of `input` to `out`.
pub(super) fn display_safe_into(out: &mut String, input: &str, keep_newlines: bool) {
    sanitize_into(out, input, !keep_newlines);
}
