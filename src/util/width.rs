//! Display-width measurement and cluster-aware clipping for terminal layout.
//!
//! A "cluster" is a base glyph plus its combining marks, variation selectors,
//! ZWJ joins and regional-indicator pairs: the unit a terminal actually draws.
//! Measuring and clipping per cluster keeps wide glyphs and emoji whole.

use super::sanitize::skip_escape;

pub(crate) fn char_width(ch: char) -> usize {
    let cp = ch as u32;
    if cp == 0 || ch.is_control() {
        return 0;
    }
    // ASCII and Latin-1 printable: one column, and the common case by far.
    // Every zero-width and wide range below starts at 0x300 or higher, so this
    // skips ~45 range comparisons per character on the per-frame path.
    if cp < 0x300 {
        return 1;
    }
    // Common combining marks and zero-width characters.
    if (0x0300..=0x036f).contains(&cp)
        || (0xfe00..=0xfe0f).contains(&cp)
        || cp == 0x200b
        || cp == 0x200c
        || cp == 0x200d
        || cp == 0xfeff
    {
        return 0;
    }
    // East Asian wide/fullwidth ranges, enough for terminal layout.
    // Emoji presentation and pictographs. Several blocks outside the
    // 1F300-1F64F range are 2 columns wide in most terminals.
    if cp == 0x2b50
        || cp == 0x2b55
        || cp == 0x231a
        || cp == 0x231b
        || (0x23e9..=0x23ec).contains(&cp)
        || cp == 0x23f0
        || cp == 0x23f3
        || (0x25fd..=0x25fe).contains(&cp)
        || (0x2614..=0x2615).contains(&cp)
        || (0x2648..=0x2653).contains(&cp)
        || cp == 0x267f
        || cp == 0x2693
        || cp == 0x26a1
        || (0x26aa..=0x26ab).contains(&cp)
        || (0x26bd..=0x26be).contains(&cp)
        || (0x26c4..=0x26c5).contains(&cp)
        || cp == 0x26ce
        || cp == 0x26d4
        || cp == 0x26ea
        || (0x26f2..=0x26f3).contains(&cp)
        || cp == 0x26f5
        || cp == 0x26fa
        || cp == 0x26fd
        || cp == 0x2705
        || (0x270a..=0x270b).contains(&cp)
        || cp == 0x2728
        || cp == 0x274c
        || cp == 0x274e
        || (0x2753..=0x2755).contains(&cp)
        || cp == 0x2757
        || (0x2795..=0x2797).contains(&cp)
        || cp == 0x27b0
        || cp == 0x27bf
        || (0x1100..=0x115f).contains(&cp)
        || (0x2e80..=0xa4cf).contains(&cp)
        || (0xac00..=0xd7a3).contains(&cp)
        || (0xf900..=0xfaff).contains(&cp)
        || (0xfe30..=0xfe6f).contains(&cp)
        || (0xff00..=0xff60).contains(&cp)
        || (0xffe0..=0xffe6).contains(&cp)
        || (0x1f300..=0x1f64f).contains(&cp)
        || (0x1f680..=0x1f6ff).contains(&cp)
        || (0x1f700..=0x1f77f).contains(&cp)
        || (0x1f780..=0x1f7ff).contains(&cp)
        || (0x1f800..=0x1f8ff).contains(&cp)
        || (0x1f900..=0x1f9ff).contains(&cp)
        || (0x1fa70..=0x1faff).contains(&cp)
        || (0x20000..=0x3fffd).contains(&cp)
    {
        2
    } else {
        1
    }
}

pub(crate) fn display_width(s: &str) -> usize {
    let mut walk = ClusterWalk::new(s.chars());
    let mut width = 0;
    while let Some(w) = walk_cluster(&mut walk, |_| {}) {
        width += w;
    }
    width
}

/// Lookahead a cluster walk may need per step: the current character plus the
/// one after it, which the ZWJ rule inspects before folding a join into the
/// running cluster. Regional-indicator pairs and ZWJ continuations both need
/// at most this many characters buffered at once.
const CLUSTER_LOOKAHEAD: usize = 2;

/// Streams `char`s and exposes a two-character peek/take window, so a cluster
/// can be recognised one character at a time without collecting the whole
/// string. Replaces the `Vec<char>` the measuring helpers used to build.
struct ClusterWalk<I: Iterator<Item = char>> {
    src: I,
    buf: [char; CLUSTER_LOOKAHEAD],
    len: usize,
}

