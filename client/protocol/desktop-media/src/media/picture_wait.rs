//! Waiting for the picture of an asynchronous decoder (V4L2 M2M): on its device, as soon as the
//! driver has it, or asking again at a fixed pace where the device is not known.
//!
//! FFmpeg does not hand out the device it opened, so it is found among this process's open files:
//! the one `/dev/video*` that opening the decoder added. FFmpeg polls the same descriptor without
//! waiting in each `avcodec_receive_frame`, so waiting on it between two calls takes nothing from it.

use std::time::Duration;

/// How often a decoder is asked again when its device cannot be waited on, or answered without a
/// picture.
pub const ASYNC_POLL_US: u64 = 250;

/// The wait between two `receive` calls for one frame's picture.
pub struct PictureWait {
    /// The decoder's device; never set outside Linux.
    device: Option<i32>,
    /// The device answered the last wait. If no picture came of it (an event, a damaged buffer, an
    /// error), it may answer at once again.
    answered: bool,
    /// The pictures of this frame's wait so far, as the caller counts them.
    pictures: u32,
}

impl PictureWait {
    pub(super) fn new(device: Option<i32>) -> Self {
        Self { device, answered: false, pictures: 0 }
    }

    /// Returns once the driver has something for the next `receive`, after `left_us` at the latest,
    /// or after [`ASYNC_POLL_US`]. Never spins: an answer that brought no picture (`pictures`, their
    /// number so far, is as before) is followed by a sleep.
    pub fn wait(&mut self, left_us: u64, pictures: u32) {
        self.wait_with(left_us, pictures, device_answers, |us| {
            std::thread::sleep(Duration::from_micros(us));
        });
    }

    fn wait_with(
        &mut self,
        left_us: u64,
        pictures: u32,
        answers: impl FnOnce(i32, u64) -> bool,
        sleep: impl FnOnce(u64),
    ) {
        let in_vain = std::mem::take(&mut self.answered) && pictures == self.pictures;
        self.pictures = pictures;
        match self.device {
            Some(device) if !in_vain => self.answered = answers(device, left_us),
            _ => sleep(ASYNC_POLL_US),
        }
    }
}

/// Whether `device` has a picture or an event, or cannot be asked, within `left_us`.
#[cfg(target_os = "linux")]
fn device_answers(device: i32, left_us: u64) -> bool {
    let mut poll = libc::pollfd { fd: device, events: libc::POLLIN | libc::POLLPRI, revents: 0 };
    let left = libc::timespec {
        tv_sec: (left_us / 1_000_000) as libc::time_t,
        tv_nsec: ((left_us % 1_000_000) * 1_000) as _,
    };
    // SAFETY: one live pollfd and timespec; the decoder keeps `device` open while it is fed.
    unsafe { libc::ppoll(&mut poll, 1, &left, std::ptr::null()) != 0 }
}

#[cfg(not(target_os = "linux"))]
fn device_answers(_: i32, _: u64) -> bool {
    true
}

/// This process's open V4L2 devices.
#[cfg(target_os = "linux")]
pub(super) fn open_devices() -> Vec<i32> {
    use std::os::unix::ffi::OsStrExt;
    let Ok(files) = std::fs::read_dir("/proc/self/fd") else {
        return Vec::new();
    };
    files
        .flatten()
        .filter(|file| {
            std::fs::read_link(file.path())
                .is_ok_and(|to| to.as_os_str().as_bytes().starts_with(b"/dev/video"))
        })
        .filter_map(|file| file.file_name().to_str()?.parse().ok())
        .collect()
}

/// The device a decoder opened between `before` and `now` ([`open_devices`]): the only new one. Two
/// new ones may be another decoder's, so neither is taken.
#[cfg(any(target_os = "linux", test))]
pub(super) fn opened_device(before: &[i32], now: &[i32]) -> Option<i32> {
    let mut new = now.iter().filter(|device| !before.contains(device));
    let device = *new.next()?;
    new.next().is_none().then_some(device)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[derive(Debug, PartialEq)]
    enum Did {
        Device(i32, u64),
        Slept(u64),
    }

    /// What each wait does: whether the device answers it, and the pictures that came until then.
    fn steps(device: Option<i32>, waits: &[(bool, u32)]) -> Vec<Did> {
        let did = RefCell::new(Vec::new());
        let mut wait = PictureWait::new(device);
        for (answer, pictures) in waits {
            wait.wait_with(
                8_000,
                *pictures,
                |device, left_us| {
                    did.borrow_mut().push(Did::Device(device, left_us));
                    *answer
                },
                |us| did.borrow_mut().push(Did::Slept(us)),
            );
        }
        did.into_inner()
    }

    #[test]
    fn a_known_device_is_waited_on_for_all_the_time_that_is_left() {
        assert_eq!(steps(Some(7), &[(false, 0)]), [Did::Device(7, 8_000)]);
    }

    /// A device that answers at once and brings no picture (an error, an event FFmpeg does not
    /// take) would otherwise keep the decode thread busy until the deadline.
    #[test]
    fn a_device_that_answers_without_a_picture_is_asked_at_the_old_pace() {
        assert_eq!(
            steps(Some(7), &[(true, 0); 4]),
            [
                Did::Device(7, 8_000),
                Did::Slept(ASYNC_POLL_US),
                Did::Device(7, 8_000),
                Did::Slept(ASYNC_POLL_US)
            ]
        );
    }

    #[test]
    fn an_earlier_frames_picture_does_not_slow_the_wait_for_the_next() {
        assert_eq!(
            steps(Some(7), &[(true, 0), (true, 1), (true, 2)]),
            [Did::Device(7, 8_000), Did::Device(7, 8_000), Did::Device(7, 8_000)]
        );
    }

    #[test]
    fn without_a_device_the_decoder_is_asked_every_250_us() {
        assert_eq!(steps(None, &[(true, 0), (true, 1)]), [Did::Slept(250), Did::Slept(250)]);
    }

    #[test]
    fn only_the_one_device_a_decoder_opened_is_its_own() {
        assert_eq!(opened_device(&[], &[]), None);
        assert_eq!(opened_device(&[4, 9], &[4, 9]), None);
        assert_eq!(opened_device(&[4, 9], &[4, 9, 12]), Some(12));
        assert_eq!(opened_device(&[9], &[4]), Some(4), "one closed meanwhile");
        assert_eq!(opened_device(&[4], &[4, 9, 12]), None, "whose is which?");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_real_descriptor_answers_when_it_has_something_and_not_before() {
        use std::io::Write;
        use std::os::fd::AsRawFd;
        let (read, mut write) = std::os::unix::net::UnixStream::pair().unwrap();
        let started = std::time::Instant::now();
        assert!(!device_answers(read.as_raw_fd(), 3_000));
        assert!(started.elapsed() >= Duration::from_micros(3_000));
        write.write_all(&[1]).unwrap();
        assert!(device_answers(read.as_raw_fd(), 60_000_000));
        assert!(!open_devices().contains(&read.as_raw_fd()), "a socket is no V4L2 device");
    }
}
