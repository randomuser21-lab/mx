use super::width::clip_into;
use super::*;
use std::fs;

#[test]
fn a_temp_root_removes_itself() {
    let path = {
        let root = TempRoot::new("guard");
        fs::write(root.path().join("file"), "x").unwrap();
        assert!(root.path().is_dir());
        root.path().to_path_buf()
    };
    // Dropped: nothing may be left behind, or every test run grows /tmp.
    assert!(!path.exists(), "{} survived its guard", path.display());
}

#[test]
fn version_is_never_empty() {
    // The composition contract: build.rs can only ever append a suffix
    // to the Cargo version ("0.1.0+13.e9d2e458.dirty"), so the base must
    // always be the prefix, git checkout or not.
    let v = version();
    assert!(
        v.starts_with(env!("CARGO_PKG_VERSION")),
        "{v} does not start with the Cargo version"
    );
    if let Some(suffix) = v.strip_prefix(&format!("{}+", env!("CARGO_PKG_VERSION"))) {
        let mut parts = suffix.split('.');
        let count = parts.next().unwrap_or_default();
        let hash = parts.next().unwrap_or_default();
        let tail = parts.next();
        assert!(
            !count.is_empty() && count.chars().all(|c| c.is_ascii_digit()),
            "{v}"
        );
        assert!(
            hash.len() >= 6 && hash.chars().all(|c| c.is_ascii_hexdigit()),
            "{v}"
        );
        assert!(tail.is_none() || tail == Some("dirty"), "{v}");
        assert!(parts.next().is_none(), "{v}");
    }
}

#[test]
fn slugify_folds_accents_and_falls_back() {
    assert_eq!(slugify("Réviewer Nord"), "reviewer-nord");
    // Non-Latin input has no ASCII form; the fallback is what makes
    // session_slug append its hash suffix.
    assert_eq!(slugify("日本語"), "worker");
}

#[test]
fn ensure_dir_rejects_a_regular_file() {
    let dir = TempRoot::new("ensure");
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join("file");
    fs::write(&file, "x").unwrap();
    assert!(ensure_dir(&file).is_err());
    assert!(ensure_dir(&dir.join("sub/dir")).is_ok());
}

#[test]
fn clip_keeps_clusters_whole() {
    let clipped = clip("👨‍👩", 2);
    assert!(display_width(&clipped) <= 2, "{clipped:?}");
    assert!(!clipped.ends_with('\u{200d}'), "{clipped:?}");
    assert_eq!(clip("abcdef", 3), "abc");
    // Too wide for the budget: nothing is emitted rather than half a glyph.
    assert_eq!(clip("🇫🇷", 1), "");
}

/// Worker terminal output is untrusted: a tab would be expanded by the
/// terminal to the next 8-column stop, a bare `\r` returns the cursor to
/// column 0 mid-row, `\x0b`/`\x0c` move it a line, and a surviving escape
/// sequence can do anything. After sanitizing, nothing may move the cursor
/// off the row it is drawn on.
#[test]
fn sanitize_leaves_nothing_that_moves_the_cursor() {
    let hostile = "a\tb\rc\x0bd\x0ce\x1b[2Jf\x1b]0;title\x07g\x1b(Bh";
    let sanitized = sanitize_terminal_text(hostile);
    // `\x1b[2J` is a CSI and vanishes; `\x1b(B` is a two-byte escape
    // whose final byte is consumed, so only the trailing `B` survives.
    assert_eq!(sanitized, "a    bcdefgBh", "unexpected sanitized text");
    for ch in sanitized.chars() {
        assert_ne!(ch, '\t');
        assert_ne!(ch, '\r');
        assert!(
            !ch.is_control(),
            "control {:#x} survived: {sanitized:?}",
            ch as u32
        );
    }
    // A tab is four columns on screen, and the sanitizer expanded it to
    // four spaces, so the measured width is what the terminal renders.
    assert_eq!(display_width(&sanitized), 13);
    // The line-structured form keeps newlines (the preview joins captured
    // lines before drawing) but is otherwise just as inert.
    let multiline = display_safe("a\tb\r\nc", true);
    assert_eq!(multiline, "a    b\nc");
    assert_eq!(multiline.chars().filter(|c| *c == '\n').count(), 1);
    // `push_display` streams the same sanitized form, so the two agree on
    // every hostile input the width tests use.
    for input in TRICKY.iter().chain(std::iter::once(&hostile)) {
        let mut out = String::new();
        push_display(&mut out, input, usize::MAX / 2);
        assert_eq!(out, display_safe(input, false), "push_display({input:?})");
    }
}

