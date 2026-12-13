//! An inference that never returns (an NPU request across a suspend can hang,
//! vinoSearch#290) can't be cancelled from another thread, so the runner's
//! worker leaves the process and its supervisor starts it again.
//!
//! The clock is `Instant`, CLOCK_MONOTONIC, which stops while the system
//! sleeps: time asleep doesn't count toward the limit.

use openvino::InferRequest;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Well past the slowest request on CPU, and past the text stage's own wait.
pub const LIMIT: Duration = Duration::from_secs(180);
const EVERY: Duration = Duration::from_secs(5);
/// EX_SOFTWARE: the supervisor restarts anything but a clean stop.
const HUNG: i32 = 70;

/// When the request in flight started, in ms after `epoch()` plus one; 0 with none.
static STARTED: AtomicU64 = AtomicU64::new(0);

fn epoch() -> Instant {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    *EPOCH.get_or_init(Instant::now)
}

fn now_ms() -> u64 {
    epoch().elapsed().as_millis() as u64
}

/// Marks a request in flight until dropped.
pub struct Busy(());

impl Busy {
    pub fn start() -> Self {
        STARTED.store(now_ms() + 1, Ordering::Relaxed);
        Busy(())
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        STARTED.store(0, Ordering::Relaxed);
    }
}

pub fn infer(request: &mut InferRequest) -> std::result::Result<(), openvino::InferenceError> {
    let _busy = Busy::start();
    request.infer()
}

/// How long the request in flight has run, `now` ms after the epoch.
fn running(started: u64, now: u64) -> Option<Duration> {
    (started != 0).then(|| Duration::from_millis(now.saturating_sub(started - 1)))
}

/// Exit the process once a request runs past `limit`. For the runner's
/// worker only: a command run by hand has no supervisor to restart it.
pub fn spawn(limit: Duration) {
    epoch();
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(EVERY);
            let Some(ran) = running(STARTED.load(Ordering::Relaxed), now_ms()) else {
                continue;
            };
            if ran > limit {
                eprintln!(
                    "an inference has run {} s without returning; restarting to free the device",
                    ran.as_secs()
                );
                // SAFETY: _exit only ends the process. exit() would run
                // OpenVINO's destructors, which can wait on the hung request.
                unsafe { libc::_exit(HUNG) };
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_request_in_flight_has_run_for_a_while() {
        assert_eq!(running(0, 5_000), None);
        assert_eq!(running(1, 5_000), Some(Duration::from_secs(5)));
        assert_eq!(running(1_001, 1_000), Some(Duration::ZERO));
    }
}
