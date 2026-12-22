//! Plug a virtual display in, watch what the compositor shows, and measure how fast it comes on.
//!
//!     vdisplay 1920x1080@119.88 [--seconds S] [--ppm FILE] [--cycles N] [--off-ms MS]
//!              [--hdr] [--vrr] [--cursor] [--all] [--standby]
//!              [--quiet] [--trace]
//!
//! `--ppm` saves the last picture. `--cycles` turns the display off and on so many times and
//! prints how long each step took; with `--standby` it goes to warm standby instead.

use std::fs::File;
use std::io::{BufWriter, Write};
use std::time::{Duration, Instant};

use rubylight_linux_vdisplay::edid::{Edid, HdrCaps};
use rubylight_linux_vdisplay::{Display, DisplayConfig, Driver, Frame, Mode, Properties, TurnOn};

type Fallible<T> = Result<T, Box<dyn std::error::Error>>;

struct Options {
    mode: Mode,
    seconds: f64,
    ppm: Option<String>,
    cycles: usize,
    off: Duration,
    hdr: bool,
    properties: Properties,
    standby: bool,
    quiet: bool,
    trace: bool,
}

fn parse() -> Fallible<Options> {
    let mut args = std::env::args().skip(1);
    let spec = args
        .next()
        .ok_or("usage: vdisplay WIDTHxHEIGHT@HZ [options]")?;
    let (size, hz) = spec.split_once('@').ok_or("mode is WIDTHxHEIGHT@HZ")?;
    let (width, height) = size.split_once('x').ok_or("mode is WIDTHxHEIGHT@HZ")?;
    let mut options = Options {
        mode: Mode::new(
            width.parse()?,
            height.parse()?,
            (hz.parse::<f64>()? * 1000.0).round() as u32,
        ),
        seconds: 5.0,
        ppm: None,
        cycles: 0,
        off: Duration::from_millis(300),
        hdr: false,
        properties: Properties::empty(),
        standby: false,
        quiet: false,
        trace: false,
    };
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or(format!("{arg} needs a value"));
        match arg.as_str() {
            "--seconds" => options.seconds = value()?.parse()?,
            "--ppm" => options.ppm = Some(value()?),
            "--cycles" => options.cycles = value()?.parse()?,
            "--off-ms" => options.off = Duration::from_millis(value()?.parse()?),
            "--hdr" => {
                options.hdr = true;
                options.properties |= Properties::HDR;
            }
            "--vrr" => options.properties |= Properties::VRR,
            "--cursor" => options.properties |= Properties::CURSOR,
            "--all" => {
                options.hdr = true;
                options.properties = Properties::HDR
                    | Properties::VRR
                    | Properties::CURSOR
                    | Properties::TRANSFORM
                    | Properties::COLOR;
            }
            "--standby" => options.standby = true,
            "--trace" => {
                options.quiet = true;
                options.trace = true;
            }
            "--quiet" => options.quiet = true,
            other => return Err(format!("unknown option {other}").into()),
        }
    }
    Ok(options)
}

fn config(options: &Options) -> DisplayConfig {
    let identity = *b"vdisplay example";
    let mut config = DisplayConfig::for_client(identity, "Example", options.mode);
    config.properties = options.properties;
    let mut edid = Edid::for_client(identity, "Example", options.mode);
    if options.hdr {
        edid = edid.with_hdr(HdrCaps::default());
    }
    config.edid = edid.build();
    config
}

fn write_ppm(frame: &Frame, path: &str) -> Fallible<()> {
    let image = frame.map()?;
    let mut out = BufWriter::new(File::create(path)?);
    write!(out, "P6\n{} {}\n255\n", image.width(), image.height())?;
    let fourcc = image.fourcc().to_le_bytes();
    for y in 0..image.height() {
        for px in image.row(y).as_chunks::<4>().0 {
            let value = u32::from_le_bytes(*px);
            let rgb = match &fourcc {
                b"XR24" | b"AR24" => [px[2], px[1], px[0]],
                b"XB24" | b"AB24" => [px[0], px[1], px[2]],
                b"XR30" | b"AR30" => [value >> 22, value >> 12, value >> 2].map(|c| c as u8),
                b"XB30" | b"AB30" => [value >> 2, value >> 12, value >> 22].map(|c| c as u8),
                other => return Err(format!("no PPM of {}", String::from_utf8_lossy(other)).into()),
            };
            out.write_all(&rgb)?;
        }
    }
    Ok(out.flush()?)
}