/// UT-01: the RFC 3339 parser validates the calendar, not just 1..=31.
/// Expected seconds are frozen UTC values (computed independently of the
/// Hinnant conversion under test), so a roll-over bug cannot pass by
/// agreeing with itself.
#[test]
fn parse_rfc3339_validates_calendar_dates() {
    let valid: &[(&str, u64)] = &[
        ("2024-02-29", 1_709_164_800),
        ("2000-02-29", 951_782_400),
        ("2023-02-28", 1_677_542_400),
        ("2023-04-30", 1_682_812_800),
        ("2023-01-31", 1_675_123_200),
        ("2023-12-31", 1_703_980_800),
        ("2024-02-29T12:00:00Z", 1_709_208_000),
        ("2024-02-29T12:00", 1_709_208_000),
        ("2024-02-29T12:00Z", 1_709_208_000),
        ("2023-02-28T00:00:00+01:00", 1_677_538_800),
    ];
    for (input, expected) in valid {
        assert_eq!(
            parse_rfc3339_secs(input),
            Some(*expected),
            "valid date {input:?}"
        );
    }
    // Leap rule edges: divisible-by-400 leap, divisible-by-100 not leap,
    // and every month's real length (30-day months reject the 31st).
    let invalid: &[&str] = &[
        "2023-02-29",
        "2100-02-29",
        "2023-02-31",
        "2023-04-31",
        "2023-06-31",
        "2023-09-31",
        "2023-11-31",
        "2023-02-29T00:00:00Z",
        "2023-04-31T23:59:59Z",
        "2023-01-00",
        "2023-01-32",
    ];
    for input in invalid {
        assert_eq!(parse_rfc3339_secs(input), None, "impossible date {input:?}");
    }
}

/// UT-03: bidi controls (U+202A..=U+202E, U+2066..=U+2069) are format
/// characters, not `is_control`, so they used to survive both sanitizers
/// and could visually reorder untrusted text. They must now be stripped
/// by the buffered sanitizer and by the streaming `SanitizedChars` walk
/// behind `push_display` alike.
#[test]
fn sanitize_strips_bidi_controls_everywhere() {
    let bidi: Vec<char> = ('\u{202a}'..='\u{202e}')
        .chain('\u{2066}'..='\u{2069}')
        .collect();
    assert_eq!(bidi.len(), 9);
    for ch in &bidi {
        let input = ch.to_string();
        assert_eq!(sanitize_terminal_text(&input), "", "buffered kept {ch:?}");
        assert_eq!(display_safe(&input, false), "", "display_safe kept {ch:?}");
        assert_eq!(display_safe(&input, true), "", "keep-newlines kept {ch:?}");
        let mut out = String::new();
        let used = push_display(&mut out, &input, 100);
        assert_eq!(out, "", "push_display kept {ch:?}");
        assert_eq!(used, 0, "push_display charged width for {ch:?}");
        assert_eq!(char_width(*ch), 0, "raw width charged for {ch:?}");
    }
    // The spoof shape: an override inside a word must not survive to
    // reorder its tail on screen.
    let hostile = "user\u{202e}txt\u{2066}safe";
    assert_eq!(sanitize_terminal_text(hostile), "usertxtsafe");
    assert_eq!(display_safe(hostile, false), "usertxtsafe");
    let mut out = String::new();
    push_display(&mut out, hostile, 100);
    assert_eq!(out, "usertxtsafe");
    // Scope pin: this strips the named bidi controls, not every format
    // character — a ZWJ inside a word is legitimate cluster content and
    // the buffered sanitizer keeps it (width handling folds it later).
    assert_eq!(sanitize_terminal_text("a\u{200d}b"), "a\u{200d}b");
}

