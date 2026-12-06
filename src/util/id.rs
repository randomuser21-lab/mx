//! Short random identifiers for temp names and worker ids.

use super::time::now_secs;
use std::fs;
use std::io::Read;

pub fn random_id() -> String {
    use std::sync::{Mutex, OnceLock};
    // One buffered `/dev/urandom` handle per process instead of opening the
    // device on every `atomic_write`. A poisoned lock or an unavailable device
    // falls back to the time/pid mix, exactly as a failed open used to.
    static URANDOM: OnceLock<Mutex<Option<fs::File>>> = OnceLock::new();
    let mut bytes = [0u8; 4];
    let ok = URANDOM
        .get_or_init(|| Mutex::new(fs::File::open("/dev/urandom").ok()))
        .lock()
        .map(|mut guard| match guard.as_mut() {
            Some(f) => f.read_exact(&mut bytes).is_ok(),
            None => false,
        })
        .unwrap_or(false);
    let n = if ok {
        u32::from_le_bytes(bytes)
    } else {
        use std::sync::atomic::{AtomicU32, Ordering};
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        // Mix a per-call counter so two threads in the same second cannot collide.
        let c = COUNTER.fetch_add(1, Ordering::Relaxed);
        let t = now_secs() as u32;
        t ^ (std::process::id() << 8) ^ c.rotate_left(16) ^ 0x9e37_79b9
    };
    format!("{:06x}", n & 0x00ff_ffff)
}
