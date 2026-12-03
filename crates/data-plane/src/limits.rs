use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

/// Cap per shard. When every slot belongs to the current second, clear the
/// shard instead of growing without bound: a brief rate-limit reset is
/// preferable to an out-of-memory crash.
const MAX_WINDOWS_PER_SHARD: usize = 2048;

/// Per-instance fixed-window limiter.
///
/// Local by design: it is exact for a single data plane and approximate for the
/// fleet. Fleet-global quotas need a shared counter (Redis) and are a separate
/// milestone; this keeps the hot path allocation-light and dependency-free.
///
/// Keys are reduced to a fixed-size digest before they enter the map. The
/// caller may key on an attacker-supplied header (e.g. `x-api-key`), so storing
/// the raw string would let a unique-key flood grow memory with request volume.
pub struct RateLimiter {
    shards: Vec<Mutex<HashMap<u64, Window>>>,
}

impl Default for RateLimiter {
    fn default() -> Self {
        Self {
            shards: (0..16).map(|_| Mutex::new(HashMap::new())).collect(),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Window {
    second: u64,
    count: u64,
}

impl RateLimiter {
    pub fn allow(&self, key: &str, rps: u64) -> bool {
        if rps == 0 {
            return true;
        }

        let second = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_secs())
            .unwrap_or_default();

        let mut hasher = DefaultHasher::new();
        key.hash(&mut hasher);
        let digest = hasher.finish();
        let shard = (digest as usize) % self.shards.len();
        let mut windows = self.shards[shard]
            .lock()
            .unwrap_or_else(|err| err.into_inner());

        // Bound memory: drop stale windows when a shard gets large, and hard
        // reset if a single second still fills every slot.
        if windows.len() >= MAX_WINDOWS_PER_SHARD {
            windows.retain(|_, window| window.second == second);
            if windows.len() >= MAX_WINDOWS_PER_SHARD {
                windows.clear();
            }
        }

        let window = windows.entry(digest).or_insert(Window { second, count: 0 });

        if window.second != second {
            window.second = second;
            window.count = 0;
        }

        if window.count >= rps {
            false
        } else {
            window.count += 1;
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enforces_the_limit() {
        let limiter = RateLimiter::default();
        assert!(limiter.allow("route:client", 2));
        assert!(limiter.allow("route:client", 2));
        assert!(!limiter.allow("route:client", 2));
        assert!(limiter.allow("other:client", 2));
    }

    #[test]
    fn bounds_memory_for_unique_keys() {
        let limiter = RateLimiter::default();
        for i in 0..(MAX_WINDOWS_PER_SHARD * 8) {
            limiter.allow(&format!("attacker-controlled-{i}"), 1);
        }

        let retained: usize = limiter
            .shards
            .iter()
            .map(|shard| shard.lock().unwrap().len())
            .sum();
        assert!(
            retained <= MAX_WINDOWS_PER_SHARD * limiter.shards.len(),
            "limiter retained {retained} windows"
        );
    }
}
