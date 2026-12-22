//! EDIDs for virtual monitors.
//!
//! The driver takes its mode list from [`crate::DisplayConfig::modes`]; the EDID gives the
//! monitor its identity (compositors key layout and scale on vendor, product and serial),
//! size, name and HDR abilities. Its detailed timing repeats the preferred mode for tools
//! that read the EDID alone.

use crate::Mode;

/// CTA-861 HDR abilities of the client's screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HdrCaps {
    pub max_nits: u32,
    pub max_frame_average_nits: u32,
    pub min_millinits: u32,
}

impl Default for HdrCaps {
    fn default() -> Self {
        Self {
            max_nits: 1000,
            max_frame_average_nits: 400,
            min_millinits: 0,
        }
    }
}

/// Everything [`Edid::build`] writes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edid {
    /// Three letters `A` to `Z`.
    pub manufacturer: [u8; 3],
    pub product: u16,
    pub serial: u32,
    /// The monitor's name; at most 13 ASCII characters survive.
    pub name: String,
    /// The serial as text; at most 13 ASCII characters survive.
    pub serial_text: String,
    pub mode: Mode,
    pub physical_mm: (u32, u32),
    pub hdr: Option<HdrCaps>,
    /// 8, 10, 12 or 16.
    pub bits_per_color: u8,
    /// Lowest and highest refresh in Hz, for VRR.
    pub refresh_range_hz: Option<(u32, u32)>,
}

const BLOCK: usize = 128;

/// A plausible size at 110 dots per inch, within what an EDID can hold.
#[must_use]
pub fn physical_size_mm(width: u32, height: u32) -> (u32, u32) {
    let mm = |pixels: u32| u32::try_from(u64::from(pixels) * 254 / 1100).unwrap_or(4095);
    (mm(width).clamp(1, 4095), mm(height).clamp(1, 4095))
}

fn fnv(bytes: &[u8]) -> u32 {
    bytes.iter().fold(0x811c_9dc5, |hash, byte| {
        (hash ^ u32::from(*byte)).wrapping_mul(0x0100_0193)
    })
}

/// The preferred mode's blanking and clock: CVT reduced blanking v2 widths, and 460 us of
/// vertical blanking where the rate leaves room.
struct Timing {
    clock_khz: u64,
    v_blank: u32,
}

const H_FRONT: u32 = 8;
const H_SYNC: u32 = 32;
const H_BLANK: u32 = 80;
const V_FRONT: u32 = 1;
const V_SYNC: u32 = 8;

fn timing(mode: Mode) -> Timing {
    let refresh = u64::from(mode.refresh_mhz().max(1));
    // Blanking takes this many millionths of a frame; at high rates at most a tenth.
    let share = (460 * refresh / 1000).min(100_000);
    let v_blank = (u64::from(mode.height) * share / (1_000_000 - share)).max(23);
    let total = u64::from(mode.width + H_BLANK) * (u64::from(mode.height) + v_blank);
    Timing {
        clock_khz: (total * refresh + 500_000) / 1_000_000,
        v_blank: u32::try_from(v_blank).unwrap_or(u32::MAX),
    }
}

fn text(tag: u8, value: &str) -> [u8; 18] {
    let mut descriptor = [0u8; 18];
    descriptor[3] = tag;
    let field = &mut descriptor[5..];
    field.fill(b' ');
    let printable: Vec<u8> = value
        .bytes()
        .filter(|byte| (0x20..0x7f).contains(byte))
        .take(field.len())
        .collect();
    let trimmed = printable.trim_ascii();
    field[..trimmed.len()].copy_from_slice(trimmed);
    if let Some(end) = field.get_mut(trimmed.len()) {
        *end = b'\n';
    }
    descriptor
}

fn luminance_code(nits: u32) -> u8 {
    // nits = 50 * 2^(code / 32)
    let code = (f64::from(nits.max(50)) / 50.0).log2() * 32.0;
    code.round().clamp(1.0, 255.0) as u8
}

