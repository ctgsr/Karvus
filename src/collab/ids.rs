//! Ids nobody else hands out: in a shared song every person's new ids come from a range of
//! their own.

use std::cell::Cell;

/// Ids in one person's range.
pub const RANGE: u64 = 1 << 40;

thread_local! {
    /// For ids that are counted from the things there are (0: no shared song is open). The
    /// project belongs to the UI thread, so only that one makes any.
    static NEXT: Cell<u64> = const { Cell::new(0) };
}

/// The id after `top`, or in a shared song one that is new everywhere.
pub fn after(top: u64) -> u64 {
    match NEXT.get() {
        0 => top + 1,
        n => {
            NEXT.set(n + 1);
            n
        }
    }
}

/// A counter, raised above the `used` ids: all of them, or in a shared song those of its range.
pub fn raise(next: u64, used: impl IntoIterator<Item = u64>) -> u64 {
    let r = next / RANGE;
    used.into_iter().filter(|i| *i < super::tree::MAX_ID && (r == 0 || i / RANGE == r)).fold(next, |n, i| n.max(i + 1))
}

/// A range above every id up to `top`.
pub fn above(top: u64) -> u64 {
    top / RANGE + 1
}

/// The first id of range `n`, for the counters of a project.
pub fn first(n: u64) -> u64 {
    n * RANGE + 1
}

/// Count in range `n` from now on (`after` in its upper half, so it doesn't meet the project's
/// own counters). None: the song isn't shared any more.
pub fn enter(n: Option<u64>) {
    NEXT.set(n.map_or(0, |n| n * RANGE + RANGE / 2));
}
