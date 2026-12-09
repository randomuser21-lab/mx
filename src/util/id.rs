//! Short random identifiers for temp names and worker ids.

use super::time::now_secs;
use std::fs;
use std::io::Read;
use std::sync::atomic::{AtomicU64, Ordering};

/// A process-wide monotonic counter, mixed into every id so successive ids
/// from this process differ even if `/dev/urandom` repeats or is
/// unavailable. The counter alone is predictable, which is why it is only
/// ever combined with the random half below (or with pid/time in the
/// fallback), never used as the whole id.
static CALL_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Mix a `u64` that is neither random nor sequential, for the fallback when
/// `/dev/urandom` cannot be read: a `SplitMix64` step over pid, time and the
/// call counter, so two calls in the same second take different values.
fn fallback_mix(counter: u64) -> u64 {
    let mut z = (now_secs()).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    z ^= (u64::from(std::process::id())).rotate_left(21);
    z ^= counter.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

pub(crate) fn random_id() -> String {
    use std::sync::{Mutex, OnceLock};
    // One buffered `/dev/urandom` handle per process instead of opening the
    // device on every `atomic_write`. A poisoned lock or an unavailable device
    // falls back to the time/pid mix, exactly as a failed open used to.
    static URANDOM: OnceLock<Mutex<Option<fs::File>>> = OnceLock::new();
    let counter = CALL_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut bytes = [0u8; 8];
    let ok = URANDOM
        .get_or_init(|| Mutex::new(fs::File::open("/dev/urandom").ok()))
        .lock()
        .is_ok_and(|mut guard| match guard.as_mut() {
            Some(f) => f.read_exact(&mut bytes).is_ok(),
            None => false,
        });
    // 64 bits of entropy (not the old 24): a pre-planted temp name at the
    // predicted value is no longer a realistic collision, and the per-call
    // counter suffix keeps ids from one process distinct from each other
    // even when the random half repeats.
    let n = if ok {
        u64::from_le_bytes(bytes)
    } else {
        fallback_mix(counter)
    };
    format!("{:016x}{:08x}", n, counter & 0xffff_ffff)
}
