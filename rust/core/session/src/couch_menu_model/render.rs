//! Draws a page into the 1x panel the encoder composites (section 6.5) in
//! the Rubylight 8.0 Studio Console look: a rounded obsidian `STAGE` shell
//! with a specular `EDGE_TOP` top rim and `HAIRLINE` border, a header with
//! the `"R"` badge, a recessed telemetry strip, crisp framed row cards with
//! luminous active focus glow, readable sliders and toggle pills, unified
//! status banners, and optically centred multi-locale footer keycap pills.
//! Colours come from [`super::theme_70`] only.
use std::borrow::Cow;
use std::sync::OnceLock;

use super::model::{Line, Menu, Snapshot, Style, Widget, fit};
use super::theme_70::{
    BANNER_ERR_BG, BANNER_INFO_BG, BANNER_WARN_BG, BRAND, CARD, CARD_RIM, EDGE_TOP, ERROR, FOCUS,
    FOCUS_RIM, FOCUS_TROUGH, HAIRLINE, INK, INK_2, MUTED, Rgb, SURFACE_SUB, WARN,
};
use super::widgets::{self, Canvas, Tone};
use butterpollo_input_policy::couch_menu::{
    Frame,
    font::{self, Font},
    layout::{COLUMNS, Layout},
};

/// Text columns a slider's rail takes.
const RAIL_COLUMNS: u32 = 5;

/// One page's geometry at 1x.
struct Grid {
    font: &'static Font,
    pad: [u32; 2],
    /// Width of the canvas.
    width: u32,
    /// Cell height over 32: the widgets' unit.
    u: f32,
}

impl Grid {
    /// Left edge of text column `column`.
    fn x(&self, column: u32) -> u32 {
        self.pad[0] + column * self.font.width
    }
    /// Top of text line `line`.
    fn y(&self, line: usize) -> u32 {
        self.pad[1] + line as u32 * self.font.height
    }
    /// Optical text baseline offset inside a row card so Spleen ascenders,
    /// umlauts (`ü`, `ö`, `ä`) and descenders (`g`, `p`, `y`) sit evenly inside
    /// the card at both 16×32 (`u = 1.0`, `-1 px`) and 8×16 (`u = 0.5`, `0 px`).
    fn text_y(&self, y: u32) -> u32 {
        y.saturating_sub((0.9 * self.u).floor() as u32)
    }
}

/// Draws `menu`'s current page for `snap` at `layout`'s font, centred in the
/// target.
pub fn render(menu: &Menu, snap: &Snapshot, layout: &Layout) -> Frame {
    let lines = menu.lines(snap);
    let count = lines.len() as u32;
    let rect = layout.panel(count);
    let [width, height] = layout.size_1x(count);
    let font = layout.font.font();
    let grid = Grid {
        font,
        pad: layout.padding(),
        width,
        u: font.height as f32 / 32.,
    };
    let mut canvas = Canvas::with_panel_shell(width, height, 12. * grid.u);

    // Draw unified status banners behind any contiguous non-empty Message / Error run.
    let confirm_banner = menu.is_confirm_banner();
    draw_banners(&mut canvas, &grid, &lines, confirm_banner);

    // Paint non-focused elements first so the focused row's soft outer halo and
    // crisp rim lift cleanly over adjacent card gutters.
    let mut focused_row: Option<(usize, &Line, bool)> = None;
    for (index, line) in lines.iter().enumerate() {
        let y = grid.y(index);
        match line.style {
            Style::Title => header(&mut canvas, &grid, y, &line.text),
            Style::Row {
                focus: true,
                locked,
            } => {
                focused_row = Some((index, line, locked));
            }
            Style::Row {
                focus: false,
                locked,
            } => row(&mut canvas, &grid, y, line, false, locked),
            Style::Info => info_bar(&mut canvas, &grid, y, &line.text),
            Style::Note => note_line(&mut canvas, &grid, y, &line.text),
            Style::Hint => {
                let prev_is_banner = index > 0
                    && matches!(lines[index - 1].style, Style::Message | Style::Error)
                    && !lines[index - 1].text.trim().is_empty();
                hint_bar(&mut canvas, &grid, y, &line.text, !prev_is_banner);
            }
            Style::Message => {
                if !line.text.trim().is_empty() {
                    let shift = banner_text_shift(&line.text, grid.u);
                    text(
                        &mut canvas,
                        font,
                        [grid.x(0) + shift, grid.text_y(y)],
                        &line.text,
                        INK,
                        false,
                    );
                }
            }
            Style::Error => {
                if !line.text.trim().is_empty() {
                    let shift = banner_text_shift(&line.text, grid.u);
                    text(
                        &mut canvas,
                        font,
                        [grid.x(0) + shift, grid.text_y(y)],
                        &line.text,
                        ERROR,
                        false,
                    );
                }
            }
        }
    }
    if let Some((index, line, locked)) = focused_row {
        row(&mut canvas, &grid, grid.y(index), line, true, locked);
    }

    // The relative-mouse cursor, tracked while the menu is open.
    if let Some((hx, hy)) = menu.hover() {
        let scale = layout.scale.max(1) as f32;
        let px = hx * layout.target[0] as f32 / scale - rect.origin[0] as f32 / scale;
        let py = hy * layout.target[1] as f32 / scale - rect.origin[1] as f32 / scale;
        if px >= 0. && py >= 0. && px < width as f32 && py < height as f32 {
            let s = (9. * grid.u).max(4.);
            widgets::cursor(&mut canvas, [px, py], s);
        }
    }
    Frame {
        origin: rect.origin,
        size: rect.size,
        target: layout.target,
        scale: layout.scale,
        rgba: canvas.rgba,
    }
}

