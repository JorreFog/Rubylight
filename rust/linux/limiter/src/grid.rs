//! When a frame's time is over.

/// Frames a period apart on a grid of their own. A late frame does not move those after it: they
/// come sooner until they are back in their places, and with them the host's place for them within
/// a refresh of the client's display.
#[derive(Debug, Default)]
pub struct Grid {
    due: u64,
}
impl Grid {
    /// A frame was presented at `now`. Gives the time until which the game waits, all in
    /// nanoseconds. A `period` of 0 is no limit.
    pub fn next(&mut self, now: u64, period: u64) -> Option<u64> {
        if period == 0 {
            self.due = 0;
            return None;
        }
        if self.due == 0 {
            self.due = now;
            return None;
        }
        self.due = (self.due + period).min(now + period);
        if self.due > now {
            return Some(self.due);
        }
        // Whole frames that were missed are not made up for.
        self.due += (now - self.due) / period * period;
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PERIOD: u64 = 8_000;

    /// When frames are presented whose work takes the times in `work`.
    fn presented(work: &[u64]) -> Vec<u64> {
        let (mut grid, mut now) = (Grid::default(), 1_000_000);
        work.iter()
            .map(|work| {
                now += work;
                let at = now;
                now = grid.next(now, PERIOD).unwrap_or(now);
                at - 1_000_000
            })
            .collect()
    }

    #[test]
    fn a_late_frame_leaves_the_others_in_their_places() {
        let mut work = [500; 12];
        work[0] = 0;
        work[5] = 12_500;
        let at = presented(&work);
        assert_eq!(at[4], 3 * PERIOD + 500);
        // Its place was at 4 periods, and it came 4500 after the end of its time.
        assert_eq!(at[5], 4 * PERIOD + 12_500);
        assert_eq!(at[6], at[5] + 500);
        assert_eq!(at[7], 6 * PERIOD + 500);
        assert_eq!(at[11], 10 * PERIOD + 500);
    }
    #[test]
    fn a_long_pause_is_not_made_up_for() {
        let mut work = [500; 8];
        work[0] = 0;
        work[4] = 10 * PERIOD + 100;
        let at = presented(&work);
        assert!(at[6] - at[4] >= PERIOD, "{at:?}");
        assert_eq!((at[7] - at[2]) % PERIOD, 0, "{at:?}");
    }
    #[test]
    fn a_game_below_the_limit_never_waits() {
        let (mut grid, mut now) = (Grid::default(), 5);
        for _ in 0..100 {
            assert_eq!(grid.next(now, PERIOD), None);
            now += PERIOD * 5 / 4;
        }
    }
    #[test]
    fn a_new_or_lifted_limit_counts_at_once() {
        let mut grid = Grid::default();
        assert_eq!(grid.next(100, PERIOD), None);
        assert_eq!(grid.next(200, PERIOD), Some(100 + PERIOD));
        assert_eq!(grid.next(100 + PERIOD, 2 * PERIOD), Some(100 + 3 * PERIOD));
        assert_eq!(grid.next(100 + 3 * PERIOD, 0), None);
        assert_eq!(grid.next(500 + 3 * PERIOD, PERIOD), None);
    }
}