fn min_luminance_code(min_millinits: u32, max_code: u8) -> u8 {
    // min = max * (code / 255)^2 / 100
    let max = 50.0 * (f64::from(max_code) / 32.0).exp2();
    let ratio = f64::from(min_millinits) / 1000.0 * 100.0 / max;
    (ratio.sqrt() * 255.0).round().clamp(0.0, 255.0) as u8
}

impl Edid {
    /// An EDID that is the same for the same identity, name and mode, and differs between
    /// identities.
    #[must_use]
    pub fn for_client(identity: [u8; 16], name: &str, mode: Mode) -> Self {
        let serial = fnv(&identity).max(1);
        let name = if name.bytes().any(|byte| byte.is_ascii_graphic()) {
            name
        } else {
            "Rubylight"
        };
        Self {
            manufacturer: *b"RBL",
            product: 0x5201,
            serial,
            name: name.to_owned(),
            serial_text: format!("RL{serial:08X}"),
            mode,
            physical_mm: physical_size_mm(mode.width, mode.height),
            hdr: None,
            bits_per_color: 8,
            refresh_range_hz: None,
        }
    }

    #[must_use]
    pub fn with_hdr(mut self, caps: HdrCaps) -> Self {
        self.hdr = Some(caps);
        self.bits_per_color = self.bits_per_color.max(10);
        self
    }

    #[must_use]
    pub fn with_refresh_range(mut self, min_hz: u32, max_hz: u32) -> Self {
        self.refresh_range_hz = Some((min_hz, max_hz));
        self
    }

    /// The EDID: a base block and a CTA-861 block, plus a DisplayID block when the preferred
    /// mode is too large for a base block timing.
    #[must_use]
    pub fn build(&self) -> Vec<u8> {
        let display_id = self.detailed().is_none();
        let extensions: u8 = if display_id { 2 } else { 1 };
        let mut edid = vec![0u8; BLOCK * (1 + usize::from(extensions))];
        self.base_block(&mut edid[..BLOCK], extensions);
        self.cta_block(&mut edid[BLOCK..2 * BLOCK]);
        if display_id {
            self.display_id_block(&mut edid[2 * BLOCK..]);
        }
        for block in edid.as_chunks_mut::<BLOCK>().0 {
            checksum(block);
        }
        edid
    }

    fn base_block(&self, block: &mut [u8], extensions: u8) {
        block[..8].copy_from_slice(&[0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0]);
        let vendor = self.manufacturer.iter().fold(0u16, |id, letter| {
            (id << 5) | u16::from(letter.to_ascii_uppercase().saturating_sub(b'@') & 0x1f)
        });
        block[8..10].copy_from_slice(&vendor.to_be_bytes());
        block[10..12].copy_from_slice(&self.product.to_le_bytes());
        block[12..16].copy_from_slice(&self.serial.to_le_bytes());
        block[16] = 1; // week
        block[17] = 36; // 2026
        block[18] = 1;
        block[19] = 4;
        let depth = match self.bits_per_color {
            0..=8 => 0b010,
            9 | 10 => 0b011,
            11 | 12 => 0b100,
            _ => 0b110,
        };
        block[20] = 0x80 | (depth << 4) | 0x5; // digital, DisplayPort
        let (width_mm, height_mm) = self.physical_mm;
        let centimetres = |mm: u32| u8::try_from((mm + 5) / 10).unwrap_or(0);
        if centimetres(width_mm) != 0 && centimetres(height_mm) != 0 {
            block[21] = centimetres(width_mm);
            block[22] = centimetres(height_mm);
        }
        block[23] = 120; // gamma 2.2
        // RGB 4:4:4; the first timing is the native one; sRGB default; continuous frequency.
        block[24] =
            0x02 | u8::from(self.refresh_range_hz.is_some()) | (u8::from(self.hdr.is_none()) << 2);
        let points = if self.hdr.is_some() {
            [0.708, 0.292, 0.170, 0.797, 0.131, 0.046, 0.3127, 0.329]
        } else {
            [0.64, 0.33, 0.30, 0.60, 0.15, 0.06, 0.3127, 0.329]
        };
        let codes = points.map(|point: f64| (point * 1024.0).round() as u16);
        let low = |i: usize, shift: u32| ((codes[i] & 3) as u8) << shift;
        block[25] = low(0, 6) | low(1, 4) | low(2, 2) | low(3, 0);
        block[26] = low(4, 6) | low(5, 4) | low(6, 2) | low(7, 0);
        for (byte, code) in block[27..35].iter_mut().zip(codes) {
            *byte = (code >> 2) as u8;
        }
        block[35] = 0x20; // 640x480 at 60 Hz, which CTA-861 requires
        block[38..54].fill(1); // no standard timings
        let detailed = self.detailed().unwrap_or_else(|| {
            // The DisplayID block has the real one; a base block must still start with one.
            let plain = Self {
                mode: Mode::new(1920, 1080, 60_000),
                ..self.clone()
            };
            plain.detailed().unwrap_or_default()
        });
        block[54..72].copy_from_slice(&detailed);
        block[72..90].copy_from_slice(&text(0xfc, &self.name));
        block[90..108].copy_from_slice(&text(0xff, &self.serial_text));
        block[108..126].copy_from_slice(&self.range_limits());
        block[126] = extensions;
    }

