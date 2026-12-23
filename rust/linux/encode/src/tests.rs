//! Encodes a moving picture with the encoders on the CPU and decodes it with the `ffmpeg`
//! program, which reports what a client would see.
use super::*;
use std::{io::Write, process::Command, time::Instant};

fn settings(codec: Codec, width: u32, height: u32) -> Settings {
    Settings {
        backend: Backend::Software,
        codec,
        device: None,
        width,
        height,
        fps: (60, 1),
        bitrate_kbps: 10_000,
        vbv_kbits: 10_000 / 60 * 3 / 2,
        slices: 4,
        threads: 4,
        references: 5,
        ten_bit: false,
        yuv444: false,
        whole_frames: false,
        colour: Colour::BT709,
        hdr: None,
        preset: None,
        nvenc: Nvenc::default(),
        options: None,
    }
}
fn draw(encoder: &mut Encoder, s: &Settings, frame: usize) {
    let shift = if s.ten_bit { 2 } else { 0 };
    for (p, plane) in encoder.planes().unwrap().into_iter().enumerate() {
        for (y, row) in plane.data.chunks_mut(plane.stride).enumerate() {
            let value = |x: usize| match p {
                0 => 40 + ((x + frame * 8) / 16 * 23 + y / 16 * 37) % 160,
                _ => 100 + (x / 2 / 32 + y / 32 + p) % 40,
            };
            if s.ten_bit {
                for (x, sample) in row.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                    sample.copy_from_slice(&((value(x) << shift) as u16).to_ne_bytes());
                }
            } else {
                for (x, sample) in row.iter_mut().enumerate() {
                    *sample = value(x) as u8;
                }
            }
        }
    }
}
/// Every picture's packets, `(bytes, last, keyframe)`.
fn encode(encoder: &mut Encoder, number: usize, key: bool) -> Vec<(Vec<u8>, bool, bool)> {
    let mut packets = Vec::new();
    let keyframe = encoder
        .encode(number as i64, key, &mut |p| {
            packets.push((p.data.to_vec(), p.last, p.keyframe));
        })
        .unwrap();
    assert!(packets.iter().all(|p| p.2 == keyframe), "{number}");
    let last = packets.iter().position(|p| p.1);
    assert_eq!(last, Some(packets.len() - 1), "{number}");
    packets
}
/// The decoder's errors and how many pictures it saw.
fn decode(codec: Codec, stream: &[u8], name: &str) -> (String, usize, String) {
    let extension = ["h264", "hevc", "obu"][codec as usize];
    let path = std::env::temp_dir().join(format!("rl-{}-{name}.{extension}", std::process::id()));
    std::fs::File::create(&path)
        .unwrap()
        .write_all(stream)
        .unwrap();
    let run = Command::new("ffmpeg")
        .args(["-nostdin", "-v", "error", "-err_detect", "explode", "-i"])
        .arg(&path)
        .args(["-f", "framemd5", "-"])
        .output()
        .expect("these tests need the ffmpeg program");
    let probe = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_streams",
            "-show_frames",
            "-read_intervals",
            "%+#1",
        ])
        .arg(&path)
        .output()
        .unwrap();
    std::fs::remove_file(&path).unwrap();
    let pictures = String::from_utf8_lossy(&run.stdout)
        .lines()
        .filter(|l| !l.starts_with('#'))
        .count();
    (
        String::from_utf8_lossy(&run.stderr).into_owned(),
        pictures,
        String::from_utf8_lossy(&probe.stdout).into_owned(),
    )
}
fn stream(s: &Settings, frames: usize, name: &str) -> String {
    let mut encoder = Encoder::open(s).unwrap();
    let mut bytes = Vec::new();
    for i in 0..frames {
        draw(&mut encoder, s, i);
        let packets = encode(&mut encoder, i, i == frames / 2);
        assert_eq!(packets[0].2, i == 0 || i == frames / 2, "{name} {i}");
        bytes.extend(packets.into_iter().flat_map(|p| p.0));
    }
    let (errors, pictures, info) = decode(s.codec, &bytes, name);
    assert_eq!((errors.as_str(), pictures), ("", frames), "{name}");
    assert!(info.contains("has_b_frames=0"), "{name}: {info}");
    info
}

