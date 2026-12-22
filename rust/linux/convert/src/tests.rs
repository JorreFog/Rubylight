use super::*;
use std::time::Instant;

const FORMATS: [Format; 6] = [
    Format::Nv12,
    Format::I420,
    Format::P010,
    Format::I010,
    Format::I444,
    Format::I410,
];

struct Picture {
    data: Vec<Vec<u8>>,
    strides: Vec<usize>,
}
fn picture(target: &Target) -> Picture {
    let (mut data, mut strides) = (Vec::new(), Vec::new());
    for plane in 0..target.format.planes() {
        let (row, rows) = target.format.plane_size(plane, target.width, target.height);
        // Guard bytes after each row must stay as they are.
        strides.push(row + 6);
        data.push(vec![0xA5; (row + 6) * rows]);
    }
    Picture { data, strides }
}
fn convert(converter: &mut Converter, bytes: &[u8], stride: usize) -> Picture {
    let mut out = picture(&converter.target());
    let mut planes: Vec<_> = out
        .data
        .iter_mut()
        .zip(&out.strides)
        .map(|(data, stride)| Plane {
            data,
            stride: *stride,
        })
        .collect();
    converter.run(bytes, stride, &mut planes).unwrap();
    for (plane, data) in out.data.iter().enumerate() {
        let (row, _) = converter
            .target()
            .format
            .plane_size(plane, converter.target().width, 1);
        for line in data.chunks(out.strides[plane]) {
            assert!(line[row..].iter().all(|b| *b == 0xA5), "wrote beyond a row");
        }
    }
    out
}
fn sample(target: &Target, out: &Picture, plane: usize, x: usize, y: usize) -> f64 {
    let bytes = target.format.bytes_per_sample();
    let at = &out.data[plane][out.strides[plane] * y + x * bytes..];
    match (bytes, target.format) {
        (1, _) => f64::from(at[0]),
        (_, Format::P010) => {
            let value = u16::from_le_bytes([at[0], at[1]]);
            assert_eq!(value & 63, 0);
            f64::from(value >> 6)
        }
        _ => f64::from(u16::from_le_bytes([at[0], at[1]])),
    }
}
/// Y, U and V at a pixel (chroma: of the block it is in)
fn yuv(target: &Target, out: &Picture, x: usize, y: usize) -> [f64; 3] {
    let luma = sample(target, out, 0, x, y);
    let [u, v] = match target.format {
        Format::Nv12 | Format::P010 => [0, 1].map(|c| sample(target, out, 1, x / 2 * 2 + c, y / 2)),
        Format::I420 | Format::I010 => [1, 2].map(|p| sample(target, out, p, x / 2, y / 2)),
        Format::I444 | Format::I410 => [1, 2].map(|p| sample(target, out, p, x, y)),
    };
    [luma, u, v]
}
/// The textbook conversion in floating point; `rgb` is 0 to 1.
fn exact(target: &Target, rgb: [f64; 3]) -> [f64; 3] {
    let (kr, kb) = match target.matrix {
        Matrix::Bt601 => (0.299, 0.114),
        Matrix::Bt709 => (0.2126, 0.0722),
        Matrix::Bt2020 => (0.2627, 0.0593),
    };
    let y = kr * rgb[0] + (1.0 - kr - kb) * rgb[1] + kb * rgb[2];
    let u = (rgb[2] - y) / (2.0 * (1.0 - kb));
    let v = (rgb[0] - y) / (2.0 * (1.0 - kr));
    let ten = target.format.bytes_per_sample() == 2;
    let (step, max) = if ten { (4.0, 1023.0) } else { (1.0, 255.0) };
    if target.full_range {
        [y * max, 128.0 * step + u * max, 128.0 * step + v * max].map(|c| c.min(max))
    } else {
        [16.0 + 219.0 * y, 128.0 + 224.0 * u, 128.0 + 224.0 * v].map(|c| c * step)
    }
}
fn pack(code: u32, rgb: [u32; 3]) -> [u8; 4] {
    let l = Layout::of(code).unwrap();
    // The unused bits are noise: X means "ignore".
    (rgb[0] << l.red | rgb[1] << l.green | rgb[2] << l.blue | !((1u64 << (3 * l.bits)) - 1) as u32)
        .to_le_bytes()
}
fn noise(seed: &mut u64) -> u32 {
    *seed ^= *seed << 13;
    *seed ^= *seed >> 7;
    *seed ^= *seed << 17;
    (*seed >> 16) as u32
}
fn target(format: Format, width: usize, height: usize) -> Target {
    Target {
        format,
        width,
        height,
        matrix: Matrix::Bt709,
        full_range: false,
    }
}