impl<I: Iterator<Item = char>> ClusterWalk<I> {
    fn new(src: I) -> Self {
        ClusterWalk {
            src,
            buf: ['\0'; CLUSTER_LOOKAHEAD],
            len: 0,
        }
    }

    /// Refill the window from the source, up to [`CLUSTER_LOOKAHEAD`] chars.
    fn fill(&mut self) {
        while self.len < CLUSTER_LOOKAHEAD {
            match self.src.next() {
                Some(c) => {
                    self.buf[self.len] = c;
                    self.len += 1;
                }
                None => break,
            }
        }
    }

    /// The character `offset` places ahead without consuming it.
    fn peek(&mut self, offset: usize) -> Option<char> {
        self.fill();
        self.buf.get(offset).copied().filter(|_| offset < self.len)
    }

    /// The next character, consuming it.
    fn take(&mut self) -> Option<char> {
        self.fill();
        if self.len == 0 {
            return None;
        }
        let c = self.buf[0];
        self.buf.copy_within(1..self.len, 0);
        self.len -= 1;
        Some(c)
    }
}

/// Walk the next rendered cluster, handing each of its characters to `emit` as
/// it is consumed, and return the cluster's width in columns (or `None` at end
/// of input).
///
/// The caller can decide to reject the cluster after the fact — for example
/// when it overruns a column budget — by truncating whatever `emit` appended.
/// Consuming as we go keeps the walk a single pass with no per-cluster buffer.
fn walk_cluster<I: Iterator<Item = char>>(
    walk: &mut ClusterWalk<I>,
    mut emit: impl FnMut(char),
) -> Option<usize> {
    let base = walk.take()?;
    emit(base);
    let cp = base as u32;
    // Regional indicators pair into one flag glyph (2 columns total).
    if (0x1f1e6..=0x1f1ff).contains(&cp) {
        if let Some(second) = walk.peek(0) {
            if (0x1f1e6..=0x1f1ff).contains(&(second as u32)) {
                walk.take();
                emit(second);
            }
        }
        return Some(2);
    }
    let mut w = char_width(base);
    let mut joined = false;
    while let Some(next) = walk.peek(0) {
        let n = next as u32;
        if n == 0xfe0f {
            if w == 1 {
                w = 2;
            }
        } else if n == 0xfe0e || (0x1f3fb..=0x1f3ff).contains(&n) {
            // Zero-width variation selector or a skin-tone modifier: part of
            // the cluster, but no extra columns.
        } else if n == 0x200d {
            // A ZWJ joins the next glyph, so both count once. When the
            // character after the ZWJ is a space or a control code - which is
            // exactly what padding appends - swallowing it would report a
            // column the terminal never draws, and `pad_right` overflowed its
            // budget by one cell.
            match walk.peek(1) {
                Some(after) if !after.is_whitespace() && !after.is_control() => {
                    walk.take();
                    emit(next);
                    let joined_char = walk.take().expect("peeked above");
                    emit(joined_char);
                    joined = true;
                    continue;
                }
                _ => break,
            }
        } else {
            break;
        }
        walk.take();
        emit(next);
    }
    if joined {
        w = w.max(2);
    }
    Some(w)
}

/// Byte length of the first rendered cluster of `s`, or 0 when it is empty.
pub(crate) fn cluster_len(s: &str) -> usize {
    let mut walk = ClusterWalk::new(s.chars());
    let mut len = 0;
    let _ = walk_cluster(&mut walk, |c| len += c.len_utf8());
    len
}

/// Byte index of the largest prefix of `s` that fits `max_width` display
/// columns, cut at a rendered-cluster boundary.
///
/// Wrapping long tokens with this instead of per-character `char_width`
/// arithmetic keeps a variation selector (`❤️`), a ZWJ join (`👨‍👩`) or a
/// regional-indicator pair together: splitting one across two rows renders
/// columns the sum of the code points does not predict.
pub(crate) fn boundary_at(s: &str, max_width: usize) -> usize {
    boundary_at_with_width(s, max_width).0
}

/// Same walk as [`boundary_at`], but also returns the columns the accepted
/// prefix occupies. Wrapping needs both the cut point and its width; taking
/// them from one walk avoids re-measuring the same clusters with
/// [`display_width`].
pub(crate) fn boundary_at_with_width(s: &str, max_width: usize) -> (usize, usize) {
    let mut walk = ClusterWalk::new(s.chars());
    let mut used = 0;
    let mut len = 0;
    loop {
        let start = len;
        // The cluster's bytes are appended as the walk consumes them, so an
        // overrunning cluster is dropped by rewinding to where it began.
        match walk_cluster(&mut walk, |c| len += c.len_utf8()) {
            Some(w) if used + w <= max_width => used += w,
            _ => return (start, used),
        }
    }
}

