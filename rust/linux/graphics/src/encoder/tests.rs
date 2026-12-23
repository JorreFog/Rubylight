//! The software encoder behind the stream's interface: real libx264 output, no GPU.
use super::*;
use crate::capture::Pixel;
use std::time::Duration;

fn software_settings() -> Config {
    Config::parse("encoder = software\n").unwrap()
}
fn stream(codec: u8) -> Negotiated {
    Negotiated {
        width: 640,
        height: 368,
        codec,
        bitrate_kbps: 4000,
        references: 4,
        slices: 1,
        ..Negotiated::default()
    }
}
/// A picture that differs from the others, as a moving game does.
fn picture(device: &Device, turn: u8) -> GpuImage {
    let (width, height) = (640u32, 368u32);
    let mut bytes = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            let shade = (x / 8 + y / 8) as u8 ^ turn.wrapping_mul(7);
            bytes.extend_from_slice(&[shade, shade.wrapping_add(80), turn, 255]);
        }
    }
    let image = Image {
        width,
        height,
        stride: width as usize * 4,
        bytes,
        captured: Instant::now(),
        pixel: Pixel::Bgra8,
    };
    GpuImage::upload(device, &image).unwrap()
}
/// The unit types of the NAL units in an Annex B H.264 stream.
fn units(bytes: &[u8]) -> Vec<u8> {
    bytes
        .windows(4)
        .filter(|four| four[..3] == [0, 0, 1])
        .map(|four| four[3] & 0x1f)
        .collect()
}

#[test]
fn pictures_come_back_whole_in_order_and_start_with_a_keyframe() {
    let device = Device::none();
    let settings = software_settings();
    let mut encoder =
        Encoder::new_gpu_options(&stream(0), &picture(&device, 0), &settings).unwrap();
    assert_eq!(encoder.backend(), "software");
    let mut out = Vec::new();
    for turn in 0..8 {
        out.extend(
            encoder
                .encode_gpu(&picture(&device, turn), false, 0)
                .unwrap(),
        );
        // A slow CPU is no stalled driver: the stream must not start over with the same picture.
        assert!(encoder.input_pending() || encoder.backlog() == 0);
        out.extend(encoder.finish().unwrap());
        assert_eq!(encoder.backlog(), 0);
        assert!(!encoder.input_pending());
    }
    assert_eq!(out.len(), 8);
    assert!(out[0].idr && out[1..].iter().all(|frame| !frame.idr));
    assert!(out.iter().all(|frame| matches!(frame.unit, Unit::Whole)));
    let first = units(&out[0].bytes);
    assert!(first.contains(&7) && first.contains(&8) && first.contains(&5));
    assert!(units(&out[1].bytes).contains(&1));
}

#[test]
fn the_event_tells_of_output_and_rests_once_it_is_taken() {
    let device = Device::none();
    let mut encoder =
        Encoder::new_gpu_options(&stream(0), &picture(&device, 0), &software_settings()).unwrap();
    let timer = crate::timing::Timer::new().unwrap();
    for turn in 0..3 {
        let mut out = encoder
            .encode_gpu(&picture(&device, turn), false, 0)
            .unwrap();
        while out.is_empty() {
            let event = encoder.output_event().unwrap();
            assert!(
                timer
                    .until_or_signal(Instant::now() + Duration::from_secs(5), event)
                    .unwrap(),
                "no output within five seconds"
            );
            out = encoder.poll().unwrap();
        }
        assert!(!encoder.pending());
        let event = encoder.output_event().unwrap();
        assert!(
            !timer
                .until_or_signal(Instant::now() + Duration::from_millis(20), event)
                .unwrap()
        );
    }
}

#[test]
fn a_lost_picture_is_repaired_without_a_keyframe_while_an_older_one_is_known() {
    let device = Device::none();
    let mut encoder =
        Encoder::new_gpu_options(&stream(0), &picture(&device, 0), &software_settings()).unwrap();
    assert!(encoder.supports_invalidation());
    let mut out = Vec::new();
    for turn in 0..6 {
        encoder
            .encode_gpu(&picture(&device, turn), false, 0)
            .unwrap();
        out.extend(encoder.finish().unwrap());
    }
    // Pictures are numbered from one: the client lost the last.
    assert!(encoder.invalidate_ref_frames(6, 6));
    // A quick encoder gives the picture with the call that takes it.
    let mut repaired = encoder.encode_gpu(&picture(&device, 6), false, 0).unwrap();
    repaired.extend(encoder.finish().unwrap());
    assert_eq!(repaired.len(), 1);
    assert!(repaired[0].idr != repaired[0].after_invalidation);
    // Everything it could refer to is lost: the host asks for a keyframe instead.
    assert!(!encoder.invalidate_ref_frames(1, 7));
    let mut key = encoder.encode_gpu(&picture(&device, 7), true, 0).unwrap();
    key.extend(encoder.finish().unwrap());
    assert!(key[0].idr);
}

