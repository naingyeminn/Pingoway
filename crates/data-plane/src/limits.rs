use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

/// Per-instance fixed-window limiter.
///
/// Local by design: it is exact for a single data plane and approximate for the
/// fleet. Fleet-global quotas need a shared counter (Redis) and are a separate
/// milestone; this keeps the hot path allocation-light and dependency-free.
#[derive(Default)]
pub struct RateLimiter {
    windows: Mutex<HashMap<String, Window>>,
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

        let mut windows = self.windows.lock().unwrap_or_else(|err| err.into_inner());

        // Bound memory: drop stale windows when the map gets large.
        if windows.len() > 10_000 {
            windows.retain(|_, window| window.second == second);
        }

        let window = windows.entry(key.to_string()).or_insert(Window {
            second,
            count: 0,
        });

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
}
