//! Display-width measurement and cluster-aware clipping for terminal layout.
//!
//! A "cluster" is a base glyph plus its combining marks, variation selectors,
//! ZWJ joins and regional-indicator pairs: the unit a terminal actually draws.
//! Measuring and clipping per cluster keeps wide glyphs and emoji whole.

use super::sanitize::{is_bidi_control, skip_escape};

/// Combining marks: every code point whose Unicode general category is Mn
/// (non-spacing mark) or Me (enclosing mark), frozen at Unicode 16.0 (ranges
/// generated from the Unicode 16.0 `UnicodeData` category data and sorted
/// ascending, non-overlapping). Rust's std exposes no general-category API,
/// so the table is data this crate owns. Binary-searched by
/// [`is_combining_mark`].
///
/// This replaces the former hand list (0300..=036F, FE00..=FE0F), which left
/// marks such as U+20D0, U+1DC0 and most Indic vowel signs measured at one
/// column and free to be cut from their base. Mn/Me are measured zero width
/// by wcwidth-style tables (verified against Python `wcwidth` and glibc
/// `wcwidth` for this widening) and are cluster continuations in
/// `walk_cluster`, so a base plus its marks measures and clips as the one
/// glyph a terminal draws.
///
/// Accepted residual divergence, deliberately not widened here:
/// - Mc (spacing marks, e.g. Devanagari U+093E/U+093F): remain width 1 and
///   their own cluster, matching glibc `wcwidth` for a lone code point.
///   Shaping terminals may fold some of them into the base cell; simple
///   terminals draw them in the next cell, so counting them 1 is the
///   drawing-faithful choice and the divergence is confined to Indic-style
///   text on shaping terminals.
/// - Lo Hangul Jamo medial vowels/trailing consonants (U+1160.., zero in
///   wcwidth) remain width 1: a fully decomposed Hangul syllable overcounts
///   until a future pass treats Jamo composition explicitly.
/// - Marks assigned in Unicode versions after 16.0 are absent until this
///   table is regenerated; East-Asian ambiguity and the wide ranges in
///   `char_width` are unchanged, so `display_width` is an approximation of a terminal,
///   not a wcwidth clone.
#[rustfmt::skip]
static COMBINING_MARK_RANGES: &[(u32, u32)] = &[
    (0x300, 0x36f), (0x483, 0x489), (0x591, 0x5bd), (0x5bf, 0x5bf), (0x5c1, 0x5c2), (0x5c4, 0x5c5),
    (0x5c7, 0x5c7), (0x610, 0x61a), (0x64b, 0x65f), (0x670, 0x670), (0x6d6, 0x6dc), (0x6df, 0x6e4),
    (0x6e7, 0x6e8), (0x6ea, 0x6ed), (0x711, 0x711), (0x730, 0x74a), (0x7a6, 0x7b0), (0x7eb, 0x7f3),
    (0x7fd, 0x7fd), (0x816, 0x819), (0x81b, 0x823), (0x825, 0x827), (0x829, 0x82d), (0x859, 0x85b),
    (0x897, 0x89f), (0x8ca, 0x8e1), (0x8e3, 0x902), (0x93a, 0x93a), (0x93c, 0x93c), (0x941, 0x948),
    (0x94d, 0x94d), (0x951, 0x957), (0x962, 0x963), (0x981, 0x981), (0x9bc, 0x9bc), (0x9c1, 0x9c4),
    (0x9cd, 0x9cd), (0x9e2, 0x9e3), (0x9fe, 0x9fe), (0xa01, 0xa02), (0xa3c, 0xa3c), (0xa41, 0xa42),
    (0xa47, 0xa48), (0xa4b, 0xa4d), (0xa51, 0xa51), (0xa70, 0xa71), (0xa75, 0xa75), (0xa81, 0xa82),
    (0xabc, 0xabc), (0xac1, 0xac5), (0xac7, 0xac8), (0xacd, 0xacd), (0xae2, 0xae3), (0xafa, 0xaff),
    (0xb01, 0xb01), (0xb3c, 0xb3c), (0xb3f, 0xb3f), (0xb41, 0xb44), (0xb4d, 0xb4d), (0xb55, 0xb56),
    (0xb62, 0xb63), (0xb82, 0xb82), (0xbc0, 0xbc0), (0xbcd, 0xbcd), (0xc00, 0xc00), (0xc04, 0xc04),
    (0xc3c, 0xc3c), (0xc3e, 0xc40), (0xc46, 0xc48), (0xc4a, 0xc4d), (0xc55, 0xc56), (0xc62, 0xc63),
    (0xc81, 0xc81), (0xcbc, 0xcbc), (0xcbf, 0xcbf), (0xcc6, 0xcc6), (0xccc, 0xccd), (0xce2, 0xce3),
    (0xd00, 0xd01), (0xd3b, 0xd3c), (0xd41, 0xd44), (0xd4d, 0xd4d), (0xd62, 0xd63), (0xd81, 0xd81),
    (0xdca, 0xdca), (0xdd2, 0xdd4), (0xdd6, 0xdd6), (0xe31, 0xe31), (0xe34, 0xe3a), (0xe47, 0xe4e),
    (0xeb1, 0xeb1), (0xeb4, 0xebc), (0xec8, 0xece), (0xf18, 0xf19), (0xf35, 0xf35), (0xf37, 0xf37),
    (0xf39, 0xf39), (0xf71, 0xf7e), (0xf80, 0xf84), (0xf86, 0xf87), (0xf8d, 0xf97), (0xf99, 0xfbc),
    (0xfc6, 0xfc6), (0x102d, 0x1030), (0x1032, 0x1037), (0x1039, 0x103a), (0x103d, 0x103e), (0x1058, 0x1059),
    (0x105e, 0x1060), (0x1071, 0x1074), (0x1082, 0x1082), (0x1085, 0x1086), (0x108d, 0x108d), (0x109d, 0x109d),
    (0x135d, 0x135f), (0x1712, 0x1714), (0x1732, 0x1733), (0x1752, 0x1753), (0x1772, 0x1773), (0x17b4, 0x17b5),
    (0x17b7, 0x17bd), (0x17c6, 0x17c6), (0x17c9, 0x17d3), (0x17dd, 0x17dd), (0x180b, 0x180d), (0x180f, 0x180f),
    (0x1885, 0x1886), (0x18a9, 0x18a9), (0x1920, 0x1922), (0x1927, 0x1928), (0x1932, 0x1932), (0x1939, 0x193b),
    (0x1a17, 0x1a18), (0x1a1b, 0x1a1b), (0x1a56, 0x1a56), (0x1a58, 0x1a5e), (0x1a60, 0x1a60), (0x1a62, 0x1a62),
    (0x1a65, 0x1a6c), (0x1a73, 0x1a7c), (0x1a7f, 0x1a7f), (0x1ab0, 0x1ace), (0x1b00, 0x1b03), (0x1b34, 0x1b34),
    (0x1b36, 0x1b3a), (0x1b3c, 0x1b3c), (0x1b42, 0x1b42), (0x1b6b, 0x1b73), (0x1b80, 0x1b81), (0x1ba2, 0x1ba5),
    (0x1ba8, 0x1ba9), (0x1bab, 0x1bad), (0x1be6, 0x1be6), (0x1be8, 0x1be9), (0x1bed, 0x1bed), (0x1bef, 0x1bf1),
    (0x1c2c, 0x1c33), (0x1c36, 0x1c37), (0x1cd0, 0x1cd2), (0x1cd4, 0x1ce0), (0x1ce2, 0x1ce8), (0x1ced, 0x1ced),
    (0x1cf4, 0x1cf4), (0x1cf8, 0x1cf9), (0x1dc0, 0x1dff), (0x20d0, 0x20f0), (0x2cef, 0x2cf1), (0x2d7f, 0x2d7f),
    (0x2de0, 0x2dff), (0x302a, 0x302d), (0x3099, 0x309a), (0xa66f, 0xa672), (0xa674, 0xa67d), (0xa69e, 0xa69f),
    (0xa6f0, 0xa6f1), (0xa802, 0xa802), (0xa806, 0xa806), (0xa80b, 0xa80b), (0xa825, 0xa826), (0xa82c, 0xa82c),
    (0xa8c4, 0xa8c5), (0xa8e0, 0xa8f1), (0xa8ff, 0xa8ff), (0xa926, 0xa92d), (0xa947, 0xa951), (0xa980, 0xa982),
    (0xa9b3, 0xa9b3), (0xa9b6, 0xa9b9), (0xa9bc, 0xa9bd), (0xa9e5, 0xa9e5), (0xaa29, 0xaa2e), (0xaa31, 0xaa32),
    (0xaa35, 0xaa36), (0xaa43, 0xaa43), (0xaa4c, 0xaa4c), (0xaa7c, 0xaa7c), (0xaab0, 0xaab0), (0xaab2, 0xaab4),
    (0xaab7, 0xaab8), (0xaabe, 0xaabf), (0xaac1, 0xaac1), (0xaaec, 0xaaed), (0xaaf6, 0xaaf6), (0xabe5, 0xabe5),
    (0xabe8, 0xabe8), (0xabed, 0xabed), (0xfb1e, 0xfb1e), (0xfe00, 0xfe0f), (0xfe20, 0xfe2f), (0x101fd, 0x101fd),
    (0x102e0, 0x102e0), (0x10376, 0x1037a), (0x10a01, 0x10a03), (0x10a05, 0x10a06), (0x10a0c, 0x10a0f), (0x10a38, 0x10a3a),
    (0x10a3f, 0x10a3f), (0x10ae5, 0x10ae6), (0x10d24, 0x10d27), (0x10d69, 0x10d6d), (0x10eab, 0x10eac), (0x10efc, 0x10eff),
    (0x10f46, 0x10f50), (0x10f82, 0x10f85), (0x11001, 0x11001), (0x11038, 0x11046), (0x11070, 0x11070), (0x11073, 0x11074),
    (0x1107f, 0x11081), (0x110b3, 0x110b6), (0x110b9, 0x110ba), (0x110c2, 0x110c2), (0x11100, 0x11102), (0x11127, 0x1112b),
    (0x1112d, 0x11134), (0x11173, 0x11173), (0x11180, 0x11181), (0x111b6, 0x111be), (0x111c9, 0x111cc), (0x111cf, 0x111cf),
    (0x1122f, 0x11231), (0x11234, 0x11234), (0x11236, 0x11237), (0x1123e, 0x1123e), (0x11241, 0x11241), (0x112df, 0x112df),
    (0x112e3, 0x112ea), (0x11300, 0x11301), (0x1133b, 0x1133c), (0x11340, 0x11340), (0x11366, 0x1136c), (0x11370, 0x11374),
    (0x113bb, 0x113c0), (0x113ce, 0x113ce), (0x113d0, 0x113d0), (0x113d2, 0x113d2), (0x113e1, 0x113e2), (0x11438, 0x1143f),
    (0x11442, 0x11444), (0x11446, 0x11446), (0x1145e, 0x1145e), (0x114b3, 0x114b8), (0x114ba, 0x114ba), (0x114bf, 0x114c0),
    (0x114c2, 0x114c3), (0x115b2, 0x115b5), (0x115bc, 0x115bd), (0x115bf, 0x115c0), (0x115dc, 0x115dd), (0x11633, 0x1163a),
    (0x1163d, 0x1163d), (0x1163f, 0x11640), (0x116ab, 0x116ab), (0x116ad, 0x116ad), (0x116b0, 0x116b5), (0x116b7, 0x116b7),
    (0x1171d, 0x1171d), (0x1171f, 0x1171f), (0x11722, 0x11725), (0x11727, 0x1172b), (0x1182f, 0x11837), (0x11839, 0x1183a),
    (0x1193b, 0x1193c), (0x1193e, 0x1193e), (0x11943, 0x11943), (0x119d4, 0x119d7), (0x119da, 0x119db), (0x119e0, 0x119e0),
    (0x11a01, 0x11a0a), (0x11a33, 0x11a38), (0x11a3b, 0x11a3e), (0x11a47, 0x11a47), (0x11a51, 0x11a56), (0x11a59, 0x11a5b),
    (0x11a8a, 0x11a96), (0x11a98, 0x11a99), (0x11c30, 0x11c36), (0x11c38, 0x11c3d), (0x11c3f, 0x11c3f), (0x11c92, 0x11ca7),
    (0x11caa, 0x11cb0), (0x11cb2, 0x11cb3), (0x11cb5, 0x11cb6), (0x11d31, 0x11d36), (0x11d3a, 0x11d3a), (0x11d3c, 0x11d3d),
    (0x11d3f, 0x11d45), (0x11d47, 0x11d47), (0x11d90, 0x11d91), (0x11d95, 0x11d95), (0x11d97, 0x11d97), (0x11ef3, 0x11ef4),
    (0x11f00, 0x11f01), (0x11f36, 0x11f3a), (0x11f40, 0x11f40), (0x11f42, 0x11f42), (0x11f5a, 0x11f5a), (0x13440, 0x13440),
    (0x13447, 0x13455), (0x1611e, 0x16129), (0x1612d, 0x1612f), (0x16af0, 0x16af4), (0x16b30, 0x16b36), (0x16f4f, 0x16f4f),
    (0x16f8f, 0x16f92), (0x16fe4, 0x16fe4), (0x1bc9d, 0x1bc9e), (0x1cf00, 0x1cf2d), (0x1cf30, 0x1cf46), (0x1d167, 0x1d169),
    (0x1d17b, 0x1d182), (0x1d185, 0x1d18b), (0x1d1aa, 0x1d1ad), (0x1d242, 0x1d244), (0x1da00, 0x1da36), (0x1da3b, 0x1da6c),
    (0x1da75, 0x1da75), (0x1da84, 0x1da84), (0x1da9b, 0x1da9f), (0x1daa1, 0x1daaf), (0x1e000, 0x1e006), (0x1e008, 0x1e018),
    (0x1e01b, 0x1e021), (0x1e023, 0x1e024), (0x1e026, 0x1e02a), (0x1e08f, 0x1e08f), (0x1e130, 0x1e136), (0x1e2ae, 0x1e2ae),
    (0x1e2ec, 0x1e2ef), (0x1e4ec, 0x1e4ef), (0x1e5ee, 0x1e5ef), (0x1e8d0, 0x1e8d6), (0x1e944, 0x1e94a), (0xe0100, 0xe01ef),
];