/// UT-02: frozen width fixtures for combining marks outside the old
/// 0300..=036F / FE00..=FE0F list. Expectations are literal, wcwidth-style
/// values (wcwidth/glibc `wcwidth` measure Mn/Me at 0, so base+mark is one
/// column); they are deliberately NOT derived from the table under test,
/// which is what stops this test from merely agreeing with itself.
#[test]
fn combining_marks_beyond_the_old_ranges_are_zero_width() {
    let fixtures: &[(&str, usize)] = &[
        ("e\u{0301}", 1),
        ("a\u{20d0}", 1),
        ("a\u{1dc0}", 1),
        ("a\u{0483}", 1),
        ("\u{05d0}\u{05b0}", 1),
        ("\u{0627}\u{064b}", 1),
        ("\u{0915}\u{094d}", 1),
        ("\u{0e01}\u{0e31}", 1),
        ("o\u{fe20}", 1),
        ("a\u{e0100}", 1),
        ("1\u{20e3}", 1),
        ("a\u{0301}\u{20d0}b", 2),
    ];
    for (input, expected) in fixtures {
        assert_eq!(display_width(input), *expected, "display_width({input:?})");
    }
    // VS16 still widens its base to emoji width, and an enclosing mark
    // after it adds nothing: total 2, not 1 (sum of code points) or 3.
    assert_eq!(display_width("#\u{fe0f}\u{20e3}"), 2);
    assert_eq!(display_width("1\u{fe0f}\u{20e3}"), 2);
    // Lone marks from the widened ranges measure 0, like U+0301 always did.
    for ch in [
        '\u{20d0}',
        '\u{1dc0}',
        '\u{0483}',
        '\u{094d}',
        '\u{fe20}',
        '\u{e0100}',
    ] {
        assert_eq!(char_width(ch), 0, "char_width({ch:?})");
    }
    // Accepted residual, pinned so it is a decision and not an accident:
    // Mc spacing marks (Devanagari vowel sign AA, U+093E) stay width 1 as
    // their own cluster, matching glibc `wcwidth` for the lone code point.
    assert_eq!(char_width('\u{093e}'), 1);
    assert_eq!(display_width("\u{0915}\u{093e}"), 2);
}

/// UT-02 cluster consequence: a base and its marks clip together. At a
/// 1-column budget the mark stays with its base instead of being left for
/// the next row (or measured as a second column and dropped).
#[test]
fn combining_marks_clip_with_their_base() {
    assert_eq!(clip("a\u{20d0}b", 1), "a\u{20d0}");
    assert_eq!(clip("a\u{20d0}b", 2), "a\u{20d0}b");
    assert_eq!(clip("e\u{0301}\u{1dc0}x", 1), "e\u{0301}\u{1dc0}");
    assert_eq!(cluster_len("a\u{20d0}b"), "a\u{20d0}".len());
    assert_eq!(cluster_len("e\u{0301}\u{1dc0}x"), "e\u{0301}\u{1dc0}".len());
}

#[test]
fn shell_quote_escapes_single_quotes() {
    assert_eq!(shell_quote("it's"), "'it'\\''s'");
}

/// Trickier inputs than production sees: emoji ZWJ families, flag pairs,
/// CJK, combining marks, variation selectors, skin tones and mixtures.
const TRICKY: &[&str] = &[
    "",
    "hello",
    "abcdef",
    "日本語",
    "aあbい",
    "e\u{0301}clair",
    "👨\u{200d}👩\u{200d}👧\u{200d}👦",
    "👨\u{200d}👩",
    "👨\u{200d}",
    "👨\u{200d} ",
    "🇫🇷",
    "🇫🇷🇩🇪🇪🇸",
    "🇫",
    "🇫\u{200d}🇷",
    "a🇫🇷b",
    "✈\u{fe0f}",
    "✈\u{fe0e}",
    "✈",
    "☺\u{fe0f}x",
    "👍\u{1f3fb}",
    "👍🏽!",
    "👩\u{1f3fb}\u{200d}🚀",
    "❤\u{fe0f}\u{200d}🔥",
    "\u{200b}zero\u{200c}width",
    "mixed 日本 👨\u{200d}👩 abc",
    "a\u{0301}\u{fe0f}b",
    "tab\there",
    "line\nbreak",
    "\x1b[31mred\x1b[0m",
    "\x1b]0;title\x07hello",
    "界",
    "🏳\u{fe0f}\u{200d}🌈",
    "👁\u{200d}🗨",
    "a\u{20d0}b",
    "e\u{0301}\u{1dc0}x",
    "\u{0915}\u{094d}\u{0937}",
    "1\u{fe0f}\u{20e3}",
    "\u{0e01}\u{0e31}x",
];