#[test]
fn h264_comes_in_slices_and_decodes() {
    let s = settings(Codec::H264, 640, 360);
    let mut encoder = Encoder::open(&s).unwrap();
    draw(&mut encoder, &s, 0);
    let packets = encode(&mut encoder, 0, false);
    assert_eq!(packets.len(), 4);
    // The parameter sets lead the first slice.
    assert_eq!(packets[0].0[4] & 31, 7);
    drop(encoder);
    stream(&s, 30, "h264");
    let whole = Settings {
        whole_frames: true,
        ..s.clone()
    };
    let mut encoder = Encoder::open(&whole).unwrap();
    draw(&mut encoder, &whole, 0);
    assert_eq!(encode(&mut encoder, 0, false).len(), 1);
    drop(encoder);
    stream(&whole, 10, "h264-whole");
}
#[test]
fn h264_in_10_bits_and_444() {
    for (ten_bit, yuv444, format) in [
        (true, false, "pix_fmt=yuv420p10le"),
        (false, true, "pix_fmt=yuv444p\n"),
    ] {
        let s = Settings {
            ten_bit,
            yuv444,
            ..settings(Codec::H264, 640, 360)
        };
        let info = stream(&s, 10, format.trim());
        assert!(info.contains(format), "{info}");
    }
}
#[test]
fn hevc_and_av1_decode_with_colour_and_hdr() {
    let hdr = Hdr {
        primaries: [[34000, 16000], [13250, 34500], [7500, 3000]],
        white_point: [15635, 16450],
        max_luminance: 10_000_000,
        min_luminance: 50,
        max_cll: 1000,
        max_fall: 400,
    };
    for codec in [Codec::Hevc, Codec::Av1] {
        let info = stream(&settings(codec, 640, 360), 20, "sdr");
        assert!(info.contains("color_space=bt709"), "{info}");
        let s = Settings {
            ten_bit: true,
            colour: Colour::BT2020_PQ,
            hdr: Some(hdr),
            ..settings(codec, 640, 360)
        };
        let info = stream(&s, 20, "hdr");
        for part in [
            "color_transfer=smpte2084",
            "color_primaries=bt2020",
            "color_space=bt2020nc",
            "max_luminance=10000000/10000",
            "max_content=1000",
        ] {
            // FFmpeg 6.1 passes no metadata on to libaom.
            if codec == Codec::Hevc || !part.starts_with("max_") {
                assert!(info.contains(part), "{codec:?} lacks {part}: {info}");
            }
        }
    }
}
#[test]
fn a_lost_picture_is_left_out_without_a_keyframe() {
    let s = settings(Codec::H264, 640, 360);
    let mut encoder = Encoder::open(&s).unwrap();
    let mut received = Vec::new();
    for i in 0..20 {
        draw(&mut encoder, &s, i);
        // Pictures 9 to 11 never arrive; the client says so before picture 12.
        if i == 12 {
            assert!(encoder.invalidate(9));
        }
        let packets = encode(&mut encoder, i, false);
        assert_eq!(packets[0].2, i == 0, "{i}");
        if !(9..12).contains(&i) {
            received.extend(packets.into_iter().flat_map(|p| p.0));
        }
    }
    let path = std::env::temp_dir().join(format!("rl-{}-lost.h264", std::process::id()));
    std::fs::write(&path, &received).unwrap();
    // Without error detection: the gap in frame numbers is expected, broken pictures are not.
    let run = Command::new("ffmpeg")
        .args(["-nostdin", "-v", "error", "-i"])
        .arg(&path)
        .args(["-f", "null", "-"])
        .output()
        .unwrap();
    std::fs::remove_file(&path).unwrap();
    let errors = String::from_utf8_lossy(&run.stderr);
    assert!(!errors.contains("Missing reference"), "{errors}");
    // With every kept picture gone, only a keyframe helps, and x264 makes one by itself.
    draw(&mut encoder, &s, 20);
    encoder.invalidate(0);
    assert!(encode(&mut encoder, 20, false)[0].2);
}
#[test]
fn the_bitrate_changes_while_encoding() {
    for codec in [Codec::H264, Codec::Hevc] {
        let s = settings(codec, 1280, 720);
        let mut encoder = Encoder::open(&s).unwrap();
        let mut noise = 1_u32;
        let mut sizes = [0; 2];
        for i in 0..120 {
            for plane in encoder.planes().unwrap() {
                for sample in plane.data.iter_mut().step_by(3) {
                    noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    *sample = (noise >> 24) as u8;
                }
            }
            if i == 60 {
                encoder.set_bitrate(2_000, 50).unwrap();
            }
            let size: usize = encode(&mut encoder, i, false)
                .iter()
                .map(|p| p.0.len())
                .sum();
            // Leave out the keyframes and the rate control's way to the new rate.
            if i % 60 >= 20 {
                sizes[i / 60] += size;
            }
        }
        assert!(sizes[1] * 2 < sizes[0], "{codec:?} {sizes:?}");
    }
}
/// On an NVIDIA GPU: down and up again, each from the next picture on and without a keyframe.
#[test]
fn nvenc_follows_a_bitrate_without_a_keyframe() {
    for codec in [Codec::H264, Codec::Hevc, Codec::Av1] {
        let rate = |kbps: u32| (kbps, kbps / 60);
        let (full, low) = (rate(40_000), rate(12_000));
        let s = Settings {
            backend: Backend::Nvenc,
            bitrate_kbps: full.0,
            vbv_kbits: full.1,
            ..settings(codec, 1280, 720)
        };
        let Ok(mut encoder) = Encoder::open(&s) else {
            continue;
        };
        if encoder.planes().is_err() || !encoder.follows_bitrate() {
            continue;
        }
        let mut noise = 1_u32;
        let mut sizes = Vec::new();
        for i in 0..90 {
            for plane in encoder.planes().unwrap() {
                for sample in plane.data.iter_mut().step_by(3) {
                    noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    *sample = 100 + (noise >> 28) as u8;
                }
            }
            match i {
                // Another one for each picture, as the link's queue wants.
                30..60 => {
                    let (kbps, vbv) = rate(low.0 - i as u32 % 5 * 1000);
                    encoder.follow_bitrate(kbps, vbv).unwrap();
                }
                60 => encoder.follow_bitrate(full.0, full.1).unwrap(),
                _ => {}
            }
            let packets = encode(&mut encoder, i, false);
            assert_eq!(packets[0].2, i == 0, "{codec:?} {i}");
            sizes.push(packets.iter().map(|packet| packet.0.len()).sum::<usize>());
        }
        let mean = |from: usize| sizes[from..from + 20].iter().sum::<usize>() / 20;
        let (before, eased, after) = (mean(10), mean(30), mean(70));
        assert!(eased * 2 < before, "{codec:?} {sizes:?}");
        assert!(after * 10 > before * 8, "{codec:?} {sizes:?}");
        // A change that wants a keyframe still brings one.
        encoder.set_bitrate(low.0, low.1).unwrap();
        assert!(encode(&mut encoder, 90, false)[0].2, "{codec:?}");
        println!("{codec:?}: {before} {eased} {after}");
    }
}
#[test]
fn refused_settings_say_why() {
    let error = |s: &Settings| match Encoder::open(s) {
        Ok(mut e) => e.planes().err().expect("accepted").0,
        Err(e) => e.0,
    };
    let s = settings(Codec::H264, 640, 360);
    assert!(
        error(&Settings {
            width: 641,
            ..s.clone()
        })
        .contains("641x360")
    );
    assert!(
        error(&Settings {
            bitrate_kbps: 0,
            ..s.clone()
        })
        .contains("bitrate")
    );
    let preset = Some("nonsense".into());
    assert!(
        error(&Settings {
            preset,
            ..s.clone()
        })
        .contains("nonsense")
    );
    let options = Some("nonsense=1".into());
    assert!(
        error(&Settings {
            options,
            ..s.clone()
        })
        .contains("nonsense")
    );
    let gpu = Settings {
        backend: Backend::Vaapi,
        device: Some("/nonexistent".into()),
        ..s
    };
    assert!(error(&gpu).contains("not available"), "{}", error(&gpu));
}
#[test]
fn a_panic_in_the_callback_reaches_the_caller() {
    let s = settings(Codec::H264, 640, 360);
    let mut encoder = Encoder::open(&s).unwrap();
    draw(&mut encoder, &s, 0);
    let run = std::panic::AssertUnwindSafe(|| encoder.encode(0, false, &mut |_| panic!("full")));
    assert!(std::panic::catch_unwind(run).is_err());
    assert!(encode(&mut encoder, 1, false)[0].2);
}