/// Extra left inset for status banner text so it clears the left accent bar
/// without pushing full 34-column messages past the right card margin.
fn banner_text_shift(line: &str, u: f32) -> u32 {
    if line.chars().count() < COLUMNS as usize {
        (5. * u).round() as u32
    } else {
        0
    }
}

/// Draws a unified rounded banner card behind each contiguous non-empty run of
/// `Style::Message` or `Style::Error` lines.
fn draw_banners(canvas: &mut Canvas, grid: &Grid, lines: &[Line], confirm_banner: bool) {
    let mut i = 0;
    while i < lines.len() {
        let kind = match lines[i].style {
            Style::Error if !lines[i].text.trim().is_empty() => Some(true),
            Style::Message if !lines[i].text.trim().is_empty() => Some(false),
            _ => None,
        };
        let Some(is_error) = kind else {
            i += 1;
            continue;
        };
        let start = i;
        while i < lines.len()
            && matches!(
                (is_error, lines[i].style),
                (true, Style::Error) | (false, Style::Message)
            )
            && !lines[i].text.trim().is_empty()
        {
            i += 1;
        }
        let u = grid.u;
        let top = grid.y(start) as f32 + (1. * u).max(1.);
        let total_h = ((i - start) as u32 * grid.font.height) as f32 - (2. * u).max(2.);
        let card = [
            (grid.pad[0] / 2) as f32,
            top,
            (grid.width - grid.pad[0]) as f32,
            total_h,
        ];
        let (bg, border, accent) = if is_error {
            (BANNER_ERR_BG, ERROR, ERROR)
        } else if confirm_banner {
            (BANNER_WARN_BG, WARN, WARN)
        } else {
            (BANNER_INFO_BG, CARD_RIM, EDGE_TOP)
        };
        canvas.rounded_framed(card, 6. * u, 1., border, bg);
        let stripe_w = (3. * u).max(2.);
        let inset_y = (4. * u).max(2.);
        canvas.rounded(
            [
                card[0] + (2. * u).max(1.),
                card[1] + inset_y,
                stripe_w,
                (card[3] - 2. * inset_y).max(2.),
            ],
            stripe_w / 2.,
            accent,
        );
    }
}

/// Draws the recessed telemetry / profile bar below the header.
fn info_bar(canvas: &mut Canvas, grid: &Grid, y: u32, raw: &str) {
    let u = grid.u;
    let strip = [
        (grid.pad[0] / 2) as f32,
        y as f32 + (2. * u).max(1.),
        (grid.width - grid.pad[0]) as f32,
        grid.font.height as f32 - (4. * u).max(2.),
    ];
    canvas.rounded_framed(strip, 5. * u, 1., CARD_RIM, SURFACE_SUB);
    let ty = grid.text_y(y);
    if let Some((prefix, rest)) = raw.split_once(": ")
        && prefix.chars().count() <= 12
        && !rest.is_empty()
    {
        let label = &raw[..prefix.len() + 2];
        let label_cols = label.chars().count() as u32;
        text(canvas, grid.font, [grid.x(0), ty], label, MUTED, false);
        text(
            canvas,
            grid.font,
            [grid.x(label_cols), ty],
            rest,
            INK,
            false,
        );
    } else {
        text(canvas, grid.font, [grid.x(0), ty], raw, INK_2, false);
    }
}