/// Slow reference: the original `Vec<char>` cluster walk, kept here so the
/// incremental streaming walk is checked against the semantics it
/// replaced. Returns the cluster width and chars consumed at `chars[i]`.
fn reference_cluster(chars: &[char], i: usize) -> (usize, usize) {
    let cp = chars[i] as u32;
    if (0x1f1e6..=0x1f1ff).contains(&cp) {
        let paired = chars.len() > i + 1 && (0x1f1e6..=0x1f1ff).contains(&(chars[i + 1] as u32));
        return (2, if paired { 2 } else { 1 });
    }
    let mut w = char_width(chars[i]);
    let mut j = i + 1;
    let mut joined = false;
    while j < chars.len() {
        let next = chars[j] as u32;
        if next == 0xfe0f {
            if w == 1 {
                w = 2;
            }
            j += 1;
        } else if next == 0xfe0e
            || (0x1f3fb..=0x1f3ff).contains(&next)
            || super::width::is_combining_mark(next)
        {
            j += 1;
        } else if next == 0x200d && j + 1 < chars.len() {
            let after = chars[j + 1];
            if after.is_whitespace() || after.is_control() {
                break;
            }
            j += 2;
            joined = true;
        } else {
            break;
        }
    }
    if joined {
        w = w.max(2);
    }
    (w, j - i)
}

fn reference_display_width(s: &str) -> usize {
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    let mut width = 0;
    while i < chars.len() {
        let (w, n) = reference_cluster(&chars, i);
        width += w;
        i += n;
    }
    width
}

fn reference_clip(s: &str, max_width: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    let mut used = 0;
    while i < chars.len() {
        let (w, n) = reference_cluster(&chars, i);
        if used + w > max_width {
            break;
        }
        out.extend(&chars[i..i + n]);
        used += w;
        i += n;
    }
    out
}

#[test]
fn incremental_walk_matches_the_reference() {
    for s in TRICKY {
        assert_eq!(
            display_width(s),
            reference_display_width(s),
            "display_width mismatch for {s:?}"
        );
        for budget in 0..=(reference_display_width(s) + 2) {
            let got = clip(s, budget);
            let want = reference_clip(s, budget);
            assert_eq!(got, want, "clip({s:?}, {budget})");
            assert!(
                display_width(&got) <= budget,
                "clip({s:?}, {budget}) produced {got:?}"
            );
        }
    }
}

#[test]
fn clip_into_respects_the_budget_and_reports_columns() {
    for s in TRICKY {
        for budget in 0..=(display_width(s) + 2) {
            let mut out = String::from("KEEP");
            let used = clip_into(&mut out, s, budget);
            let appended = &out[4..];
            assert_eq!(
                used,
                display_width(appended),
                "clip_into({s:?}, {budget}) column count"
            );
            assert!(
                used <= budget,
                "clip_into({s:?}, {budget}) exceeded the budget"
            );
            assert_eq!(
                appended,
                reference_clip(s, budget),
                "clip_into({s:?}, {budget})"
            );
            assert!(
                out.starts_with("KEEP"),
                "clip_into clobbered existing output"
            );
        }
    }
}

#[test]
fn push_display_matches_display_safe_then_clip() {
    assert_eq!(push_display(&mut String::new(), "", 10), 0);
    // The documented escape case.
    let mut s = String::new();
    assert_eq!(push_display(&mut s, "\x1b]0;t\x07hi", 10), 2);
    assert_eq!(s, "hi");
    // Zero budget appends nothing.
    let mut s = String::new();
    assert_eq!(push_display(&mut s, "hello", 0), 0);
    assert!(s.is_empty());

    for input in TRICKY {
        let safe = display_safe(input, false);
        let full = display_width(&safe);
        for budget in 0..=(full + 2) {
            let mut out = String::new();
            let used = push_display(&mut out, input, budget);
            assert_eq!(
                out,
                clip(&safe, budget),
                "push_display({input:?}, {budget})"
            );
            assert_eq!(
                used,
                display_width(&out),
                "push_display({input:?}, {budget}) columns"
            );
            assert!(
                used <= budget,
                "push_display({input:?}, {budget}) over budget"
            );
        }
    }
}