/// `cargo test --release -p rubylight-linux-encode -- --ignored --nocapture`
#[test]
#[ignore = "a measurement"]
fn speed() {
    for (codec, preset, width, height) in [
        (Codec::H264, "ultrafast", 1920, 1080),
        (Codec::H264, "superfast", 1920, 1080),
        (Codec::H264, "veryfast", 1920, 1080),
        (Codec::Hevc, "ultrafast", 1920, 1080),
        (Codec::Av1, "9", 1920, 1080),
        (Codec::Av1, "10", 1920, 1080),
    ] {
        let s = Settings {
            preset: Some(preset.into()),
            bitrate_kbps: 20_000,
            vbv_kbits: 500,
            ..settings(codec, width, height)
        };
        if std::env::var("RL_CODEC").is_ok_and(|only| only != format!("{codec:?}")) {
            continue;
        }
        let mut encoder = Encoder::open(&s).unwrap();
        let (mut first, mut whole) = (Vec::new(), Vec::new());
        for i in 0..100 {
            draw(&mut encoder, &s, i);
            let start = Instant::now();
            let mut at = None;
            encoder
                .encode(i as i64, false, &mut |_| {
                    at.get_or_insert_with(|| start.elapsed());
                })
                .unwrap();
            if i > 0 {
                first.push(at.unwrap().as_secs_f64() * 1e3);
                whole.push(start.elapsed().as_secs_f64() * 1e3);
            }
        }
        for v in [&mut first, &mut whole] {
            v.sort_by(f64::total_cmp);
        }
        println!(
            "{codec:?} {preset} {width}x{height}: first slice {:.2} ms, picture {:.2}, p99 {:.2}",
            first[50], whole[50], whole[97]
        );
    }
}

