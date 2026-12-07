//! Allocator tuning: hand freed pages back and cap per-thread arenas.
//!
//! Both functions are no-ops off Linux/glibc.

/// Hand freed heap pages back to the kernel.
///
/// The dashboard's refresh thread parses megabytes of registry JSON and drops
/// it every couple of seconds. glibc keeps those pages in its per-thread
/// arenas, so without this the resident set tracks the registry size instead of
/// staying flat. `malloc_trim` only releases memory that is already free and
/// takes no pointers, so it cannot disturb live allocations.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub(crate) fn release_free_memory() {
    unsafe extern "C" {
        fn malloc_trim(pad: usize) -> i32;
    }
    // SAFETY: no pointers cross this boundary; the call only returns free
    // arenas to the kernel.
    unsafe {
        malloc_trim(0);
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
pub fn release_free_memory() {}

/// Cap glibc's per-thread malloc arenas at one before any worker thread
/// starts.
///
/// Each arena reserves address space and keeps its own free pages, so a
/// two-thread dashboard pays for a second arena whose only purpose is to hold
/// the refresh thread's parse scratch. One arena keeps the resident set at the
/// single-threaded figure. Must run before the first extra thread allocates;
/// calling it later changes nothing.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub(crate) fn limit_malloc_arenas() {
    unsafe extern "C" {
        fn mallopt(param: i32, value: i32) -> i32;
    }
    // M_ARENA_MAX from glibc's malloc.h.
    const M_ARENA_MAX: i32 = -8;
    // SAFETY: `mallopt` only adjusts allocator tuning; no pointers cross.
    unsafe {
        mallopt(M_ARENA_MAX, 1);
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
pub fn limit_malloc_arenas() {}
