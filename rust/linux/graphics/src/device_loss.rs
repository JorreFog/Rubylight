//! A GPU that reset or went away under the stream.

/// The errno the kernel or a driver library gave.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeviceLost(pub i32);

impl DeviceLost {
    /// `ENODEV` is an unplugged GPU, `ECANCELED` and `EIO` a context lost in a reset.
    pub fn from_errno(code: i32) -> Option<Self> {
        matches!(code, libc::ENODEV | libc::ECANCELED | libc::EIO).then_some(Self(code))
    }
    /// Only a loss that somebody classified counts: an `EIO` anywhere else is a file's.
    pub fn from_error(error: &anyhow::Error) -> Option<Self> {
        error
            .downcast_ref::<Self>()
            .or_else(|| error.chain().find_map(|cause| cause.downcast_ref()))
            .copied()
    }
}
impl std::fmt::Display for DeviceLost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "GPU device lost: {}",
            std::io::Error::from_raw_os_error(self.0)
        )
    }
}
impl std::error::Error for DeviceLost {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_loss_is_found_under_and_over_other_errors() {
        let loss = DeviceLost::from_errno(libc::ENODEV).unwrap();
        for error in [
            anyhow::Error::new(loss).context("encoding failed"),
            anyhow::anyhow!("no picture")
                .context(loss)
                .context("capture"),
        ] {
            assert_eq!(DeviceLost::from_error(&error), Some(loss));
        }
        let file = anyhow::Error::from(std::io::Error::from_raw_os_error(libc::EIO));
        assert_eq!(DeviceLost::from_error(&file), None);
        assert_eq!(DeviceLost::from_errno(libc::EAGAIN), None);
    }
}