/// Compares libx264 settings on a picture like tests/linux/motion.c's: `RL_TRY="preset,threads,slices,options;..."`.
#[test]
#[ignore = "a measurement"]
fn x264_choices() {
    let Ok(choices) = std::env::var("RL_TRY") else {
        return;
    };
    let height = std::env::var("RL_HEIGHT").map_or(720, |h| h.parse().unwrap());
    let width = height * 16 / 9;
    let kbps = height * height / 70;
    let pause = std::env::var("RL_PAUSE").map_or(3, |ms| ms.parse().unwrap());
    let pause = std::time::Duration::from_millis(pause);
    for choice in choices.split(';') {
        let part: Vec<&str> = choice.splitn(4, ',').collect();
        let s = Settings {
            preset: Some(part[0].into()),
            threads: part[1].parse().unwrap(),
            slices: part[2].parse().unwrap(),
            options: Some(part[3].into()),
            bitrate_kbps: kbps,
            vbv_kbits: kbps / 60,
            ..settings(Codec::H264, width, height)
        };
        let mut encoder = Encoder::open(&s).unwrap();
        let (mut whole, mut bytes, mut seed) = (Vec::new(), 0, 1u32);
        for i in 0..120u32 {
            let plane = encoder.planes().unwrap().remove(0);
            for (y, row) in plane.data.chunks_mut(plane.stride).enumerate() {
                let y = y as u32;
                for (x, out) in row.iter_mut().enumerate() {
                    let x = (x as u32 + i * 8) % width;
                    *out = if y < height * 17 / 20 {
                        let grain = (x.wrapping_mul(2654435761) ^ y.wrapping_mul(40503)) >> 28;
                        (40 + (x * 75 + y * 75) / width + (((x / 48) ^ (y / 48)) & 1) * 40 + grain)
                            as u8
                    } else {
                        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                        (seed >> 24) as u8
                    };
                }
            }
            // New random colours in the same rows, as the noise of motion.c has.
            let plane = encoder.planes().unwrap().remove(1);
            let rows = plane.data.len() / plane.stride;
            for byte in &mut plane.data[rows * 17 / 20 * plane.stride..] {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                *byte = (seed >> 24) as u8;
            }
            let start = Instant::now();
            encoder
                .encode(i as i64, false, &mut |part| bytes += part.data.len())
                .unwrap();
            if i > 20 {
                whole.push(start.elapsed().as_secs_f64() * 1e3)
            }
            std::thread::sleep(pause);
        }
        whole.sort_by(f64::total_cmp);
        println!(
            "{choice}: {:.2} ms, p95 {:.2}, {:.1} Mbps",
            whole[49],
            whole[94],
            bytes as f64 * 8. * 60. / 120e6
        );
    }
}