    fn range_limits(&self) -> [u8; 18] {
        let mut limits = [0u8; 18];
        let Some((min, max)) = self.refresh_range_hz else {
            limits[3] = 0x10; // unused
            return limits;
        };
        let timing = timing(self.mode);
        let lines_khz =
            |hz: u32| u64::from(hz) * u64::from(self.mode.height + timing.v_blank) / 1000;
        limits[3] = 0xfd;
        // EDID 1.4: a flag adds 255 to a value past one byte.
        let mut flags = 0;
        let mut large = |value: u64, flag: u8| {
            if value > 255 {
                flags |= flag;
                u8::try_from(value - 255).unwrap_or(255)
            } else {
                value.max(1) as u8
            }
        };
        limits[6] = large(u64::from(max), 0b0010);
        limits[8] = large(lines_khz(max) + 1, 0b1000);
        limits[4] = flags;
        limits[5] = u8::try_from(min).unwrap_or(255).max(1);
        limits[7] = u8::try_from(lines_khz(min)).unwrap_or(255).max(1);
        limits[9] = u8::try_from(timing.clock_khz.div_ceil(10_000)).unwrap_or(255);
        limits[10] = 1; // range limits only
        limits[11] = b'\n';
        limits[12..].fill(b' ');
        limits
    }

    /// The preferred mode as a base block timing, unless a field is too small for it.
    fn detailed(&self) -> Option<[u8; 18]> {
        let timing = timing(self.mode);
        let clock = u16::try_from((timing.clock_khz + 5) / 10).ok()?;
        let twelve_bits = |value: u32| (value < 4096).then_some(value);
        let width = twelve_bits(self.mode.width)?;
        let height = twelve_bits(self.mode.height)?;
        let v_blank = twelve_bits(timing.v_blank)?;
        let (width_mm, height_mm) = (self.physical_mm.0.min(4095), self.physical_mm.1.min(4095));
        let high = |a: u32, b: u32| (((a >> 8) << 4) | (b >> 8)) as u8;
        let mut d = [0u8; 18];
        d[..2].copy_from_slice(&clock.to_le_bytes());
        d[2] = width as u8;
        d[3] = H_BLANK as u8;
        d[4] = high(width, H_BLANK);
        d[5] = height as u8;
        d[6] = v_blank as u8;
        d[7] = high(height, v_blank);
        d[8] = H_FRONT as u8;
        d[9] = H_SYNC as u8;
        d[10] = ((V_FRONT << 4) | V_SYNC) as u8;
        d[12] = width_mm as u8;
        d[13] = height_mm as u8;
        d[14] = high(width_mm, height_mm);
        d[17] = 0x1a; // digital separate sync, +hsync, -vsync
        Some(d)
    }

