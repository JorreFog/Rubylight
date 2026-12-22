//! The way pictures take to the encoder: as GPU buffers while the encoder's GPU imports them,
//! through memory otherwise. Whether it does is learnt once and kept for the process.
use rubylight_linux_wlcapture::Share;
use std::sync::{Mutex, MutexGuard, PoisonError};

/// Who made a picture's buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Maker {
    /// The compositor, into a buffer of the capture.
    Capture,
    /// The compositor or a game, for a Rubylight virtual display.
    Display,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Route {
    SameGpu,
    TwoGpus,
    Memory,
}
impl Route {
    /// For the log.
    pub fn name(self) -> &'static str {
        match self {
            Self::SameGpu => "GPU buffers, drawn and encoded on one GPU",
            Self::TwoGpus => "linear GPU buffers, drawn on one GPU and encoded on another",
            Self::Memory => "shared memory, uploaded by the encoder",
        }
    }
}
/// What is known of an encoder's GPU and one maker's buffers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Import {
    Untried,
    Works,
    Refused,
}
/// The route for pictures the compositor shares as `share`; `None` when it shares memory only.
/// Two GPUs are not trusted before a picture went across: `true` asks for that test.
pub(crate) fn route(software: bool, share: Option<Share>, import: Import) -> (Route, bool) {
    match (share, import) {
        _ if software => (Route::Memory, false),
        (None, _) | (_, Import::Refused) => (Route::Memory, false),
        (Some(Share::SameGpu), _) => (Route::SameGpu, false),
        (Some(Share::Linear), import) => (Route::TwoGpus, import == Import::Untried),
    }
}

/// By the encoder's GPU, as `Device::key` names it.
static KNOWN: Mutex<Vec<(usize, Maker, bool)>> = Mutex::new(Vec::new());
fn known() -> MutexGuard<'static, Vec<(usize, Maker, bool)>> {
    KNOWN.lock().unwrap_or_else(PoisonError::into_inner)
}
pub(crate) fn import(gpu: usize, maker: Maker) -> Import {
    match known().iter().find(|(g, m, _)| (*g, *m) == (gpu, maker)) {
        None => Import::Untried,
        Some((_, _, true)) => Import::Works,
        Some((_, _, false)) => Import::Refused,
    }
}
pub(crate) fn learn(gpu: usize, maker: Maker, works: bool) {
    let mut known = known();
    known.retain(|(g, m, _)| (*g, *m) != (gpu, maker));
    known.push((gpu, maker, works));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_go_through_memory_only_when_no_gpu_buffer_reaches_the_encoder() {
        use Import::{Refused, Untried, Works};
        let one = Some(Share::SameGpu);
        let two = Some(Share::Linear);
        assert_eq!(route(false, one, Untried), (Route::SameGpu, false));
        // The encoder said no to a buffer of its own GPU.
        assert_eq!(route(false, one, Refused), (Route::Memory, false));
        assert_eq!(route(false, two, Untried), (Route::TwoGpus, true));
        assert_eq!(route(false, two, Works), (Route::TwoGpus, false));
        assert_eq!(route(false, two, Refused), (Route::Memory, false));
        assert_eq!(route(false, None, Works), (Route::Memory, false));
        for import in [Untried, Works, Refused] {
            assert_eq!(route(true, two, import), (Route::Memory, false));
        }
    }
    #[test]
    fn what_a_gpu_imports_is_kept_for_each_maker() {
        let gpu = usize::MAX;
        assert_eq!(import(gpu, Maker::Capture), Import::Untried);
        learn(gpu, Maker::Capture, true);
        learn(gpu, Maker::Display, false);
        assert_eq!(import(gpu, Maker::Capture), Import::Works);
        assert_eq!(import(gpu, Maker::Display), Import::Refused);
        learn(gpu, Maker::Capture, false);
        assert_eq!(import(gpu, Maker::Capture), Import::Refused);
    }
}