/// The client must see the picture of now, also with a noisy scene and one picture's bits to
/// spend: starved of them, an encoder skips everything and the stream stands still.
#[test]
fn every_codec_keeps_up_with_motion() {
    for codec in [Codec::H264, Codec::Hevc, Codec::Av1] {
        let kbps = 7400;
        let s = Settings {
            bitrate_kbps: kbps,
            vbv_kbits: kbps / 60,
            threads: 2,
            slices: 2,
            whole_frames: true,
            ..settings(codec, 1280, 720)
        };
        let (width, height) = (1280, 720);
        let mut seed = 1u32;
        let mut encoder = Encoder::open(&s).unwrap();
        let (mut stream, mut drawn) = (Vec::new(), Vec::new());
        for i in 0..40u32 {
            let mut planes = encoder.planes().unwrap();
            let stride = planes[0].stride;
            for (y, row) in planes[0].data.chunks_mut(stride).take(height).enumerate() {
                for (x, out) in row[..width].iter_mut().enumerate() {
                    let at = (x as u32 + i * 8) / 48 + y as u32 / 48;
                    *out = if y < height * 17 / 20 {
                        (60 + at % 2 * 60 + (x + y) as u32 / 20) as u8
                    } else {
                        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                        (seed >> 24) as u8
                    };
                }
            }
            drawn = planes[0]
                .data
                .chunks(stride)
                .take(height)
                .flat_map(|row| row[..width].to_vec())
                .collect();
            for plane in &mut planes[1..] {
                plane.data.fill(128);
            }
            drop(planes);
            encoder
                .encode(i64::from(i) + 1, i == 0, &mut |p| {
                    stream.extend_from_slice(p.data)
                })
                .unwrap();
        }
        let extension = ["h264", "hevc", "obu"][codec as usize];
        let path =
            std::env::temp_dir().join(format!("rl-{}-motion.{extension}", std::process::id()));
        std::fs::write(&path, &stream).unwrap();
        let run = Command::new("ffmpeg")
            .args(["-nostdin", "-v", "error", "-i"])
            .arg(&path)
            .args(["-f", "rawvideo", "-pix_fmt", "gray", "-"])
            .output()
            .unwrap();
        std::fs::remove_file(&path).unwrap();
        let size = width * height;
        assert_eq!(run.stdout.len(), 40 * size, "{codec:?}");
        let clean = size * 17 / 20;
        let last = &run.stdout[39 * size..][..clean];
        let error: f64 = last
            .iter()
            .zip(&drawn)
            .map(|(a, b)| (f64::from(*a) - f64::from(*b)).powi(2))
            .sum();
        let psnr = 10. * (255f64.powi(2) / (error / clean as f64)).log10();
        println!("{codec:?}: {} bytes, {psnr:.1} dB", stream.len());
        assert!(psnr > 25., "{codec:?} shows an old picture: {psnr:.1} dB");
    }
}

