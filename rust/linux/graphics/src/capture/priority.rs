//! Scheduling of the media threads: real-time where the user may use it, as MMCSS gives on
//! Windows, else a better nice value.
use rubylight_linux_io::sched::{Helpers, Raised};

/// Above other programs and below the audio server.
const MEDIA: i32 = 8;

/// The calling thread, raised until this is dropped.
pub struct Priority {
    _raised: Raised,
}
impl Default for Priority {
    fn default() -> Self {
        Self::new()
    }
}
impl Priority {
    pub fn new() -> Self {
        Self {
            _raised: Raised::realtime(MEDIA),
        }
    }
    /// For a borrowed thread: every guard puts its thread back.
    pub fn scoped() -> Self {
        Self::new()
    }
    /// For the threads none of ours may hold up, input first.
    pub fn input() -> Self {
        Self {
            _raised: Raised::realtime(MEDIA + 2),
        }
    }
}

/// NVIDIA's Vulkan driver has a thread of its own that `vkQueueSubmit` waits for now and then, by
/// spinning. When a game uses every core that thread waits for the CPU the encoder spins on, and
/// the stream stands still until the limit for realtime threads ends the priority of all of them.
const DRIVER_THREAD: &str = "[vkrt] Analysis";

/// For the thread that hands the encoder its pictures, once the GPU has had one: the driver's
/// thread goes above it. Without that driver there is nothing to raise.
pub(crate) struct EncoderPriority {
    _raised: Priority,
    _driver: Helpers,
}
impl EncoderPriority {
    pub fn new() -> Self {
        let driver = Helpers::realtime(DRIVER_THREAD, MEDIA + 1);
        tracing::debug!(threads = driver.count(), "graphics driver threads raised");
        Self {
            _driver: driver,
            _raised: Priority::new(),
        }
    }
}