#[test]
fn hevc_and_av1_encode_in_software_too() {
    let device = Device::none();
    for codec in [1, 2] {
        let mut encoder =
            Encoder::new_gpu_options(&stream(codec), &picture(&device, 0), &software_settings())
                .unwrap();
        let mut out = encoder.encode_gpu(&picture(&device, 0), true, 0).unwrap();
        out.extend(encoder.finish().unwrap());
        assert_eq!(out.len(), 1, "codec {codec}");
        assert!(out[0].idr && !out[0].bytes.is_empty());
    }
}

#[test]
fn automatic_never_falls_back_to_the_cpu() {
    let device = Device::none();
    let refused = Encoder::new_gpu_options(&stream(0), &picture(&device, 0), &Config::default());
    assert!(refused.is_err());
}

#[test]
fn the_vbv_is_one_picture_and_what_the_setting_adds() {
    assert_eq!(vbv(12_000, 60_000, 0), 200);
    assert_eq!(vbv(12_000, 60_000, 50), 300);
}

#[test]
fn nvenc_takes_its_settings_and_the_stream_preset() {
    let choices = |backend, config: &str| {
        nvenc_choices(backend, &Config::parse(config).unwrap(), &stream(1)).unwrap()
    };
    let p = |n: u32| Some(format!("p{n}"));
    // What the encoder took before it read them
    let usual = (p(1), native::Nvenc::default());
    assert_eq!(choices("nvenc", ""), usual);
    let fast = native::Nvenc {
        multipass: 0,
        split: 1,
    };
    assert_eq!(
        choices("nvenc", "stream_preset = lowest_latency\n"),
        (p(1), fast)
    );
    let chosen = "nvenc_preset = 3\nnvenc_twopass = full_res\nnvenc_split_encode = disabled\n";
    let slow = native::Nvenc {
        multipass: 2,
        split: 15,
    };
    assert_eq!(choices("nvenc", chosen), (p(3), slow));
    let none = (None, native::Nvenc::default());
    assert_eq!(choices("amf", chosen), none);
}

/// A lower rate for a moment, and back up again, where an NVIDIA GPU is.
#[test]
fn nvenc_eases_without_a_keyframe() {
    let Ok(device) = Device::for_probe("", "", "") else {
        return println!("no GPU here");
    };
    let settings = Config::parse("encoder = nvenc\n").unwrap();
    let noisy = |turn: u8| {
        let (width, height) = (640_u32, 368_u32);
        let mut noise = u32::from(turn) + 1;
        let bytes = (0..width * height * 4).map(|_| {
            noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            100 + (noise >> 28) as u8
        });
        let image = Image {
            width,
            height,
            stride: width as usize * 4,
            bytes: bytes.collect(),
            captured: Instant::now(),
            pixel: Pixel::Bgra8,
        };
        GpuImage::upload(&device, &image).unwrap()
    };
    let mut wanted = stream(1);
    wanted.bitrate_kbps = 20_000;
    let mut encoder = match Encoder::new_gpu_options(&wanted, &noisy(0), &settings) {
        Ok(encoder) => encoder,
        Err(error) => return println!("no NVENC here: {error:#}"),
    };
    let mut sizes = Vec::new();
    for turn in 0..60 {
        let eased = (20..40).contains(&turn);
        if turn == 1 && !encoder.eases() {
            return println!("this NVENC only changes its rate with a keyframe");
        }
        encoder.set_eased(eased);
        let kbps = if eased { 5_000 } else { 20_000 };
        let mut out = encoder.encode_gpu(&noisy(turn), false, kbps).unwrap();
        out.extend(encoder.finish().unwrap());
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].idr, turn == 0, "{turn}");
        sizes.push(out[0].bytes.len());
    }
    let mean = |from: usize| sizes[from..from + 10].iter().sum::<usize>() / 10;
    assert!(mean(25) * 2 < mean(10), "{sizes:?}");
    assert!(mean(50) * 10 > mean(10) * 8, "{sizes:?}");
    println!("eased: {sizes:?}");
}
