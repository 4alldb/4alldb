// SPDX-License-Identifier: AGPL-3.0-only
//! Group commit (Request Batch): statements commit without fsync under the write lock, then wait
//! on a shared durability barrier. One barrier flush (an empty `Durability::Immediate` commit)
//! makes every earlier commit durable, so concurrent writers pay a single fsync (FR-83, NFR-03).

use std::sync::{Condvar, Mutex};

#[derive(Default)]
struct State {
    /// Barrier requests issued so far.
    wanted: u64,
    /// Highest request covered by a finished flush.
    flushed: u64,
    flushing: bool,
}

#[derive(Default)]
pub(crate) struct GroupSync {
    state: Mutex<State>,
    cv: Condvar,
}

impl GroupSync {
    /// Returns once a flush that started after this call has succeeded. The first waiter flushes
    /// for everyone queued with it; a failed flush wakes the others, and one of them retries.
    pub(crate) fn barrier<T, E>(
        &self,
        begin: impl Fn() -> Result<T, E>,
        finish: impl Fn(T) -> Result<(), E>,
    ) -> Result<(), E> {
        let mut s = self.state.lock().unwrap_or_else(|p| p.into_inner());
        s.wanted += 1;
        let mine = s.wanted;
        loop {
            if s.flushed >= mine {
                return Ok(());
            }
            if s.flushing {
                s = self.cv.wait(s).unwrap_or_else(|p| p.into_inner());
                continue;
            }
            s.flushing = true;
            drop(s);
            // `begin` may wait for other writers: count what is queued only once it returns,
            // so the flush covers every commit made while it waited.
            let started = begin();
            let (covers, result) = match started {
                Ok(t) => {
                    let covers = self.state.lock().unwrap_or_else(|p| p.into_inner()).wanted;
                    (covers, finish(t))
                }
                Err(e) => (0, Err(e)),
            };
            s = self.state.lock().unwrap_or_else(|p| p.into_inner());
            s.flushing = false;
            if result.is_ok() {
                s.flushed = covers;
            }
            self.cv.notify_all();
            result?;
        }
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test code: a failed unwrap is the test failure"
)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    // @id TEST-UNIT-gc-100 @fr FR-83 @nfr NFR-03 @type UNIT
    #[test]
    fn concurrent_waiters_share_flushes_and_each_one_returns_only_after_a_flush() {
        let gc = GroupSync::default();
        let flushes = AtomicU64::new(0);
        std::thread::scope(|s| {
            for _ in 0..16 {
                s.spawn(|| {
                    let before = flushes.load(Ordering::SeqCst);
                    gc.barrier(
                        || -> Result<(), ()> {
                            std::thread::sleep(Duration::from_millis(40));
                            Ok(())
                        },
                        |()| {
                            flushes.fetch_add(1, Ordering::SeqCst);
                            Ok(())
                        },
                    )
                    .unwrap();
                    assert!(
                        flushes.load(Ordering::SeqCst) > before,
                        "returned without a flush"
                    );
                });
            }
        });
        let n = flushes.load(Ordering::SeqCst);
        assert!(
            (1..=4).contains(&n),
            "16 waiters must share flushes, got {n}"
        );
    }

    // @id TEST-UNIT-gc-101 @fr FR-83 @nfr NFR-03 @type UNIT
    #[test]
    fn a_failed_flush_is_reported_and_the_next_waiter_retries_instead_of_assuming_durability() {
        let gc = GroupSync::default();
        assert_eq!(
            gc.barrier(|| Ok(()), |()| Err::<(), _>("disk")),
            Err("disk")
        );
        assert_eq!(gc.barrier(|| Ok(()), |()| Ok::<(), &str>(())), Ok(()));
        let calls = AtomicU64::new(0);
        // Failure first, then success: the barrier must not report Ok without a successful flush.
        let r = gc.barrier(
            || Ok(()),
            |()| {
                if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                    Err("x")
                } else {
                    Ok(())
                }
            },
        );
        assert_eq!(r, Err("x"));
        assert_eq!(gc.state.lock().unwrap().flushed, 2);
    }
}