/// Largest prefix of `s` that fits `max_width` display columns.
///
/// **Precondition:** `s` must already be sanitized for terminal output. This
/// function only *measures* clusters and cuts on a cluster boundary; it does
/// not strip control characters, CSI/OSC/DCS escapes or tabs. A raw record
/// field passed straight in would leak those bytes into the terminal. Callers
/// must sanitize first (e.g. [`display_safe`] / [`sanitize_terminal_text`], or
/// the `SanitizedChars` walk used by [`push_display`]); the current callers
/// do, which is the only reason this is safe. A future caller with raw text
/// must sanitize before calling, or use [`push_display`] which sanitizes and
/// clips in one pass.
pub(crate) fn clip(s: &str, max_width: usize) -> String {
    let mut out = String::with_capacity(s.len());
    clip_into(&mut out, s, max_width);
    out
}

/// Append the largest prefix of `s` that fits `max_width` columns to `out`,
/// returning the number of columns appended. The destination is reused rather
/// than allocated, and the walk matches [`display_width`] cluster for cluster
/// so the result is never wider than the budget.
pub(super) fn clip_into(out: &mut String, s: &str, max_width: usize) -> usize {
    let mut walk = ClusterWalk::new(s.chars());
    let mut used = 0;
    // Mark where each cluster begins so a cluster that would overrun the
    // budget can be undone by truncating just its characters.
    let mut start = out.len();
    while let Some(w) = walk_cluster(&mut walk, |c| out.push(c)) {
        if used + w > max_width {
            out.truncate(start);
            break;
        }
        used += w;
        start = out.len();
    }
    used
}

/// Sanitize `input` (strip CSI/OSC/DCS and control characters, expand a tab to
/// four spaces, flatten `\n` to a space) and append the largest prefix that
/// fits `max_width` display columns to `out`. Returns the columns actually
/// appended. One cluster walk, no intermediate allocation.
pub(crate) fn push_display(out: &mut String, input: &str, max_width: usize) -> usize {
    let mut walk = ClusterWalk::new(SanitizedChars::new(input));
    let mut used = 0;
    // As with `clip_into`, a cluster that overruns the budget is undone by
    // truncating back to the last accepted boundary.
    let mut start = out.len();
    while let Some(w) = walk_cluster(&mut walk, |c| out.push(c)) {
        if used + w > max_width {
            out.truncate(start);
            break;
        }
        used += w;
        start = out.len();
    }
    used
}

/// Streams the [`display_safe`]-equivalent form of an input without an
/// intermediate allocation: escape sequences are skipped, `\t` expands to four
/// spaces and `\n` becomes a space, with all other control characters dropped.
///
/// Pairing this iterator with [`ClusterWalk`] gives `push_display` exactly the
/// character stream `display_safe` would have produced, so its clusters — and
/// therefore its column counts — match [`clip`] on the sanitized text.
struct SanitizedChars<'a> {
    src: std::iter::Peekable<std::str::Chars<'a>>,
    /// Spaces still owed by a tab expansion.
    ready_len: usize,
}

impl<'a> SanitizedChars<'a> {
    fn new(input: &'a str) -> Self {
        SanitizedChars {
            src: input.chars().peekable(),
            ready_len: 0,
        }
    }
}

impl Iterator for SanitizedChars<'_> {
    type Item = char;

    fn next(&mut self) -> Option<char> {
        if self.ready_len > 0 {
            self.ready_len -= 1;
            return Some(' ');
        }
        while let Some(ch) = self.src.next() {
            match ch {
                '\x1b' => skip_escape(&mut self.src),
                '\n' => return Some(' '),
                '\t' => {
                    self.ready_len = 3;
                    return Some(' ');
                }
                '\r' => {}
                c if !c.is_control() => return Some(c),
                _ => {}
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boundary_width_matches_a_fresh_measure() {
        // `wrap` now trusts the width returned by the single boundary walk
        // instead of re-measuring the prefix; prove the two agree at every cut
        // point, including variation selectors, ZWJ joins and flag pairs.
        for case in ["abc def", "❤️👨‍👩🇫🇷中文abc", " \t x", "a\u{200d} b"] {
            for budget in 0..=display_width(case) + 2 {
                let (cut, w) = boundary_at_with_width(case, budget);
                assert_eq!(cut, boundary_at(case, budget));
                assert_eq!(w, display_width(&case[..cut]), "{case:?} budget {budget}");
            }
        }
    }
}
