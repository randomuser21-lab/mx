//! Build identity and version-string parsing.

/// Build identity for `mx --version` and the MCP `serverInfo`. The build
/// script derives `MX_VERSION` from the checkout (Cargo version plus the
/// commit count and short hash), so the number changes with every commit;
/// a build without git falls back to the Cargo version alone.
pub fn version() -> &'static str {
    option_env!("MX_VERSION").unwrap_or(env!("CARGO_PKG_VERSION"))
}

/// `(major, minor, patch)` parsed out of a version string, a missing component
/// counting as 0. Each dot-separated component is read by its leading number,
/// so build suffixes (`0.1.0+218.742a5076`) and letter tags (`3.3a`) parse.
/// The first whitespace token that yields a major number wins, which lets a
/// prefixed line such as `tmux 3.8` parse the same as a bare `3.8`.
/// `None` when no component carries a leading number.
pub fn parse_version(s: &str) -> Option<(u32, u32, u32)> {
    for token in s.split_whitespace() {
        let mut parts = token.split('.');
        let major = match parts.next().and_then(head_number) {
            Some(n) => n,
            None => continue,
        };
        let minor = parts.next().and_then(head_number).unwrap_or(0);
        let patch = parts.next().and_then(head_number).unwrap_or(0);
        return Some((major, minor, patch));
    }
    None
}

/// The leading number of `s`, or `None` when it does not start with one.
fn head_number(s: &str) -> Option<u32> {
    let end = s
        .bytes()
        .position(|b| !b.is_ascii_digit())
        .unwrap_or(s.len());
    if end == 0 {
        return None;
    }
    s[..end].parse().ok()
}
