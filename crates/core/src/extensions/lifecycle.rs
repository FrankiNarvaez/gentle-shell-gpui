//! How the host starts and stops extensions (docs/adr/0005-user-extensions.md):
//! how long a stop is waited for and how many may be active at once.

use std::time::Duration;

/// How long a stopped extension's thread has to end before the host shows it
/// as not stopped. A thread can't be killed: one that hasn't ended isn't
/// started again and its storage isn't deleted until it ends or the app
/// restarts.
pub const STOP_WAIT: Duration = Duration::from_secs(5);

/// The most extensions active at once: running, about to start, or with a
/// thread that hasn't ended since it was stopped (ADR 0005: the aggregate
/// is bounded first by this).
pub const ACTIVE_MAX: usize = 16;

/// Whether one more extension may become active while `active` are.
pub fn has_room(active: usize) -> bool {
    active < ACTIVE_MAX
}

/// Of `waiting` (enabled extensions to start, by id), those that start
/// while `active` are already active: the first by id, until
/// [`ACTIVE_MAX`] are active. The rest don't start.
pub fn to_start(active: usize, mut waiting: Vec<String>) -> Vec<String> {
    waiting.sort();
    waiting.truncate(ACTIVE_MAX.saturating_sub(active));
    waiting
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(range: std::ops::RangeInclusive<usize>) -> Vec<String> {
        range.map(|n| format!("ext-{n:02}")).collect()
    }

    #[test]
    fn the_first_by_id_start_until_the_maximum_is_active() {
        let mut waiting = ids(1..=17);
        waiting.reverse();
        assert_eq!(to_start(0, waiting.clone()), ids(1..=16));
        assert_eq!(to_start(15, waiting.clone()), ids(1..=1));
        assert!(to_start(16, waiting.clone()).is_empty());
        assert!(to_start(20, waiting).is_empty());
        assert_eq!(to_start(14, ids(3..=4)), ids(3..=4));
    }

    #[test]
    fn one_more_fits_only_below_the_maximum() {
        assert!(has_room(0));
        assert!(has_room(ACTIVE_MAX - 1));
        assert!(!has_room(ACTIVE_MAX));
        assert!(!has_room(ACTIVE_MAX + 1));
    }
}