/// Draws a sub-caption note tucked visually beneath its parent setting row.
fn note_line(canvas: &mut Canvas, grid: &Grid, y: u32, raw: &str) {
    let u = grid.u;
    let bar_w = (2. * u).max(1.5);
    let bar_h = (18. * u).max(8.);
    canvas.rounded(
        [
            grid.x(0) as f32 + (4. * u).round(),
            y as f32 + (2. * u).round(),
            bar_w,
            bar_h,
        ],
        bar_w / 2.,
        HAIRLINE,
    );
    let note_y = y.saturating_sub((2.5 * u).round() as u32);
    text(canvas, grid.font, [grid.x(0), note_y], raw, MUTED, false);
}

/// Precomputed bitmasks for one glyph in a fixed Spleen atlas (`<= 16x32`),
/// avoiding repeated `Font::pixel` lookups and neighbor scans during rendering.
struct GlyphMasks {
    lit: [u16; 32],
    /// Bit `gx` set iff `lit(gx) && !lit(gx + 1) && !lit(gx + 2)` (draws at `left + gx + 1`).
    bold_extra: [u16; 32],
    /// Diagonal-curve AA pixels with `steps == 1` (`cov = 0.24`).
    aa_low: [u16; 32],
    /// Diagonal-curve AA pixels with `steps >= 2` (`cov = 0.36`).
    aa_high: [u16; 32],
    y_min: u8,
    y_max: u8,
}

const ATLAS_GLYPHS: usize = 95 + 96;

#[inline]
fn atlas_index(c: char) -> usize {
    match c as u32 {
        code @ 0x20..=0x7e => code as usize - 0x20,
        code @ 0xa0..=0xff => code as usize - 0xa0 + 95,
        _ => b'?' as usize - 0x20,
    }
}

fn build_atlas(font: &'static Font) -> Box<[GlyphMasks; ATLAS_GLYPHS]> {
    let smooth = font.height >= 32;
    let w = font.width as i32;
    let h = font.height as i32;
    Box::new(std::array::from_fn(|idx| {
        let c = if idx < 95 {
            char::from_u32((idx + 0x20) as u32).unwrap()
        } else {
            char::from_u32((idx - 95 + 0xa0) as u32).unwrap()
        };
        let lit_at = |gx: i32, gy: i32| -> bool {
            gx >= 0 && gy >= 0 && gx < w && gy < h && font.pixel(c, gx as u32, gy as u32)
        };
        let mut lit = [0u16; 32];
        let mut bold_extra = [0u16; 32];
        let mut aa_low = [0u16; 32];
        let mut aa_high = [0u16; 32];
        let mut y_min = font.height as u8;
        let mut y_max = 0u8;
        for gy in 0..font.height {
            let iy = gy as i32;
            let mut r_lit = 0u16;
            let mut r_bold = 0u16;
            let mut r_low = 0u16;
            let mut r_high = 0u16;
            for gx in 0..font.width {
                let ix = gx as i32;
                let bit = 1u16 << gx;
                if font.pixel(c, gx, gy) {
                    r_lit |= bit;
                    if !lit_at(ix + 1, iy) && !lit_at(ix + 2, iy) {
                        r_bold |= bit;
                    }
                } else if smooth {
                    let mut steps = 0u32;
                    for (dx, dy) in [(-1, -1), (1, -1), (-1, 1), (1, 1)] {
                        if lit_at(ix + dx, iy) && lit_at(ix, iy + dy) && !lit_at(ix + dx, iy + dy) {
                            steps += 1;
                        }
                    }
                    if steps == 1 {
                        r_low |= bit;
                    } else if steps >= 2 {
                        r_high |= bit;
                    }
                }
            }
            let row = gy as usize;
            lit[row] = r_lit;
            bold_extra[row] = r_bold;
            aa_low[row] = r_low;
            aa_high[row] = r_high;
            if (r_lit | r_bold | r_low | r_high) != 0 {
                y_min = y_min.min(gy as u8);
                y_max = gy as u8 + 1;
            }
        }
        GlyphMasks {
            lit,
            bold_extra,
            aa_low,
            aa_high,
            y_min,
            y_max,
        }
    }))
}

