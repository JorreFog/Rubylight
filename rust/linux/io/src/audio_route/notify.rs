//! Wakes the audio upkeep when a device appears, goes or becomes the default.
use crate::pw;
use anyhow::Result;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

/// The upkeep's safety-net poll: it still runs this often with no event.
pub const POLL: Duration = Duration::from_secs(1);
/// The shortest gap between two upkeep rounds.
pub const MIN_GAP: Duration = Duration::from_millis(100);
/// What the upkeep runs when an endpoint changes.
pub type Wake = Arc<dyn Fn() + Send + Sync>;

pub struct EndpointWatch {
    _watch: pw::Watch,
}
impl EndpointWatch {
    pub fn new(wake: Wake) -> Result<Self> {
        pw::connect()?;
        Ok(Self {
            _watch: pw::watch(wake),
        })
    }
}
/// Wait for the next upkeep round: until a wake unparks this thread or
/// [`POLL`] passes, then at least [`MIN_GAP`] after `last_round`.
pub fn park_until_round(last_round: Instant) {
    std::thread::park_timeout(POLL.saturating_sub(last_round.elapsed()));
    let gap = MIN_GAP.saturating_sub(last_round.elapsed());
    if !gap.is_zero() {
        std::thread::sleep(gap);
    }
}
