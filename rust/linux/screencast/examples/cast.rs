//! Shows what the desktop's screen cast delivers: `cast [mutter|kwin|portal] [OUTPUT] [SECONDS]`.
//! `virtual:WIDTHxHEIGHT@HERTZ` as the output makes KWin a display first and times each step.
#[cfg(target_os = "linux")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use rubylight_linux_desktop as desktop;
    use rubylight_linux_screencast::{Capture, Options, VirtualOutput, Way};
    use std::time::{Duration, Instant};
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let way = match arguments.first().map(String::as_str) {
        Some("mutter") => Some(Way::Mutter),
        Some("kwin") => Some(Way::Kwin),
        Some("portal") => Some(Way::Portal),
        _ => None,
    };
    let connection = wayland_client::Connection::connect_to_env().ok();
    let mut made = None;
    if let Some(mode) = arguments
        .get(1)
        .and_then(|name| name.strip_prefix("virtual:"))
    {
        let numbers: Vec<u32> = mode
            .split(['x', '@'])
            .filter_map(|n| n.parse().ok())
            .collect();
        let [width, height, hertz] = numbers[..] else {
            return Err("virtual:WIDTHxHEIGHT@HERTZ".into());
        };
        let began = Instant::now();
        let output = VirtualOutput::create(
            connection.as_ref().ok_or("no compositor")?,
            "test",
            "Test",
            (width, height),
        )?;
        println!("{} made after {:?}", output.name(), began.elapsed());
        let mode = desktop::Mode {
            width,
            height,
            refresh_mhz: hertz * 1000,
        };
        desktop::add_mode(output.name(), mode)?;
        println!("mode listed after {:?}", began.elapsed());
        desktop::apply(&[desktop::Change {
            mode: Some(mode),
            ..desktop::Change::of(output.name())
        }])?;
        println!("mode set after {:?}", began.elapsed());
        for head in desktop::heads()? {
            println!(
                "  {} {:?} at {:?} primary {}",
                head.name, head.mode, head.position, head.primary
            );
        }
        made = Some(output);
    }
    let options = Options {
        connection,
        output: made
            .as_ref()
            .map(|output| output.name().to_owned())
            .or_else(|| arguments.get(1).filter(|name| *name != "-").cloned()),
        cursor: true,
        refresh_mhz: 60_000,
        permission: std::env::var_os("PERMISSION").map(Into::into),
        ..Options::default()
    };
    let started = Instant::now();
    let mut capture = match way {
        Some(way) => Capture::open_way(way, &options),
        None => Capture::open(&options),
    }?;
    println!(
        "{} opened after {:?}",
        capture.protocol(),
        started.elapsed()
    );
    let seconds = arguments.get(2).and_then(|s| s.parse().ok()).unwrap_or(3);
    let end = Instant::now() + Duration::from_secs(seconds);
    let (mut count, mut last, mut sums) = (0, 0, std::collections::HashSet::new());
    let mut intervals = Vec::new();
    while let Some(frame) = capture.next(Some(end))? {
        if count == 0 {
            println!(
                "first picture after {:?}: {}x{} {:08x} stride {} GPU buffer {}",
                started.elapsed(),
                frame.width(),
                frame.height(),
                frame.fourcc(),
                frame.stride(),
                frame.dmabuf().is_some()
            );
        }
        if let Some(bytes) = frame.bytes() {
            sums.insert(bytes.iter().step_by(97).map(|b| u64::from(*b)).sum::<u64>());
        }
        assert!(frame.presented_ns() >= last, "time went back");
        if last > 0 {
            intervals.push((frame.presented_ns() - last) / 1000);
        }
        last = frame.presented_ns();
        count += 1;
    }
    println!("{count} pictures in {seconds} s, {} different", sums.len());
    intervals.sort_unstable();
    if let (Some(middle), Some(most)) = (intervals.get(intervals.len() / 2), intervals.last()) {
        println!("between pictures: median {middle} us, most {most} us");
    }
    drop(capture);
    let began = Instant::now();
    if let Some(output) = made.take() {
        let name = output.name().to_owned();
        drop(output);
        while desktop::heads()?.iter().any(|head| head.name == name) {}
        println!("{name} is gone after {:?}", began.elapsed());
    }
    Ok(())
}
#[cfg(not(target_os = "linux"))]
fn main() {}