fn cached_atlas(font: &Font) -> Option<&'static [GlyphMasks; ATLAS_GLYPHS]> {
    static SMALL_ATLAS: OnceLock<Box<[GlyphMasks; ATLAS_GLYPHS]>> = OnceLock::new();
    static LARGE_ATLAS: OnceLock<Box<[GlyphMasks; ATLAS_GLYPHS]>> = OnceLock::new();
    if std::ptr::eq(font, &font::SMALL) {
        Some(SMALL_ATLAS.get_or_init(|| build_atlas(&font::SMALL)))
    } else if std::ptr::eq(font, &font::LARGE) {
        Some(LARGE_ATLAS.get_or_init(|| build_atlas(&font::LARGE)))
    } else {
        None
    }
}

/// Draws `chars` from (`x`, `y`) in Spleen glyphs with subtle diagonal-curve
/// anti-aliasing at 16x32 and a crisp fractional semibold stroke when `bold` is
/// set (avoiding 2-px smearing while keeping counters open).
fn text(canvas: &mut Canvas, font: &Font, [x, y]: [u32; 2], chars: &str, ink: Rgb, bold: bool) {
    let limit = canvas.width - 1;
    let smooth = font.height >= 32;
    if let Some(atlas) = cached_atlas(font)
        && y + font.height <= canvas.height
    {
        for (column, c) in chars.chars().enumerate() {
            let left = x + column as u32 * font.width;
            if left + font.width > limit {
                break;
            }
            let glyph = &atlas[atlas_index(c)];
            if glyph.y_min >= glyph.y_max {
                continue;
            }
            for gy in glyph.y_min..glyph.y_max {
                let row = gy as usize;
                let py = y + u32::from(gy);
                let mut lit = glyph.lit[row];
                while lit != 0 {
                    let gx = lit.trailing_zeros();
                    lit &= lit - 1;
                    canvas.set_rgb_unchecked(left + gx, py, ink);
                }
                // `bold_extra` at `gx + 1` runs strictly before `smooth` AA at `gx + 1`,
                // preserving the exact left-to-right blend order when both hit the same pixel.
                if bold {
                    let mut b = glyph.bold_extra[row];
                    while b != 0 {
                        let gx = b.trailing_zeros();
                        b &= b - 1;
                        let px = left + gx + 1;
                        if px < limit {
                            canvas.blend_unchecked(px, py, ink, 0.55);
                        }
                    }
                }
                if smooth {
                    let mut lo = glyph.aa_low[row];
                    while lo != 0 {
                        let gx = lo.trailing_zeros();
                        lo &= lo - 1;
                        canvas.blend_unchecked(left + gx, py, ink, 0.24);
                    }
                    let mut hi = glyph.aa_high[row];
                    while hi != 0 {
                        let gx = hi.trailing_zeros();
                        hi &= hi - 1;
                        canvas.blend_unchecked(left + gx, py, ink, 0.36);
                    }
                }
            }
        }
        return;
    }
    for (column, c) in chars.chars().enumerate() {
        let left = x + column as u32 * font.width;
        if left + font.width > limit {
            break;
        }
        let lit = |gx: i32, gy: i32| -> bool {
            gx >= 0
                && gy >= 0
                && (gx as u32) < font.width
                && (gy as u32) < font.height
                && font.pixel(c, gx as u32, gy as u32)
        };
        for gy in 0..font.height {
            for gx in 0..font.width {
                let (ix, iy) = (gx as i32, gy as i32);
                if font.pixel(c, gx, gy) {
                    canvas.fill([left + gx, y + gy, 1, 1], ink);
                    if bold && !lit(ix + 1, iy) && !lit(ix + 2, iy) && left + gx + 1 < limit {
                        canvas.blend((left + gx + 1) as i64, (y + gy) as i64, ink, 0.55);
                    }
                } else if smooth {
                    let mut steps = 0u32;
                    for (dx, dy) in [(-1, -1), (1, -1), (-1, 1), (1, 1)] {
                        if lit(ix + dx, iy) && lit(ix, iy + dy) && !lit(ix + dx, iy + dy) {
                            steps += 1;
                        }
                    }
                    if steps > 0 {
                        let cov = (steps as f32 * 0.24).min(0.36);
                        canvas.blend((left + gx) as i64, (y + gy) as i64, ink, cov);
                    }
                }
            }
        }
    }
}

