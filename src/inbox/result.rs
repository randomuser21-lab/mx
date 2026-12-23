//! The headline of a worker's latest result line, as the TUI shows it.

/// One worker's latest result line, reduced to what the row sub-line paints:
/// success flag, summary and artifact pointer. Constructed during refresh; the
/// draw path never touches the filesystem, and clipped there, so it never
/// measures or trims. Every field is small and `Clone`, so absorbing a pass
/// allocates only for a worker whose result actually changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ResultHead {
    pub ok: bool,
    pub summary: Box<str>,
    pub artifact: Box<str>,
}