/// Whether `cp` is a combining mark in [`COMBINING_MARK_RANGES`] (Mn or Me,
/// Unicode 16.0). Used both for the zero width in [`char_width`] and for the
/// cluster-continuation test in `walk_cluster`, so the two cannot disagree
/// about whether a mark belongs to the preceding base.
pub(crate) fn is_combining_mark(cp: u32) -> bool {
    let idx = COMBINING_MARK_RANGES.partition_point(|&(_lo, hi)| hi < cp);
    COMBINING_MARK_RANGES
        .get(idx)
        .is_some_and(|&(lo, _hi)| lo <= cp)
}

/// The tag characters that spell a region after U+1F3F4 (the flag of England).
fn is_emoji_tag(cp: u32) -> bool {
    (0xe0020..=0xe007f).contains(&cp)
}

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
    // Combining marks (the frozen Mn/Me table: every Mn/Me code point, not
    // just the Latin block) and the zero-width format characters. Bidi
    // controls are zero width too: `SanitizedChars` strips them before
    // `push_display` measures, and a raw bidi code point reaching
    // `display_width` directly draws no cell, so it must not count as one.
    // The `cp < 0x300` early return above stays sound: the smallest
    // combining mark is U+0300 and every bidi control is far above it.
    if is_combining_mark(cp)
        || is_bidi_control(ch)
        || (0x200b..=0x200f).contains(&cp)
        || (0x2060..=0x2064).contains(&cp)
        || cp == 0x061c
        || cp == 0xfeff
        || is_emoji_tag(cp)
    {
        return 0;
    }
    // East Asian wide/fullwidth ranges, enough for terminal layout. From
    // U+1F000 up they follow the East_Asian_Width property: the pictograph
    // blocks hold narrow symbols too (U+1F5A5, U+1F6E0), which only a VS16
    // makes two columns wide. The symbols Unicode 16 widened (U+2630, U+268A,
    // U+1D300, U+1D360 and their neighbours) stay narrow: tmux takes the width
    // from libc, and glibc has the new one only since 2.41.
    if cp == 0x2b50
        || (0x2b1b..=0x2b1c).contains(&cp)
        || (0x2329..=0x232a).contains(&cp)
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
        || (0x2e80..=0x303e).contains(&cp)
        || (0x3040..=0xa4cf).contains(&cp)
        || (0xa960..=0xa97c).contains(&cp)
        || (0xac00..=0xd7a3).contains(&cp)
        || (0xf900..=0xfaff).contains(&cp)
        || (0xfe10..=0xfe19).contains(&cp)
        || (0xfe30..=0xfe6f).contains(&cp)
        || (0xff00..=0xff60).contains(&cp)
        || (0xffe0..=0xffe6).contains(&cp)
        || (0x16fe0..=0x1b2ff).contains(&cp)
        || cp == 0x1f004
        || cp == 0x1f0cf
        || cp == 0x1f18e
        || (0x1f191..=0x1f19a).contains(&cp)
        || (0x1f200..=0x1f320).contains(&cp)
        || (0x1f32d..=0x1f335).contains(&cp)
        || (0x1f337..=0x1f37c).contains(&cp)
        || (0x1f37e..=0x1f393).contains(&cp)
        || (0x1f3a0..=0x1f3ca).contains(&cp)
        || (0x1f3cf..=0x1f3d3).contains(&cp)
        || (0x1f3e0..=0x1f3f0).contains(&cp)
        || cp == 0x1f3f4
        || (0x1f3f8..=0x1f43e).contains(&cp)
        || cp == 0x1f440
        || (0x1f442..=0x1f4fc).contains(&cp)
        || (0x1f4ff..=0x1f53d).contains(&cp)
        || (0x1f54b..=0x1f54e).contains(&cp)
        || (0x1f550..=0x1f567).contains(&cp)
        || cp == 0x1f57a
        || (0x1f595..=0x1f596).contains(&cp)
        || cp == 0x1f5a4
        || (0x1f5fb..=0x1f64f).contains(&cp)
        || (0x1f680..=0x1f6c5).contains(&cp)
        || cp == 0x1f6cc
        || (0x1f6d0..=0x1f6d2).contains(&cp)
        || (0x1f6d5..=0x1f6df).contains(&cp)
        || (0x1f6eb..=0x1f6ec).contains(&cp)
        || (0x1f6f4..=0x1f6fc).contains(&cp)
        || (0x1f7e0..=0x1f7eb).contains(&cp)
        || cp == 0x1f7f0
        || (0x1f90c..=0x1f93a).contains(&cp)
        || (0x1f93c..=0x1f945).contains(&cp)
        || (0x1f947..=0x1f9ff).contains(&cp)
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
        } else if n == 0xfe0e
            || (0x1f3fb..=0x1f3ff).contains(&n)
            || is_combining_mark(n)
            || is_emoji_tag(n)
        {
            // Zero-width variation selector, a skin-tone modifier, a flag's
            // tag character, or a combining mark (Mn/Me, per the frozen table): part of the
            // cluster, but no extra columns. Folding marks in here is what
            // keeps `clip`/`boundary_at` from cutting a base from its marks
            // at a row edge; FE0F above stays special because VS16 widens
            // a width-1 base to the emoji presentation width.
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
/// must sanitize first (e.g. `display_safe` / `sanitize_terminal_text`, or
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

/// Streams the `display_safe`-equivalent form of an input without an
/// intermediate allocation: escape sequences are skipped, `\t` expands to four
/// spaces and `\n` becomes a space, with all other control characters — bidi
/// controls included, via the shared `is_bidi_control` predicate — dropped.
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
                // Same keep-test as `sanitize_into`, bidi controls included,
                // via the shared `is_bidi_control` predicate so the streaming
                // and buffered sanitizers cannot drift on this exclusion.
                c if !c.is_control() && !is_bidi_control(c) => return Some(c),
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
    fn symbols_measure_their_east_asian_width() {
        for (text, width) in [
            ("\u{2b1b}", 2),
            ("\u{303f}", 1),
            ("\u{1f004}", 2),
            ("\u{1f19a}", 2),
            ("\u{1f7e2}", 2),
            ("\u{1f5a5}", 1),
            ("\u{1f5a5}\u{fe0f}", 2),
            ("\u{1f6e0}", 1),
            ("\u{1f800}", 1),
            ("a\u{200e}b", 2),
            ("\u{1f3f4}\u{e0067}\u{e0062}\u{e007f}", 2),
        ] {
            assert_eq!(display_width(text), width, "{text:?}");
        }
    }

    #[test]
    fn boundary_width_matches_a_fresh_measure() {
        // `wrap` now trusts the width returned by the single boundary walk
        // instead of re-measuring the prefix; prove the two agree at every cut
        // point, including variation selectors, ZWJ joins and flag pairs.
        for case in [
            "abc def",
            "❤️👨‍👩🇫🇷中文abc",
            " \t x",
            "a\u{200d} b",
            "a\u{20d0}b",
            "e\u{0301}x",
        ] {
            for budget in 0..=display_width(case) + 2 {
                let (cut, w) = boundary_at_with_width(case, budget);
                assert_eq!(cut, boundary_at(case, budget));
                assert_eq!(w, display_width(&case[..cut]), "{case:?} budget {budget}");
            }
        }
    }
}