/// Parses `"A: select  B: back  Chord: close"` or single-space localized forms
/// such as French `"Combo: fermer A: choisir B: retour"` into `(key, action)` pairs.
fn parse_hint_segments(raw: &str) -> Vec<(Cow<'_, str>, Cow<'_, str>)> {
    let double: Vec<(Cow<'_, str>, Cow<'_, str>)> = raw
        .split("  ")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .filter_map(|seg| seg.split_once(':'))
        .map(|(k, v)| (Cow::Borrowed(k.trim()), Cow::Borrowed(v.trim())))
        .filter(|(k, v)| !k.is_empty() && !v.is_empty())
        .collect();
    if double.len() >= 2 {
        return double;
    }
    let mut single: Vec<(Cow<'_, str>, Cow<'_, str>)> = Vec::new();
    for token in raw.split_whitespace() {
        if let Some(key) = token.strip_suffix(':')
            && !key.is_empty()
        {
            single.push((Cow::Borrowed(key), Cow::Borrowed("")));
        } else if let Some((_, action)) = single.last_mut() {
            if action.is_empty() {
                *action = Cow::Borrowed(token);
            } else {
                let owned = action.to_mut();
                owned.push(' ');
                owned.push_str(token);
            }
        }
    }
    if single.len() >= 2 && single.iter().all(|(k, v)| !k.is_empty() && !v.is_empty()) {
        single
    } else {
        Vec::new()
    }
}

/// Renders the footer hint bar (`"A: select  B: back  Chord: close"`) with rounded
/// keycap pills around each chord/button label, adapting spacing for long German
/// and European strings, and falling back to plain text if unformatted.
fn hint_bar(canvas: &mut Canvas, grid: &Grid, y: u32, raw: &str, draw_rule: bool) {
    let u = grid.u;
    if draw_rule && y >= (3. * u).round() as u32 + 2 {
        let rule_y = y - (3. * u).round() as u32;
        canvas.fill(
            [grid.pad[0] / 2, rule_y, grid.width - grid.pad[0], 1],
            HAIRLINE,
        );
    }
    let parts = parse_hint_segments(raw);
    if parts.len() < 2 {
        text(
            canvas,
            grid.font,
            [grid.x(0), grid.text_y(y)],
            raw,
            MUTED,
            false,
        );
        return;
    }
    let font = grid.font;
    let mut pad_x = (7. * u).round().max(3.);
    let mut act_gap = (7. * u).round().max(4.);
    let mut group_gap = (16. * u).round().max(8.);
    let available = (canvas.width - grid.pad[0] / 2 - grid.x(0)) as f32;
    let total_width = |px: f32, ag: f32, gg: f32| -> f32 {
        parts
            .iter()
            .enumerate()
            .map(|(idx, (k, a))| {
                let kw = (k.chars().count() as u32 * font.width) as f32 + 2. * px;
                let aw = (a.chars().count() as u32 * font.width) as f32;
                kw + ag + aw + if idx + 1 < parts.len() { gg } else { 0. }
            })
            .sum()
    };
    if total_width(pad_x, act_gap, group_gap) > available {
        group_gap = (10. * u).round().max(5.);
        pad_x = (5. * u).round().max(2.);
        act_gap = (5. * u).round().max(3.);
    }
    if total_width(pad_x, act_gap, group_gap) > available {
        group_gap = (7. * u).round().max(4.);
        pad_x = (3. * u).round().max(2.);
        act_gap = (4. * u).round().max(2.);
    }
    let cap_h = (25. * u).round().max(13.);
    // Spleen 16×32 caps span rows 6..=25 (centre 15.5); placing the 25-px pill
    // at `y + 3` centres it optically at `y + 15.5` with symmetric 3-px air.
    let cap_y = y as f32 + (3. * u).round();
    let text_y = y;
    let mut cursor = grid.x(0) as f32;
    let max_right = (canvas.width - grid.pad[0] / 2) as f32;
    for (key, action) in &parts {
        let key_w = (key.chars().count() as u32 * font.width) as f32;
        let pill_w = key_w + 2. * pad_x;
        let act_w = (action.chars().count() as u32 * font.width) as f32;
        if cursor + pill_w + act_gap + act_w > max_right {
            break;
        }
        widgets::keycap(canvas, [cursor, cap_y, pill_w, cap_h], u);
        text(
            canvas,
            font,
            [(cursor + pad_x).round() as u32, text_y],
            key,
            INK,
            false,
        );
        let act_x = (cursor + pill_w + act_gap).round() as u32;
        text(canvas, font, [act_x, text_y], action, MUTED, false);
        cursor = act_x as f32 + act_w + group_gap;
    }
}

