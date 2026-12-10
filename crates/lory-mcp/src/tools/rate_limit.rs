//! Per-session rate limiting for write-side MCP tools.
//!
//! Currently only `lory_commit` is rate-limited. The design is an
//! in-process sliding-window counter: each recorded call stores its
//! `Instant`, old entries falling outside the 60-second window are
//! evicted on every check, and the check rejects once the live count
//! reaches the configured per-minute limit.
//!
//! "Per session" maps to "per `lory-mcp` process" — each MCP session is
//! served by its own child process today, so there is no shared state
//! across sessions to worry about. A future multi-session server would
//! need to key the limiter by session id instead of using a single
//! `Mutex` on the `LoryServer`.
//!
//! Configured via `mcp.commit_rate_limit_per_minute` in `.lory/config.toml`.
//! Setting the limit to `0` disables the check entirely (tests, local
//! development). The default is 20 — documented on
//! [`lory_core::config::McpConfig`].

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Length of the sliding window used for rate limiting.
const WINDOW: Duration = Duration::from_secs(60);

/// Sliding-window rate limiter for `lory_commit` calls.
///
/// Not `Clone`; callers share it via `Arc<Mutex<_>>`.
pub(crate) struct CommitRateLimiter {
    limit_per_minute: u32,
    /// Timestamps of successful `check_and_record` calls that are still
    /// inside the 60-second window. Sorted oldest-first so eviction is
    /// `pop_front` in a loop.
    recent: VecDeque<Instant>,
}

/// Rejection info returned when the limiter refuses a call.
///
/// `retry_after_seconds` is a lower bound — it's the exact delay until
/// the oldest in-window entry ages out, not a safety-margin estimate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RateLimited {
    pub limit_per_minute: u32,
    pub retry_after_seconds: u64,
}

impl CommitRateLimiter {
    /// Build a limiter with the configured per-minute cap.
    ///
    /// A cap of `0` disables rate limiting: [`check_and_record`](Self::check_and_record) always
    /// returns `Ok(())`. This matches the semantics documented on
    /// `McpConfig::commit_rate_limit_per_minute` so that operators can
    /// opt out entirely without special-casing the call sites.
    pub(crate) fn new(limit_per_minute: u32) -> Self {
        Self {
            limit_per_minute,
            recent: VecDeque::new(),
        }
    }

    /// Check whether another commit is allowed *now*; on success, record it.
    ///
    /// On rejection, returns [`RateLimited`] with the configured cap and
    /// the number of seconds until the oldest in-window entry ages out,
    /// so the MCP client can back off precisely rather than guessing.
    /// This is the sole public method because the check-then-record
    /// sequence must be atomic under the enclosing `Mutex` — exposing
    /// them separately would tempt callers into TOCTOU bugs.
    pub(crate) fn check_and_record(&mut self) -> Result<(), RateLimited> {
        self.check_and_record_at(Instant::now())
    }

    /// Testable variant of [`check_and_record`](Self::check_and_record) that accepts an explicit
    /// "now" so the sliding-window logic can be driven deterministically
    /// from unit tests without `std::thread::sleep`.
    fn check_and_record_at(&mut self, now: Instant) -> Result<(), RateLimited> {
        if self.limit_per_minute == 0 {
            return Ok(());
        }

        // Evict entries older than WINDOW. `saturating_duration_since`
        // keeps us safe against a monotonically-nonincreasing `now` from
        // a buggy test clock, though `Instant` is supposed to guarantee
        // monotonicity in std.
        while let Some(front) = self.recent.front() {
            if now.saturating_duration_since(*front) >= WINDOW {
                self.recent.pop_front();
            } else {
                break;
            }
        }

        if u32::try_from(self.recent.len()).unwrap_or(u32::MAX) >= self.limit_per_minute {
            // Compute retry_after from the oldest in-window entry: that's
            // the first timestamp that will age out. Unwrap is safe
            // because we only hit this branch when len >= limit >= 1.
            let oldest = *self.recent.front().expect("non-empty when over limit");
            let elapsed = now.saturating_duration_since(oldest);
            // ceil to the next whole second so a client that sleeps
            // `retry_after_seconds` exactly is always past the boundary.
            let remaining = WINDOW.saturating_sub(elapsed).as_secs_f64();
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let retry_after_seconds = remaining.ceil().max(1.0) as u64;
            return Err(RateLimited {
                limit_per_minute: self.limit_per_minute,
                retry_after_seconds,
            });
        }

        self.recent.push_back(now);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_limit_disables_rate_limiting() {
        let mut rl = CommitRateLimiter::new(0);
        let t0 = Instant::now();
        for i in 0..10_000 {
            assert!(
                rl.check_and_record_at(t0 + Duration::from_millis(i))
                    .is_ok(),
                "zero limit must never reject"
            );
        }
    }

    #[test]
    fn allows_up_to_limit_then_rejects() {
        let mut rl = CommitRateLimiter::new(3);
        let t0 = Instant::now();

        assert!(rl.check_and_record_at(t0).is_ok());
        assert!(
            rl.check_and_record_at(t0 + Duration::from_millis(100))
                .is_ok()
        );
        assert!(
            rl.check_and_record_at(t0 + Duration::from_millis(200))
                .is_ok()
        );

        let err = rl
            .check_and_record_at(t0 + Duration::from_millis(300))
            .unwrap_err();
        assert_eq!(err.limit_per_minute, 3);
        assert!(err.retry_after_seconds >= 1);
        assert!(err.retry_after_seconds <= 60);
    }

    #[test]
    fn entries_expire_after_window() {
        let mut rl = CommitRateLimiter::new(2);
        let t0 = Instant::now();

        assert!(rl.check_and_record_at(t0).is_ok());
        assert!(rl.check_and_record_at(t0 + Duration::from_secs(1)).is_ok());

        // Over limit immediately after.
        assert!(
            rl.check_and_record_at(t0 + Duration::from_secs(2)).is_err(),
            "third call within the window must reject"
        );

        // After the window has fully elapsed since the oldest entry, the
        // oldest entry evicts and we have capacity again.
        assert!(
            rl.check_and_record_at(t0 + Duration::from_secs(61)).is_ok(),
            "call past the window boundary must succeed"
        );
    }

    #[test]
    fn retry_after_reflects_oldest_entry() {
        let mut rl = CommitRateLimiter::new(2);
        let t0 = Instant::now();
        rl.check_and_record_at(t0).unwrap();
        rl.check_and_record_at(t0 + Duration::from_secs(10))
            .unwrap();

        // Overshoot at t = t0 + 15s. Oldest entry is at t0, ages out at
        // t0 + 60s, so retry_after should be ~45s.
        let err = rl
            .check_and_record_at(t0 + Duration::from_secs(15))
            .unwrap_err();
        assert!(
            (44..=46).contains(&err.retry_after_seconds),
            "expected retry_after ~45s, got {}",
            err.retry_after_seconds
        );
    }

    #[test]
    fn limit_one_is_serial() {
        let mut rl = CommitRateLimiter::new(1);
        let t0 = Instant::now();
        assert!(rl.check_and_record_at(t0).is_ok());
        assert!(
            rl.check_and_record_at(t0 + Duration::from_millis(500))
                .is_err()
        );
        // After the window passes, the single slot refills.
        assert!(rl.check_and_record_at(t0 + Duration::from_secs(61)).is_ok());
    }
}