/// The shaders that convert for NVENC (into a buffer) and for Vulkan's encoder (into images), on
/// whatever Vulkan device there is, also one on the CPU.
#[test]
fn the_gpu_conversion_gives_the_exact_codes() {
    for buffer in [false, true] {
        exact_codes(buffer);
    }
}
fn exact_codes(buffer: bool) {
    const WIDTH: usize = 128;
    const HEIGHT: usize = 64;
    let convert =
        |matrix, full_range: bool, ten_bit: bool, yuv444: bool, rgb: &dyn Fn(usize) -> [u8; 3]| {
            // SAFETY: numbers and null pointers only.
            let raw = ffi::Settings {
                width: WIDTH as i32,
                height: HEIGHT as i32,
                matrix,
                full_range: full_range.into(),
                ten_bit: ten_bit.into(),
                yuv444: yuv444.into(),
                slices: if buffer { 2 } else { 0 },
                ..unsafe { std::mem::zeroed() }
            };
            let picture: Vec<u8> = (0..WIDTH * HEIGHT)
                .flat_map(|i| {
                    let [r, g, b] = rgb(i % WIDTH);
                    [b, g, r, 0]
                })
                .collect();
            let mut out = vec![0; WIDTH * HEIGHT * 3 * 2];
            let mut error = [0; ROOM];
            // SAFETY: a picture of that size, and room for the largest format.
            let ret = unsafe {
                ffi::rl_convert_once(
                    &raw,
                    picture.as_ptr(),
                    WIDTH as i32,
                    HEIGHT as i32,
                    out.as_mut_ptr(),
                    out.len(),
                    // More than the pictures in flight at once
                    6,
                    error.as_mut_ptr(),
                    ROOM,
                )
            };
            assert!(ret >= 0, "{}", text(&error));
            (ret == 0).then_some({
                // Code `i` of the output
                move |i: usize| match ten_bit {
                    true => i32::from(u16::from_le_bytes([out[i * 2], out[i * 2 + 1]]) >> 6),
                    false => i32::from(out[i]),
                }
            })
        };
    let size = WIDTH * HEIGHT;
    // Each takes a new device; the matrices are the same for both.
    let matrices = [(1, 0.2126, 0.0722), (6, 0.299, 0.114), (9, 0.2627, 0.0593)];
    for &(matrix, red, blue) in &matrices[..if buffer { 1 } else { 3 }] {
        for (full, ten, yuv444) in [
            (false, false, false),
            (true, false, false),
            (false, true, false),
            (false, false, true),
        ] {
            for rgb in [
                [255, 0, 0],
                [0, 255, 0],
                [0, 0, 255],
                [50, 100, 200],
                [255; 3],
                [0; 3],
            ] {
                let Some(code) = convert(matrix, full, ten, yuv444, &|_| rgb) else {
                    eprintln!("SKIPPED: there is no Vulkan device, not even one on the CPU");
                    return;
                };
                let [r, g, b] = rgb.map(|v| f64::from(v) / 255.);
                let y = red * r + (1. - red - blue) * g + blue * b;
                let unit = if ten { 4. } else { 1. };
                let most = 256. * unit - 1.;
                let (luma, chroma, black) = if full {
                    (most, most, 0.)
                } else {
                    (219. * unit, 224. * unit, 16. * unit)
                };
                let wanted = [
                    black + luma * y,
                    128. * unit + chroma * (b - y) / (2. - 2. * blue),
                    128. * unit + chroma * (r - y) / (2. - 2. * red),
                ];
                let places = [0, size, if yuv444 { 2 * size } else { size + 1 }];
                for (place, wanted) in places.into_iter().zip(wanted) {
                    let got = f64::from(code(place));
                    assert!(
                        (got - wanted.clamp(0., most)).abs() <= 0.6,
                        "buffer {buffer} matrix {matrix} full {full} ten {ten} 444 {yuv444} {rgb:?}: {got} for {wanted}"
                    );
                }
            }
        }
    }
    // 4:2:0 samples lie on the left one of two columns: a blue edge right of column 63 gives the
    // sample on column 64 three quarters of the blue, and leaves the one on column 62 alone.
    let code = convert(1, true, false, false, &|x| {
        [0, 0, if x < 64 { 0 } else { 255 }]
    })
    .unwrap();
    let cb = |x: usize| code(size + x);
    assert_eq!((cb(62), cb(66)), (128, 255));
    assert!((222..=225).contains(&cb(64)), "{}", cb(64));
}