#[test]
fn flat_colours_match_the_standard_in_every_format() {
    for code in [XRGB8888, ABGR8888, XRGB2101010, XBGR2101010] {
        let max = (1u32 << Layout::of(code).unwrap().bits) - 1;
        for format in FORMATS {
            for matrix in [Matrix::Bt601, Matrix::Bt709, Matrix::Bt2020] {
                for full_range in [false, true] {
                    let target = Target {
                        format,
                        width: 38,
                        height: 6,
                        matrix,
                        full_range,
                    };
                    let source = Source {
                        fourcc: code,
                        width: 38,
                        height: 6,
                    };
                    let mut converter = Converter::new(source, target, 1).unwrap();
                    for corner in 0..9u32 {
                        let rgb = if corner == 8 {
                            [max / 3, max / 2, max / 5]
                        } else {
                            [corner & 1, corner >> 1 & 1, corner >> 2].map(|on| on * max)
                        };
                        let bytes = pack(code, rgb).repeat(38 * 6);
                        let out = convert(&mut converter, &bytes, 38 * 4);
                        let want = exact(&target, rgb.map(|c| f64::from(c) / f64::from(max)));
                        for (x, y) in [(0, 0), (17, 3), (37, 5)] {
                            let got = yuv(&target, &out, x, y);
                            for (got, want) in got.iter().zip(want) {
                                assert!(
                                    (got - want).abs() <= 0.51,
                                    "{target:?} {rgb:?}: {got} for {want}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn grey_has_no_colour() {
    for format in FORMATS {
        let target = target(format, 256, 2);
        let bytes: Vec<u8> = (0..512u32)
            .flat_map(|x| pack(XRGB8888, [x & 255; 3]))
            .collect();
        let source = Source {
            fourcc: XRGB8888,
            width: 256,
            height: 2,
        };
        let out = convert(
            &mut Converter::new(source, target, 1).unwrap(),
            &bytes,
            1024,
        );
        let middle = if format.bytes_per_sample() == 1 {
            128.0
        } else {
            512.0
        };
        for x in 0..256 {
            let [_, u, v] = yuv(&target, &out, x, 1);
            assert_eq!((u, v), (middle, middle), "{format:?} {x}");
        }
    }
}

/// Every CPU kernel and any number of threads give the same bytes, at sizes around the widths of
/// SIMD registers and at odd ones.
#[test]
fn kernels_and_threads_agree() {
    let mut seed = 0x9E37_79B9_7F4A_7C15;
    let kernels = kernel::all();
    eprintln!(
        "kernels: {:?}",
        kernels.iter().map(|k| k.name).collect::<Vec<_>>()
    );
    for (width, height) in [
        (1, 1),
        (2, 2),
        (3, 5),
        (15, 4),
        (16, 16),
        (33, 7),
        (64, 34),
        (129, 65),
        (200, 100),
    ] {
        for (tw, th) in [(width, height), (160, 90)] {
            let stride = width * 4 + 12;
            let bytes: Vec<u8> = (0..stride * height)
                .map(|_| noise(&mut seed) as u8)
                .collect();
            for code in [XRGB8888, XBGR2101010] {
                for format in FORMATS {
                    let source = Source {
                        fourcc: code,
                        width,
                        height,
                    };
                    let mut first: Option<Vec<Vec<u8>>> = None;
                    for kernel in &kernels {
                        for threads in [1, 3] {
                            let mut converter =
                                Converter::new(source, target(format, tw, th), threads).unwrap();
                            converter.kernel = *kernel;
                            let out = convert(&mut converter, &bytes, stride).data;
                            match &first {
                                None => first = Some(out),
                                Some(first) => assert!(
                                    *first == out,
                                    "{} {threads} {width}x{height} {format:?}",
                                    kernel.name
                                ),
                            }
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn chroma_sits_on_the_even_columns() {
    // A red column at x = 4 colours its own sample by half and no other one's.
    let source = Source {
        fourcc: XRGB8888,
        width: 12,
        height: 2,
    };
    let target = target(Format::I420, 12, 2);
    let bytes: Vec<u8> = (0..24)
        .flat_map(|i| pack(XRGB8888, if i % 12 == 4 { [255, 0, 0] } else { [0; 3] }))
        .collect();
    let out = convert(&mut Converter::new(source, target, 1).unwrap(), &bytes, 48);
    let v = |x| sample(&target, &out, 2, x, 0);
    let red = exact(&target, [0.5, 0.0, 0.0])[2];
    assert_eq!((v(0), v(1), v(3)), (128.0, 128.0, 128.0));
    assert!((v(2) - red).abs() <= 0.51);
    // One at x = 5 is shared by its two neighbours.
    let bytes: Vec<u8> = (0..24)
        .flat_map(|i| pack(XRGB8888, if i % 12 == 5 { [255, 0, 0] } else { [0; 3] }))
        .collect();
    let out = convert(&mut Converter::new(source, target, 1).unwrap(), &bytes, 48);
    let v = |x| sample(&target, &out, 2, x, 0);
    assert_eq!(v(2), v(3));
    assert!((v(2) - exact(&target, [0.25, 0.0, 0.0])[2]).abs() <= 0.51);
}

#[test]
fn scaling_keeps_flat_pictures_shape_and_position() {
    for (w, h) in [(64, 36), (1000, 500), (77, 300), (1280, 720)] {
        let source = Source {
            fourcc: XRGB8888,
            width: w,
            height: h,
        };
        let target = target(Format::I444, 320, 180);
        let mut converter = Converter::new(source, target, 2).unwrap();
        let [left, top, iw, ih] = converter.inner;
        assert!((iw as f64 / ih as f64 - w as f64 / h as f64).abs() / (w as f64 / h as f64) < 0.04);
        let bytes = pack(XRGB8888, [200, 100, 50]).repeat(w * h);
        let out = convert(&mut converter, &bytes, w * 4);
        let black = exact(&target, [0.0; 3]);
        let want = exact(&target, [200.0, 100.0, 50.0].map(|c| c / 255.0));
        for y in 0..180 {
            for x in 0..320 {
                let inside = (left..left + iw).contains(&x) && (top..top + ih).contains(&y);
                for (got, want) in
                    yuv(&target, &out, x, y)
                        .iter()
                        .zip(if inside { want } else { black })
                {
                    assert!((got - want).abs() <= 0.51, "{w}x{h} at {x},{y}");
                }
            }
        }
    }
    // A horizontal ramp stays one: no shift by half a pixel.
    let source = Source {
        fourcc: XRGB8888,
        width: 256,
        height: 16,
    };
    let target = Target {
        full_range: true,
        ..target(Format::I444, 128, 8)
    };
    let bytes: Vec<u8> = (0..256 * 16)
        .flat_map(|i| pack(XRGB8888, [i % 256; 3]))
        .collect();
    let out = convert(
        &mut Converter::new(source, target, 1).unwrap(),
        &bytes,
        1024,
    );
    for x in 1..127 {
        let want = 2.0 * x as f64 + 0.5;
        assert!((sample(&target, &out, 0, x, 4) - want).abs() <= 1.0, "{x}");
    }
}

#[test]
fn bad_input_is_refused() {
    let good = Source {
        fourcc: XRGB8888,
        width: 4,
        height: 4,
    };
    let to = target(Format::Nv12, 4, 4);
    assert_eq!(
        Converter::new(Source { fourcc: 0, ..good }, to, 1).err(),
        Some(Error::Format(0))
    );
    assert_eq!(
        Converter::new(Source { width: 0, ..good }, to, 1).err(),
        Some(Error::Size)
    );
    let mut converter = Converter::new(good, to, 1).unwrap();
    let (mut y, mut uv) = (vec![0; 16], vec![0; 8]);
    let run = |converter: &mut Converter, bytes: usize, stride, y: &mut [u8], uv: &mut [u8]| {
        converter.run(
            &vec![0; bytes],
            stride,
            &mut [
                Plane { data: y, stride: 4 },
                Plane {
                    data: uv,
                    stride: 4,
                },
            ],
        )
    };
    assert_eq!(run(&mut converter, 64, 16, &mut y, &mut uv), Ok(()));
    assert_eq!(
        run(&mut converter, 63, 16, &mut y, &mut uv),
        Err(Error::SourceTooSmall)
    );
    assert_eq!(
        run(&mut converter, 64, 15, &mut y, &mut uv),
        Err(Error::SourceTooSmall)
    );
    assert_eq!(
        run(&mut converter, 64, 16, &mut y[..15], &mut uv),
        Err(Error::PlaneTooSmall(0))
    );
    assert_eq!(
        run(&mut converter, 64, 16, &mut y, &mut uv[..7]),
        Err(Error::PlaneTooSmall(1))
    );
    assert_eq!(converter.run(&[0; 64], 16, &mut []), Err(Error::PlaneCount));
}

/// `cargo test --release -p rubylight-linux-convert -- --ignored --nocapture speed`
#[test]
#[ignore = "a measurement, not a check"]
fn speed() {
    for (w, h, tw, th) in [
        (1920, 1080, 1920, 1080),
        (3840, 2160, 3840, 2160),
        (2560, 1440, 1920, 1080),
    ] {
        let bytes = vec![0x5Au8; w * h * 4];
        for (code, format) in [
            (XRGB8888, Format::Nv12),
            (XRGB8888, Format::I420),
            (XRGB8888, Format::I444),
            (XRGB2101010, Format::P010),
        ] {
            for kernel in kernel::all().into_iter().skip(1) {
                for threads in [1, 2] {
                    let source = Source {
                        fourcc: code,
                        width: w,
                        height: h,
                    };
                    let mut converter =
                        Converter::new(source, target(format, tw, th), threads).unwrap();
                    converter.kernel = kernel;
                    let mut out = picture(&converter.target());
                    let mut times: Vec<f64> = (0..20)
                        .map(|_| {
                            let mut planes: Vec<_> = out
                                .data
                                .iter_mut()
                                .zip(&out.strides)
                                .map(|(data, stride)| Plane {
                                    data,
                                    stride: *stride,
                                })
                                .collect();
                            let start = Instant::now();
                            converter.run(&bytes, w * 4, &mut planes).unwrap();
                            start.elapsed().as_secs_f64() * 1000.0
                        })
                        .collect();
                    times.sort_by(f64::total_cmp);
                    println!(
                        "{w}x{h} -> {tw}x{th} {format:?} {:8} {threads} threads: {:.2} ms",
                        kernel.name, times[10]
                    );
                }
            }
        }
    }
}

/// `cargo test --release -p rubylight-linux-convert -- --ignored --nocapture stages`
#[test]
#[ignore = "a measurement, not a check"]
fn stages() {
    let layout = Layout::of(XRGB8888).unwrap();
    let to = target(Format::Nv12, 1920, 2);
    let coefficients = Coefficients::new(&to, 8);
    let bytes = vec![0x5Au8; 1920 * 4];
    let (mut y, mut uv) = (vec![0u8; 1920], vec![0u8; 1920]);
    let time = |name: &str, kernel: &str, f: &mut dyn FnMut()| {
        let start = Instant::now();
        (0..2000).for_each(|_| f());
        println!(
            "{kernel:8} {name:7} {:.2} ns/pixel",
            start.elapsed().as_nanos() as f64 / 2000.0 / 1920.0
        );
    };
    for k in kernel::all() {
        let mut rows = Rows::new(1920);
        time("unpack", k.name, &mut || {
            (k.unpack)(&bytes, layout, rows.line(0), 0)
        });
        time("luma", k.name, &mut || {
            (k.luma)(rows.line(0), &coefficients, Format::Nv12, &mut y)
        });
        time("halve", k.name, &mut || rows.halve(k));
        time("pair", k.name, &mut || {
            (k.pair)(&rows, &coefficients, Format::Nv12, &mut uv)
        });
    }
}