    fn cta_block(&self, block: &mut [u8]) {
        block[0] = 0x02;
        block[1] = 3;
        block[3] = 0x80; // underscanned
        let mut data = vec![0xe2, 0x00, 0xca]; // range selectable, never overscanned
        if let Some(hdr) = self.hdr {
            // Colorimetry: BT.2020 RGB, YCC and cYCC.
            data.extend([0xe3, 0x05, 0xe0, 0x00]);
            let max = luminance_code(hdr.max_nits);
            // SDR, PQ and HLG; static metadata type 1.
            data.extend([
                0xe6,
                0x06,
                0b1101,
                1,
                max,
                luminance_code(hdr.max_frame_average_nits),
                min_luminance_code(hdr.min_millinits, max),
            ]);
        }
        block[2] = 4 + data.len() as u8;
        block[4..4 + data.len()].copy_from_slice(&data);
    }

    /// A DisplayID 1.3 section with the product and one type I timing: 10 kHz clock steps up to
    /// 167 GHz and 16-bit sizes.
    fn display_id_block(&self, block: &mut [u8]) {
        let timing = timing(self.mode);
        let mut data = vec![0x00, 0, 12]; // product identification
        data.extend(self.manufacturer);
        data.extend(self.product.to_le_bytes());
        data.extend(self.serial.to_le_bytes());
        data.extend([1, 26, 0]); // week 1 of 2026, no name

        let bits = self.bits_per_color.clamp(8, 16) - 1;
        let sixteen = |value: u32| u16::try_from(value).unwrap_or(u16::MAX).to_le_bytes();
        data.extend([0x01, 0, 12]); // display parameters
        data.extend(sixteen(self.physical_mm.0 * 10));
        data.extend(sixteen(self.physical_mm.1 * 10));
        data.extend(sixteen(self.mode.width));
        data.extend(sixteen(self.mode.height));
        let ratio = f64::from(self.mode.width) / f64::from(self.mode.height.max(1));
        let ratio = ((ratio - 1.0) * 100.0).round().clamp(0.0, 255.0) as u8;
        data.extend([0, 120, ratio, (bits << 4) | bits]);

        data.extend([0x0f, 0, 10]); // display interface: DisplayPort 1.4, four lanes
        data.extend([0x84, 0x14, 0, 0, 0, 0, 0, 0, 0, 0]);

        data.extend([0x03, 0, 20]); // type I detailed timing
        let clock = ((timing.clock_khz + 5) / 10).clamp(1, 1 << 24) - 1;
        data.extend(&clock.to_le_bytes()[..3]);
        data.push(0x80 | aspect(self.mode)); // preferred
        for (value, flag) in [
            (self.mode.width, 0),
            (H_BLANK, 0),
            (H_FRONT, 0x8000), // +hsync
            (H_SYNC, 0),
            (self.mode.height, 0),
            (timing.v_blank, 0),
            (V_FRONT, 0),
            (V_SYNC, 0),
        ] {
            let value = u16::try_from(value.saturating_sub(1)).unwrap_or(u16::MAX);
            data.extend((value | flag).to_le_bytes());
        }

        block[0] = 0x70;
        let section = &mut block[1..];
        section[0] = 0x13;
        section[1] = data.len() as u8;
        section[2] = 3; // stand-alone display
        section[4..4 + data.len()].copy_from_slice(&data);
        // The section has a checksum of its own, before the block's.
        checksum(&mut section[..5 + data.len()]);
    }
}

fn aspect(mode: Mode) -> u8 {
    [
        (1, 1),
        (5, 4),
        (4, 3),
        (15, 9),
        (16, 9),
        (16, 10),
        (64, 27),
        (256, 135),
    ]
    .into_iter()
    .position(|(w, h)| u64::from(mode.width) * h == u64::from(mode.height) * w)
    .and_then(|at| u8::try_from(at).ok())
    .unwrap_or(8)
}

/// Make the bytes sum to 0 modulo 256 through the last one.
fn checksum(bytes: &mut [u8]) {
    if let Some((last, rest)) = bytes.split_last_mut() {
        *last = rest
            .iter()
            .fold(0u8, |sum, byte| sum.wrapping_add(*byte))
            .wrapping_neg();
    }
}
