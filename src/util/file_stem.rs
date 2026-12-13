//! The derived file name for a name-keyed file: slug plus FNV-64.
//!
//! It lives in `util` because *every* name-keyed file needs it — records,
//! inbox cursors, the approval sidecar, the per-worker sandbox component — and
//! keeping it in `registry` made a data module look like the owner of the whole
//! layout (`registry` had 171 inbound sites; the audit's M5 could not move the
//! outbox helpers out of `inbox` while this lived above them).
//!
//! The name is `<truncated slug>-<16 hex digits of the FNV-1a hash of the whole
//! name>`. The hash is over the full name, not the slug, so two names that slug
//! the same still address different files.

/// Derived file name (without extension) for a worker record. Also used for
/// the inbox cursor file so both share the same name mapping.
pub(crate) fn file_stem(name: &str) -> String {
    let mut out = String::new();
    file_stem_into(name, &mut out);
    out
}

// Instrumentation for the feed budget test: how many stems this thread has
// derived since the last reset. Put at the derivation itself so a regression
// that moves the work to another caller cannot hide from the assertion.
#[cfg(test)]
thread_local! {
    static FILE_STEM_DERIVATIONS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn reset_file_stem_derivations() {
    FILE_STEM_DERIVATIONS.with(|c| c.set(0));
}

#[cfg(test)]
pub(crate) fn file_stem_derivations() -> u64 {
    FILE_STEM_DERIVATIONS.with(std::cell::Cell::get)
}

/// Append the derived file name (without extension) for `name` to `out`,
/// reusing one buffer across many names instead of allocating a `String` each
/// time. The bytes match [`file_stem`] exactly: the slug, a dash, then the
/// full 64-bit FNV hash as 16 zero-padded lowercase hex digits (32 bits were
/// too easy to collide on for long names).
pub(crate) fn file_stem_into(name: &str, out: &mut String) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    #[cfg(test)]
    FILE_STEM_DERIVATIONS.with(|c| c.set(c.get() + 1));
    out.push_str(&crate::util::truncate_slug(name, 40));
    out.push('-');
    let hash = crate::util::fnv1a(name);
    for shift in (0..64).step_by(4).rev() {
        out.push(HEX[((hash >> shift) & 0xf) as usize] as char);
    }
}
