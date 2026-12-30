//! When something read from the save folder is read again: at most one read
//! at a time, and a change during it means one more.

use std::time::{Duration, Instant};

/// Another PC's snapshots land in the folder at any time: what is on screen
/// is read again when it is drawn after this long.
const STALE: Duration = Duration::from_secs(5);

#[derive(Debug, Default)]
pub(crate) enum Reload {
    /// Never read, or known to be out of date.
    #[default]
    Due,
    /// `again`: something changed since this read began.
    Reading {
        again: bool,
    },
    Read(Instant),
}

impl Reload {
    /// Drawing: start a read? Never while one runs, or every frame of the
    /// spinner would ask for another and none would ever count.
    pub fn due(&self, now: Instant) -> bool {
        match self {
            Reload::Due => true,
            Reload::Reading { .. } => false,
            Reload::Read(at) => now.duration_since(*at) > STALE,
        }
    }

    /// Something changed: true if the caller reads now. If one is running,
    /// its end says to read again.
    pub fn start(&mut self) -> bool {
        let running = matches!(self, Reload::Reading { .. });
        *self = Reload::Reading { again: running };
        !running
    }

    /// The read ended. False: it is out of date already, read again.
    pub fn finish(&mut self, now: Instant) -> bool {
        let fresh = !matches!(self, Reload::Reading { again: true });
        *self = if fresh {
            Reload::Read(now)
        } else {
            Reload::Due
        };
        fresh
    }

    /// What was read is about something else now.
    pub fn expire(&mut self) {
        match self {
            Reload::Reading { again } => *again = true,
            _ => *self = Reload::Due,
        }
    }
}

#[derive(Default)]
pub(crate) struct Watched {
    pub reload: Reload,
    seen: u64,
}

impl Watched {
    pub fn due(&mut self, now: Instant, changes: u64) -> bool {
        if self.seen != changes {
            self.seen = changes;
            self.reload.expire();
        }
        self.reload.due(now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        /// The bug: drawing during a read asked for another one, so a panel
        /// with a spinner read the folder forever. Any mix of draws and
        /// changes settles once the reads end.
        #[test]
        fn reads_always_settle(events in prop::collection::vec(0u8..4, 0..60)) {
            let now = Instant::now();
            let mut reload = Reload::default();
            let mut running = 0;
            let mut unread_change = false;
            for event in events {
                match event {
                    // a frame
                    0 => if reload.due(now) {
                        prop_assert!(reload.start());
                        running += 1;
                        unread_change = false;
                    },
                    // a change that reads at once
                    1 => if reload.start() {
                        running += 1;
                        unread_change = false;
                    } else {
                        unread_change = true;
                    },
                    2 => {
                        reload.expire();
                        unread_change = running > 0;
                    }
                    _ => if running > 0 {
                        running -= 1;
                        // a result older than a change never counts
                        prop_assert_eq!(reload.finish(now), !unread_change);
                    },
                }
                prop_assert!(running <= 1, "one read at a time");
            }
            // only frames from here: at most two more reads
            if running == 1 {
                reload.finish(now);
            }
            let mut reads = 0;
            while reload.due(now) {
                reload.start();
                reload.finish(now);
                reads += 1;
                prop_assert!(reads <= 2);
            }
        }

        #[test]
        fn a_finished_scan_is_always_read(before in 0u8..3, changes in 1u64..5) {
            let now = Instant::now();
            let mut list = Watched::default();
            if before > 0 {
                prop_assert!(list.due(now, 0));
                prop_assert!(list.reload.start());
            }
            if before == 1 {
                prop_assert!(list.reload.finish(now));
                prop_assert!(!list.due(now, 0));
            }
            if before == 2 {
                prop_assert!(!list.due(now, changes));
                prop_assert!(!list.reload.finish(now));
            }
            prop_assert!(list.due(now, changes));
            prop_assert!(list.reload.start());
            prop_assert!(list.reload.finish(now));
            prop_assert!(!list.due(now, changes));
        }
    }
}