#[test]
fn push_display_reuses_one_buffer_within_budget() {
    // A dashboard renders many cells into a single reused line buffer; the
    // appended slice must never exceed the per-cell budget and must match
    // the display_safe + clip pair.
    let mut line = String::new();
    for (idx, input) in TRICKY.iter().cycle().take(TRICKY.len() * 3).enumerate() {
        let budget = 6;
        let before = line.len();
        let start_col = idx % 3;
        // Pad so cells start at different column offsets, as a layout does.
        line.push_str(&" ".repeat(start_col));
        let used = push_display(&mut line, input, budget);
        let cell = &line[before + start_col..];
        assert!(used <= budget, "cell {idx} exceeded budget: {cell:?}");
        assert_eq!(used, display_width(cell), "cell {idx} column count");
        assert_eq!(
            cell,
            clip(&display_safe(input, false), budget),
            "cell {idx}"
        );
        line.push('|');
        if line.len() > 200 {
            line.clear();
        }
    }
}

mod security_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn atomic_write_keeps_an_existing_files_mode() {
        let dir = TempRoot::new("mode");
        let path = dir.join("settings.json");
        fs::write(&path, "{}").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        atomic_write(&path, "{\"x\":1}").unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "a private file was widened on rewrite");
    }
}

/// A named worker must be scoped by project root: two projects with a
/// `reviewer` each previously shared the bare key `reviewer` (and therefore
/// one global Codex profile). The same root must stay stable, and the
/// blank-worker legacy spelling must not move.
#[test]
fn session_key_scopes_a_named_worker_by_project_root() {
    let root_a = TempRoot::new("sesskey-a");
    let root_b = TempRoot::new("sesskey-b");
    let a1 = session_key("reviewer", &root_a);
    let a2 = session_key("reviewer", &root_a);
    let b = session_key("reviewer", &root_b);
    assert_eq!(a1, a2, "same root must give a stable key");
    assert_ne!(a1, b, "same worker name in two roots must not collide");
    let suffix = a1
        .strip_prefix("reviewer-")
        .expect("named key keeps the worker name readable");
    assert_eq!(suffix.len(), 16, "hex root hash is fixed width: {suffix}");
    assert!(
        suffix.chars().all(|c| c.is_ascii_hexdigit()),
        "root hash must be hex: {suffix}"
    );
    assert_eq!(
        session_key("", &root_a),
        format!("project-{}", fnv1a(&root_a.display().to_string())),
        "blank-worker legacy spelling must stay byte-for-byte"
    );
    assert_ne!(session_key("", &root_a), session_key("", &root_b));
}

/// A crashed write leaves a `.tmp.<pid>.<id>` sibling; the next write into the
/// same directory clears it. A fresh temp belongs to a live writer and must
/// survive, or two concurrent writes would delete each other's file.
#[test]
fn atomic_write_sweeps_abandoned_temporaries_only() {
    use std::time::{Duration, SystemTime};
    let root = TempRoot::new("atomic-sweep");
    let target = root.join("goal.md");
    let stale = root.join("goal.md.tmp.123.456");
    let fresh = root.join("goal.md.tmp.789.012");
    std::fs::write(&stale, "abandoned").unwrap();
    std::fs::write(&fresh, "in flight").unwrap();
    // Age the abandoned one past the one-minute threshold.
    let old = SystemTime::now() - Duration::from_secs(3600);
    let file = std::fs::OpenOptions::new()
        .write(true)
        .open(&stale)
        .unwrap();
    file.set_times(std::fs::FileTimes::new().set_modified(old))
        .unwrap();
    drop(file);

    atomic_write(&target, "done").unwrap();

    assert_eq!(std::fs::read_to_string(&target).unwrap(), "done");
    assert!(!stale.exists(), "the abandoned temp survived the write");
    assert!(fresh.exists(), "a live writer's temp was removed");
}
