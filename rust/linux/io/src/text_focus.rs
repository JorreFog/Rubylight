//! Which text field has the focus, for a client's on-screen keyboard.
use anyhow::{Result, bail};
use butterpollo_input_policy::text_input::{Focused, Watch};

/// Not offered: the watcher reports that it cannot start.
pub struct FocusWatch(std::convert::Infallible);
impl FocusWatch {
    pub fn start_with_prepare(
        _max_text: usize,
        _prepare: impl Fn(&mut Option<Focused>) + Send + 'static,
        _report: impl Fn(Option<Focused>) + Send + 'static,
        _failed: impl Fn(anyhow::Error) + Send + 'static,
    ) -> Result<Self> {
        bail!("text field focus is not available on this desktop")
    }
    pub fn set(&self, _watch: Watch) {
        match self.0 {}
    }
}