/// The header strip: the `"R"` badge, the title in semibold INK, and a hairline
/// rule under the strip across the container with a crisp ruby brand accent.
fn header(canvas: &mut Canvas, grid: &Grid, y: u32, title: &str) {
    let cell = grid.font.height as f32;
    let size = (cell * 0.78).round();
    let badge_y = y as f32 + ((cell - size) / 2.).round();
    widgets::badge(canvas, [grid.x(0) as f32, badge_y], size);
    let title = fit(title, COLUMNS as usize - 2);
    let title_y = grid.text_y(y);
    text(canvas, grid.font, [grid.x(2), title_y], &title, INK, true);
    let rule = y + grid.font.height - 1;
    canvas.fill([1, rule, grid.width - 2, 1], HAIRLINE);
    canvas.fill([grid.x(0), rule, size as u32, 1], BRAND);
}

/// A row card inset in its line, the label left and the value right.
fn row(canvas: &mut Canvas, grid: &Grid, y: u32, line: &Line, focus: bool, locked: bool) {
    let font = grid.font;
    let u = grid.u;
    let tone = match (focus, locked) {
        (_, true) => Tone::Locked,
        (true, false) => Tone::Focused,
        (false, false) => Tone::Normal,
    };
    let gap = (1. * u).max(1.);
    let card = [
        (grid.pad[0] / 2) as f32,
        y as f32 + gap,
        (grid.width - grid.pad[0]) as f32,
        font.height as f32 - 2. * gap,
    ];
    let radius = 7. * u;
    if focus && locked {
        // Focused locked row: soft ruby outer glow, crisp high-contrast 2-px
        // focus ring (leaves generous inner height so switches never collide),
        // and a clean left accent marker separated from the label.
        widgets::focus_halo(canvas, card, radius, u);
        let ring = (2. * u).max(2.);
        canvas.rounded_framed(card, radius, ring, FOCUS, CARD);
        let [cx, cy, _, ch] = card;
        let inset = (5. * u).max(3.);
        let marker = [
            cx + ring + (2.5 * u).max(1.5),
            cy + inset,
            (2.5 * u).max(2.),
            (ch - 2. * inset).max(2.),
        ];
        canvas.rounded(marker, marker[2] / 2., FOCUS_RIM);
    } else if tone == Tone::Focused {
        widgets::focus_halo(canvas, card, radius, u);
        canvas.rounded_framed(card, radius, 1., FOCUS_RIM, FOCUS);
    } else if tone == Tone::Locked {
        canvas.rounded_framed(card, radius, 1., CARD_RIM, SURFACE_SUB);
    } else {
        canvas.rounded_framed(card, radius, 1., CARD_RIM, CARD);
    }
    let (label_ink, value_ink) = widgets::inks(tone);
    let split_byte = if line.value == 0 {
        line.text.len()
    } else {
        line.text
            .char_indices()
            .rev()
            .nth(line.value - 1)
            .map_or(0, |(idx, _)| idx)
    };
    let label = line.text[..split_byte].trim_end();
    let value = &line.text[split_byte..];
    let right = grid.x(COLUMNS);
    let cy = y as f32 + font.height as f32 / 2.;
    let text_y = grid.text_y(y);
    // The first column the label may not reach.
    let label_end = match line.widget {
        _ if line.value == 0 => COLUMNS + 1,
        Widget::Switch(on) => {
            let left = widgets::switch(canvas, right as f32, cy, u, on, tone);
            ((left - grid.x(0) as f32) / font.width as f32).floor() as u32
        }
        Widget::Slider {
            value: at,
            min,
            max,
        } => {
            let shown = unwrap_chevrons(value).unwrap_or(value);
            let columns = shown.chars().count() as u32;
            text(
                canvas,
                font,
                [grid.x(COLUMNS - columns), text_y],
                shown,
                value_ink,
                tone == Tone::Focused,
            );
            let start = COLUMNS.saturating_sub(columns + 1 + RAIL_COLUMNS);
            let span = (max - min).max(1) as f32;
            let fraction = (at - min) as f32 / span;
            let rail = [grid.x(start) as f32, (RAIL_COLUMNS * font.width) as f32];
            widgets::slider(canvas, rail, cy, u, fraction, tone);
            start
        }
        Widget::Choice if unwrap_chevrons(value).is_some() => {
            let n = line.value as u32;
            let pill_x = grid.x(COLUMNS - n) as f32 - (4. * u).round();
            let pill_w = (n * font.width) as f32 + (8. * u).round();
            let pill_h = (25. * u).round().max(12.);
            let pill_y = y as f32 + (2.5 * u).round();
            let pill_cy = pill_y + pill_h / 2.;
            let (pill_border, pill_bg) = match tone {
                Tone::Focused => (FOCUS_RIM, FOCUS_TROUGH),
                Tone::Normal => (CARD_RIM, SURFACE_SUB),
                Tone::Locked => (HAIRLINE, SURFACE_SUB),
            };
            canvas.rounded_framed(
                [pill_x, pill_y, pill_w, pill_h],
                pill_h / 2.,
                1.,
                pill_border,
                pill_bg,
            );
            let middle = |column: u32| (grid.x(column) + font.width / 2) as f32;
            widgets::chevron(canvas, [middle(COLUMNS - n), pill_cy], u, false, value_ink);
            widgets::chevron(canvas, [middle(COLUMNS - 1), pill_cy], u, true, value_ink);
            let inner = unwrap_chevrons(value).unwrap_or_default();
            text(
                canvas,
                font,
                [grid.x(COLUMNS - n + 2), text_y],
                inner,
                value_ink,
                tone == Tone::Focused,
            );
            COLUMNS - n
        }
        Widget::Choice => {
            let n = line.value as u32;
            let val_x = grid.x(COLUMNS - n);
            let pill_pad = (5. * u).round();
            let pill_h = (25. * u).round().max(12.);
            let pill_y = y as f32 + (2.5 * u).round();
            let pill_x = val_x as f32 - pill_pad;
            let pill_w = (n * font.width) as f32 + 2. * pill_pad;
            if pill_x > grid.x(label.chars().count().min(COLUMNS as usize) as u32) as f32 + 4. * u {
                canvas.rounded_framed(
                    [pill_x, pill_y, pill_w, pill_h],
                    (5. * u).max(3.),
                    1.,
                    CARD_RIM,
                    SURFACE_SUB,
                );
            }
            text(canvas, font, [val_x, text_y], value, value_ink, false);
            COLUMNS - n
        }
        Widget::Link => {
            let middle = (grid.x(COLUMNS - 1) + font.width / 2) as f32;
            widgets::chevron(canvas, [middle, cy], u, true, value_ink);
            COLUMNS - 1
        }
        _ => {
            let n = line.value as u32;
            text(
                canvas,
                font,
                [grid.x(COLUMNS - n), text_y],
                value,
                value_ink,
                false,
            );
            COLUMNS - n
        }
    };
    // A focused locked row shifts its label right past the left accent marker;
    // the room calculation leaves those columns so the label never runs into the value.
    let shift_px = if focus && locked {
        (9. * u).round() as u32
    } else {
        0
    };
    let shift_cols = shift_px.div_ceil(font.width.max(1)) as usize;
    let room = (label_end.saturating_sub(1) as usize).saturating_sub(shift_cols);
    let label_fitted: Cow<'_, str> = if label.chars().count() > room && line.value > 0 {
        Cow::Owned(fit(label, room))
    } else {
        Cow::Borrowed(label)
    };
    let label_x = grid.x(0) + shift_px;
    text(
        canvas,
        font,
        [label_x, text_y],
        &label_fitted,
        label_ink,
        tone == Tone::Focused,
    );
}

/// `value` without the model's `< ` and ` >`, if it has them.
fn unwrap_chevrons(value: &str) -> Option<&str> {
    value.strip_prefix("< ")?.strip_suffix(" >")
}

#[cfg(test)]
mod tests;