fn watch(display: &Display, options: &Options) -> Fallible<()> {
    let end = Instant::now() + Duration::from_secs_f64(options.seconds);
    let (mut frames, mut last) = (0u64, None);
    while let Some(left) = end.checked_duration_since(Instant::now()) {
        let ready = display.wait(Some(left))?;
        if ready.gone {
            return Err("the display is gone".into());
        }
        if ready.state {
            let state = display.state()?;
            let cursor = display.cursor(0)?;
            if !options.quiet {
                let image = cursor
                    .image
                    .as_ref()
                    .map(|image| (image.width, image.height));
                println!(
                    "{state:?}\ncursor visible {} at {},{} hotspot {:?} image {} {image:?}",
                    cursor.visible, cursor.x, cursor.y, cursor.hotspot, cursor.image_serial
                );
            }
        }
        if let Some(frame) = display.acquire()? {
            frames += 1;
            if options.trace {
                let info = frame.info();
                println!(
                    "frame {} of buffer {}: full {}, damage {:?}, {} dropped",
                    info.sequence, info.buffer_id, info.full_damage, info.damage, info.dropped
                );
            }
            if frames == 1 {
                println!("first frame {:?}", frame.info());
            }
            last = Some(frame.info().sequence);
        }
    }
    println!("{frames} frames, last {last:?}\n{:?}", display.stats()?);
    if let Some(path) = &options.ppm {
        let frame = display.acquire_latest()?.ok_or("no frame to save")?;
        frame.wait_rendered(Some(Duration::from_secs(5)))?;
        write_ppm(&frame, path)?;
        println!("saved {path}");
    }
    Ok(())
}

fn first_frame(display: &Display) -> Fallible<TurnOn> {
    if !display.wait_lit(Duration::from_secs(20))? {
        return Err("no frame within 20 s".into());
    }
    display.acquire()?.ok_or("the frame went away")?;
    Ok(display.state()?.turn_on)
}

fn cycles(driver: &Driver, options: &Options) -> Fallible<()> {
    let mut steps: [(&str, Vec<f64>); 7] = [
        ("create call", vec![]),
        ("remove call", vec![]),
        ("on to hotplug event", vec![]),
        ("on to compositor probe", vec![]),
        ("on to mode set", vec![]),
        ("on to first frame", vec![]),
        ("on to frame acquired", vec![]),
    ];
    let config = config(options);
    let mut standing = None;
    let mut replugged = 0;
    for _ in 0..options.cycles {
        let start = Instant::now();
        let display = match standing.take() {
            Some(display) => {
                Display::set_standby(&display, false)?;
                display
            }
            None => driver.create(&config)?,
        };
        steps[0].1.push(start.elapsed().as_secs_f64() * 1e6);
        let waited = Instant::now();
        let on = first_frame(&display)?;
        replugged += usize::from(waited.elapsed() >= Duration::from_secs(1));
        let since = |at: u64| at.saturating_sub(on.on_ns) as f64 / 1e3;
        for (step, at) in [
            on.hotplug_ns,
            on.probe_ns,
            on.modeset_ns,
            on.first_frame_ns,
            on.first_acquire_ns,
        ]
        .into_iter()
        .enumerate()
        {
            if at != 0 {
                steps[step + 2].1.push(since(at));
            }
        }
        let start = Instant::now();
        if options.standby {
            display.set_standby(true)?;
            standing = Some(display);
        } else {
            display.remove()?;
        }
        steps[1].1.push(start.elapsed().as_secs_f64() * 1e6);
        std::thread::sleep(options.off);
    }
    println!(
        "{} times on, {replugged} of them slower than 1 s and replugged",
        options.cycles
    );
    println!(
        "{:<24} {:>9} {:>9} {:>9} {:>9} us",
        "", "p50", "p95", "p99", "max"
    );
    for (name, values) in &mut steps {
        if values.is_empty() {
            continue;
        }
        values.sort_by(f64::total_cmp);
        let at = |q: f64| values[((values.len() - 1) as f64 * q).round() as usize];
        println!(
            "{name:<24} {:>9.1} {:>9.1} {:>9.1} {:>9.1}",
            at(0.5),
            at(0.95),
            at(0.99),
            at(1.0)
        );
    }
    Ok(())
}

fn main() -> Fallible<()> {
    let options = parse()?;
    let driver = Driver::open()?;
    if options.cycles > 0 {
        return cycles(&driver, &options);
    }
    println!("{:?}", driver.info());
    let display = driver.create(&config(&options))?;
    println!("{:?}", display.id());
    watch(&display, &options)
}
