//! Filesystem-safe slugs and the FNV-1a hash behind project keys.

pub(crate) fn slugify(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut last_dash = false;
    for ch in input.chars() {
        let folded = fold_latin(ch);
        if folded.is_ascii_alphanumeric() {
            out.push(folded.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "worker".to_string()
    } else {
        out
    }
}

/// Fold the accented letters people commonly use in project and agent names.
/// Session names and file names stay ASCII, which keeps tmux targets simple.
fn fold_latin(ch: char) -> char {
    match ch {
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'æ' | 'À' | 'Á' | 'Â' | 'Ã' | 'Ä' | 'Å' | 'Æ' => {
            'a'
        }
        'ç' | 'Ç' => 'c',
        'è' | 'é' | 'ê' | 'ë' | 'È' | 'É' | 'Ê' | 'Ë' => 'e',
        'ì' | 'í' | 'î' | 'ï' | 'Ì' | 'Í' | 'Î' | 'Ï' => 'i',
        'ñ' | 'Ñ' => 'n',
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'œ' | 'Ò' | 'Ó' | 'Ô' | 'Õ' | 'Ö' | 'Ø' | 'Œ' => {
            'o'
        }
        'ù' | 'ú' | 'û' | 'ü' | 'Ù' | 'Ú' | 'Û' | 'Ü' => 'u',
        'ý' | 'ÿ' | 'Ý' | 'Ÿ' => 'y',
        other => other,
    }
}

/// True when [`slugify`] had to fall back because the input carries no usable
/// character at all (`日本`, `---`, the empty string). Two such names fold to
/// the same fallback slug, so a caller that keys storage on the slug must add
/// something of the original name to keep them apart.
pub(crate) fn slug_fell_back(input: &str) -> bool {
    !input
        .chars()
        .map(fold_latin)
        .any(|ch| ch.is_ascii_alphanumeric())
}

pub(crate) fn truncate_slug(input: &str, max: usize) -> String {
    let s = slugify(input);
    if s.chars().count() <= max {
        s
    } else {
        s.chars()
            .take(max)
            .collect::<String>()
            .trim_end_matches('-')
            .to_string()
    }
}

pub(crate) fn fnv1a(s: &str) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for b in s.as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    hash
}
