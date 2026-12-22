//! Captures for some seconds and reports how old the pictures are, from the stamp that
//! tests/linux/motion.c draws into them.
//!
//!     probe [SECONDS] [OUTPUT] [--cursor] [--gpu] [--hold MILLISECONDS]
#[cfg(target_os = "linux")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use rubylight_linux_wlcapture::{Capture, DmaBuf, Options, monotonic_ns};
    use std::time::{Duration, Instant};
    let mut args = std::env::args().skip(1);
    let (mut seconds, mut hold, mut options) = (5.0, 0, Options::default());
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--cursor" => options.cursor = true,
            "--gpu" => options.dmabuf = Some(DmaBuf::default()),
            "--hold" => hold = args.next().ok_or("--hold needs a time")?.parse()?,
            other => match other.parse() {
                Ok(number) => seconds = number,
                Err(_) => options.output = Some(other.into()),
            },
        }
    }
    println!("outputs: {:?}", Capture::list()?);
    let begin = Instant::now();
    let mut capture = Capture::open(&options)?;
    let first = capture
        .next(Some(begin + Duration::from_secs(5)))?
        .ok_or("no picture")?;
    println!(
        "{}: first picture after {:.1} ms, {}x{} {}",
        capture.protocol(),
        begin.elapsed().as_secs_f64() * 1e3,
        first.width(),
        first.height(),
        String::from_utf8_lossy(&first.fourcc().to_le_bytes())
    );
    drop(first);
    let (mut count, mut last, mut repeats, mut missed) = (0u32, 0u32, 0u32, 0u32);
    let (mut fresh, mut last_seen) = (0u32, 0u32);
    let (mut ages, mut lags) = (Vec::new(), Vec::new());
    let end = Instant::now() + Duration::from_secs_f64(seconds);
    while let Some(frame) = capture.next(Some(end))? {
        count += 1;
        if frame.presented_ns > 0 {
            lags.push((frame.arrived_ns as f64 - frame.presented_ns as f64) / 1e6);
        }
        if let Some(bytes) = frame.bytes() {
            let white = |x: usize, y: usize| bytes[y * frame.stride() as usize + x * 4 + 1] > 127;
            let word = |row: usize| {
                (0..32).fold(0u32, |word, bit| {
                    word | u32::from(white(72 + bit * 16, 20 + row * 24)) << bit
                })
            };
            if word(3) == 0xB17E_2212 {
                let (sequence, stamp) = (word(0), u64::from(word(1)) | u64::from(word(2)) << 32);
                repeats += u32::from(sequence == last);
                if last > 0 && sequence > last + 1 {
                    missed += sequence - last - 1;
                }
                last = sequence;
                let age = (monotonic_ns() as f64 - stamp as f64) / 1e6;
                if std::env::var_os("RL_RAW").is_some() {
                    println!("{sequence} {age:.2}");
                }
                // Something may lie over the stamp for a moment, such as a viewer's hint.
                if (-1.0..60_000.0).contains(&age) {
                    ages.push(age);
                }
                fresh += u32::from(sequence != last_seen);
                last_seen = sequence;
            }
        }
        std::thread::sleep(Duration::from_millis(hold));
        if Instant::now() >= end {
            break;
        }
    }
    let report = |name: &str, values: &mut Vec<f64>| {
        values.sort_by(f64::total_cmp);
        if let [first, .., last] = values[..] {
            let at = |q: f64| values[(values.len() as f64 * q) as usize];
            println!(
                "{name}: min {first:.2}, median {:.2}, p99 {:.2}, max {last:.2} ms",
                at(0.5),
                at(0.99)
            );
        }
    };
    report("age of the picture when it arrives", &mut ages);
    report("arrival after the compositor's time", &mut lags);
    println!(
        "{:.1} pictures/s, {:.1} new, {repeats} repeated, {missed} missed",
        f64::from(count) / seconds,
        f64::from(fresh) / seconds
    );
    Ok(())
}
#[cfg(not(target_os = "linux"))]
fn main() {}
