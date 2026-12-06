//! The harness layer: one identity enum plus one driver per built-in
//! integration.
//!
//! Before this module every harness concern was a `match` on the harness name
//! repeated across `mcpconfig.rs`, `worker.rs` and `main.rs`: adding a harness
//! meant finding all of them. Here a built-in is one [`HarnessKind`] arm plus
//! one [`HarnessDriver`], and the shared machinery asks the trait instead of
//! comparing names.
//!
//! The layer is split by concern so no file grows past a screenful:
//!
//! - [`kind`] — the [`HarnessKind`] enum and configured-name resolution.
//! - [`builtin`] — the built-in table, the single source of truth.
//! - [`ctx`] — the spawn context, the plan, the capability enums and the
//!   [`HarnessDriver`] trait.
//! - [`drivers`] — one driver per built-in and their trait impls.
//! - [`helpers`] — per-worker filesystem paths a spawn plan relies on.

mod builtin;
mod ctx;
mod drivers;
mod helpers;
mod kind;
#[cfg(test)]
mod tests;

// The shared harness types the sibling modules name by path
// (`crate::harness::HarnessCtx`, `StatusSource`, `TaskDelivery`). The driver
// trait and its `LoginCheck`/`SpawnPlan` return types stay reachable only
// inside this module, through `super::ctx::`.
pub use ctx::{HarnessCtx, StatusSource, TaskDelivery};
pub use helpers::omp_session_dir;
pub use kind::HarnessKind;
