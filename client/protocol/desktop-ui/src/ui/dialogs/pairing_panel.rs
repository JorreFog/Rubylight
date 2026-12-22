//! The PC selected for pairing, where to enter its PIN, and recovery after a failed attempt.
//! Keep the actions within reach even if a translation or PC name needs another line.

use super::*;
use crate::ui::design_tokens as t;
use crate::ui::pcs::{display_well, well_under};
use egui::Shape;

/// The panel's column.
const WIDTH: f32 = 440.0;
/// The well its mark stands in.
const WELL: f32 = 56.0;
/// A PIN's cell, the gap between two, and its digit.
const CELL: Vec2 = vec2(72.0, 92.0);
const CELL_GAP: f32 = 12.0;
const DIGIT: f32 = 44.0;
/// What a short window makes of the cells, so the words under them keep their room.
const SHORT: f32 = 0.75;
const SPINNER_R: f32 = 9.0;
/// Between the panel's two buttons: room for the focus ring of the one beside the other.
const BUTTON_GAP: f32 = space::L;
const BUTTON: Size = Size {
    height: t::SIZE_TOUCH_MIN,
    ..Size::CONTROL
};

/// A small window or a folded phone still keeps the panel clear of both edges.
pub(super) fn fit_width(ui: &mut Ui, width: f32) {
    let room = ui.ctx().content_rect().width() - 2.0 * (DIALOG_MARGIN + space::M);
    dialog_width(ui, width.min(room.max(160.0)));
}

/// Manual addresses and one-time PINs use the same order as the other dialogs.
/// Longer translations can take another row instead of pushing Cancel off screen.
pub(super) fn form_actions(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    let order = Layout::right_to_left(Align::Center).with_main_wrap(true);
    ui.add_space(gaps(ui).0);
    ui.allocate_ui_with_layout(vec2(ui.available_width(), BUTTON.height), order, |ui| {
        ui.spacing_mut().item_spacing = Vec2::splat(space::M);
        add(ui);
    });
}

pub(super) fn form_button(ui: &mut Ui, words: &str, tone: Tone, enabled: bool) -> Response {
    ui.add_enabled(enabled, |ui: &mut Ui| button(ui, None, words, tone, BUTTON))
}

/// Keep Add and Cancel together. On a narrow window the clipboard shortcut
/// takes its own row, next to the address it fills.
pub(super) fn separate_paste(ui: &Ui) -> bool {
    let buttons: f32 = [tr("Add"), tr("Paste link"), tr("Cancel")]
        .into_iter()
        .map(|label| chrome::measure(ui, label, semibold(BUTTON.font)) + 2.0 * BUTTON.pad)
        .sum();
    buttons + 2.0 * space::M > ui.available_width()
}

pub(super) fn paste_row(ui: &mut Ui) -> Response {
    wide_row(ui, tr("Paste link"))
}

/// A quiet button as wide as the dialog, on a row of its own.
pub(super) fn wide_row(ui: &mut Ui, words: &str) -> Response {
    ui.add_space(space::S);
    button_at_least(
        ui,
        None,
        None,
        words,
        None,
        Tone::Quiet,
        BUTTON,
        ui.available_width(),
    )
}

/// Keep the controller keyboard's key sizes and let focus reveal the next
/// column or row in a small window. The address and actions remain visible.
pub(super) fn form_pad(
    ui: &mut Ui,
    words: &mut String,
    limit: Option<usize>,
    rows: usize,
    first: bool,
) -> Response {
    let width = ui.available_width();
    let footer = rows as f32 * (BUTTON.height + BUTTON_GAP);
    let room = ui.ctx().content_rect().height()
        - 2.0 * (DIALOG_MARGIN + space::M)
        - footer
        - ui.min_rect().height();
    let pad = Id::unique("pairing-form-pad");
    let mut keys = egui::ScrollArea::both();
    if first {
        keys = keys.scroll_offset(Vec2::ZERO);
    }
    keys.id_salt(pad)
        .auto_shrink([false, true])
        .max_height(room.max(48.0))
        .show(ui, |ui| {
            // text_pad has ten 36-point keys per row with four-point gaps.
            // The focus follower needs the full content bounds before layout.
            const RING: i8 = 7;
            ui.set_width(width.max(396.0 + 2.0 * f32::from(RING)));
            crate::gui::follow_focus_under(ui, pad, 0.0);
            egui::Frame::new()
                .inner_margin(Margin::same(RING))
                .show(ui, |ui| text_pad(ui, words, limit))
                .inner
        })
        .inner
}

/// The instructions can scroll in landscape. The actions stay on screen.
fn body(ui: &mut Ui, rows: usize, first: bool, add: impl FnOnce(&mut Ui)) {
    let (large, _) = gaps(ui);
    let footer = rows as f32 * (BUTTON.height + BUTTON_GAP);
    let room = ui.ctx().content_rect().height() - 2.0 * (DIALOG_MARGIN + space::M) - footer - large;
    let height = room.max(72.0);
    ui.spacing_mut().scroll = egui::style::ScrollStyle::thin();
    let mut steps = egui::ScrollArea::vertical();
    if first {
        steps = steps.vertical_scroll_offset(0.0);
    }
    steps
        .max_height(height)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            add(ui);
            // This text has no focusable controls. The D-pad must be able to
            // read the rest even with focus on the last action in the dialog.
            if ui.min_rect().height() > height {
                let direction = ui.input(|i| {
                    if i.key_pressed(Key::ArrowDown) || i.key_pressed(Key::PageDown) {
                        -1.0
                    } else if i.key_pressed(Key::ArrowUp) || i.key_pressed(Key::PageUp) {
                        1.0
                    } else {
                        0.0
                    }
                });
                if direction != 0.0 {
                    ui.scroll_with_delta(vec2(0.0, direction * height * 0.7));
                }
            }
        });
    ui.add_space(large);
}

/// The larger and the smaller gap between the panel's parts: closer in a short window.
fn gaps(ui: &Ui) -> (f32, f32) {
    if short_window(ui.ctx()) {
        (space::M, space::S)
    } else {
        (space::L, space::M)
    }
}

/// The mark at the panel's top, in its well. A short window does without: the PIN keeps its room.
fn mark(ui: &mut Ui, draw: impl FnOnce(&mut Vec<Shape>, &egui::Context, Rect)) {
    if short_window(ui.ctx()) || ui.available_width() < 340.0 {
        return;
    }
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), WELL), Sense::hover());
    let mut out = Vec::new();
    draw(
        &mut out,
        ui.ctx(),
        Rect::from_center_size(row.center(), Vec2::splat(WELL)),
    );
    ui.painter().extend(out);
    ui.add_space(space::M);
}

/// An exclamation mark in a ring, in the middle of `well`.
fn alert(out: &mut Vec<Shape>, well: Rect, ink: Color32) {
    const BAR: f32 = 2.0;
    let middle = well.center();
    out.push(Shape::circle_stroke(middle, 14.0, Stroke::new(1.75, ink)));
    let bar = [
        pos2(middle.x, middle.y - 7.0),
        pos2(middle.x, middle.y + 1.5),
    ];
    out.push(Shape::line_segment(bar, Stroke::new(BAR, ink)));
    out.extend(bar.map(|end| Shape::circle_filled(end, BAR / 2.0, ink)));
    out.push(Shape::circle_filled(
        pos2(middle.x, middle.y + 6.5),
        1.4,
        ink,
    ));
}

/// The panel's heading, centred; a long PC name wraps.
fn heading(ui: &mut Ui, words: &str) {
    ui.vertical_centered(|ui| {
        name_dialog(
            ui.heading(
                RichText::new(words)
                    .font(bold(text::TITLE))
                    .color(ON_SURFACE),
            ),
        )
    });
}

/// Name each step in Help. Next to a live PIN, the instructions stand on their own.
fn step(ui: &mut Ui, icon: Icon, title: Option<&str>, words: &str) {
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = space::M;
        let (mark, _) = ui.allocate_exact_size(Vec2::splat(text::TITLE), Sense::hover());
        icons::paint(ui.painter(), icon, mark, *ACCENT_TEXT);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = space::XS;
            if let Some(title) = title {
                ui.label(
                    RichText::new(title)
                        .font(semibold(text::BODY))
                        .color(ON_SURFACE),
                );
            }
            ui.add(
                egui::Label::new(
                    RichText::new(words)
                        .font(regular(text::BODY))
                        .color(ON_SURFACE_VARIANT),
                )
                .wrap(),
            );
        });
    });
}

/// The PIN, a cell for each digit, centred. A screen reader hears it as one.
fn cells(ui: &mut Ui, pin: &str) {
    let digits: Vec<char> = pin.chars().collect();
    let count = digits.len() as f32;
    let room = ui.available_width();
    let gaps = CELL_GAP * (count - 1.0);
    let wanted = if short_window(ui.ctx()) {
        CELL.x * SHORT
    } else {
        CELL.x
    };
    // A long PIN gets narrower cells before it leaves the column.
    let width = wanted.min((room - gaps) / count);
    let scale = width / CELL.x;
    let size = vec2(width, CELL.y * scale);
    let (row, response) = ui.allocate_exact_size(vec2(room, size.y), Sense::hover());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, pin));
    let left = row.center().x - (width * count + gaps) / 2.0;
    let mut out = Vec::new();
    for (n, digit) in digits.iter().enumerate() {
        let cell = Rect::from_min_size(pos2(left + n as f32 * (width + CELL_GAP), row.top()), size);
        glass::control(&mut out, ui.ctx(), cell, t::RADIUS_CONTROL * scale);
        // Subtle ruby baseline bar under each digit for crisp 3 m pairing legibility.
        let bar_w = (width * 0.42).max(16.0);
        let bar = Rect::from_center_size(
            pos2(cell.center().x, cell.bottom() - 9.0 * scale),
            vec2(bar_w, 2.5),
        );
        out.push(Shape::rect_filled(
            bar,
            1.25,
            if high_contrast() {
                crate::theme::obsidian_ruby::HC_RUBY_TEXT
            } else {
                *MOON
            },
        ));
        // Each digit in the middle of its own cell: the PIN reads in tabular figures.
        let galley =
            ui.painter()
                .layout_no_wrap(digit.to_string(), semibold(DIGIT * scale), *ON_SURFACE);
        out.push(Shape::galley(
            cell.center() - galley.size() / 2.0 - vec2(0.0, 2.0 * scale),
            galley,
            *ON_SURFACE,
        ));
    }
    ui.painter().extend(out);
}

/// A spinner and what is waited for, centred as one.
fn waiting_line(ui: &mut Ui, words: &str) {
    let font = regular(text::BODY);
    let words_w = ui
        .painter()
        .layout_no_wrap(words.to_owned(), font.clone(), *ON_SURFACE_VARIANT)
        .size()
        .x;
    let room = ui.available_width();
    let lead = ((room - 2.0 * SPINNER_R - space::S - words_w) / 2.0).max(0.0);
    ui.allocate_ui_with_layout(
        vec2(room, 2.0 * SPINNER_R + 4.0),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.spacing_mut().item_spacing.x = space::S;
            ui.add_space(lead);
            spinner(ui, SPINNER_R);
            ui.add(egui::Label::new(RichText::new(words).font(font).color(ON_SURFACE)).wrap());
        },
    );
}

/// The panel while the PC is waited for: its PIN, where to type it, and Cancel, which it returns.
/// A pairing with no PIN to show (a one-time PIN was typed here) waits with its name alone.
pub(super) fn waiting(ui: &mut Ui, name: &str, pin: &str, guide: bool, first: bool) -> Response {
    fit_width(ui, WIDTH);
    let (large, small) = gaps(ui);
    body(ui, 1, first, |ui| {
        if pin.is_empty() {
            mark(ui, |out, ctx, well| {
                display_well(out, ctx, well, *ACCENT_TEXT)
            });
        }
        heading(ui, &trf("Pair with {}", &[&name]));
        if !pin.is_empty() {
            ui.add_space(large);
            cells(ui, pin);
            ui.add_space(large);
            let where_to_pair = if guide {
                tr("On the PC, open the streaming app’s console and select Devices.")
            } else {
                tr("On the PC, open the streaming app and look for the pairing request.")
            };
            step(ui, Icon::Monitor, None, where_to_pair);
            ui.add_space(small);
            step(
                ui,
                Icon::Key,
                None,
                tr("Choose this device and enter the PIN above."),
            );
            ui.add_space(small);
            ui.separator();
        }
        ui.add_space(small);
        waiting_line(ui, tr("Waiting for the PC…"));
    });
    let wide = if ui.available_width() < 320.0 {
        ui.available_width()
    } else {
        (ui.available_width() - BUTTON_GAP) / 2.0
    };
    ui.vertical_centered(|ui| {
        button_at_least(
            ui,
            Some(Id::unique("pairing-cancel")),
            None,
            tr("Cancel"),
            None,
            Tone::Quiet,
            BUTTON,
            wide,
        )
    })
    .inner
}

/// Allow two translated button labels to share a row only when both fit.
fn stacked(ui: &Ui, primary: &str, secondary: &str) -> bool {
    let label = |words| chrome::measure(ui, words, semibold(BUTTON.font));
    let wide = label(primary).max(label(secondary)) + BUTTON.pad * 2.0;
    2.0 * wide + BUTTON_GAP > ui.available_width()
}

fn buttons(
    ui: &mut Ui,
    primary: &str,
    secondary: &str,
    stack: bool,
    enabled: bool,
) -> (Response, Response) {
    let wide = if stack {
        ui.available_width()
    } else {
        (ui.available_width() - BUTTON_GAP) / 2.0
    };
    let layout = if stack {
        Layout::top_down(Align::Center)
    } else {
        Layout::right_to_left(Align::Center)
    };
    ui.allocate_ui_with_layout(vec2(ui.available_width(), BUTTON.height), layout, |ui| {
        ui.spacing_mut().item_spacing = Vec2::splat(BUTTON_GAP);
        let main = ui.add_enabled(enabled, |ui: &mut Ui| {
            button_at_least(ui, None, None, primary, None, Tone::Primary, BUTTON, wide)
        });
        let other = button_at_least(ui, None, None, secondary, None, Tone::Quiet, BUTTON, wide);
        (main, other)
    })
    .inner
}

pub(super) fn help(ui: &mut Ui, first: bool) -> (Response, Option<Response>) {
    fit_width(ui, WIDTH);
    let (done, guide) = (tr("Got it"), tr("Pairing guide"));
    let stack = crate::device::HAS_BROWSER && stacked(ui, done, guide);
    body(ui, if stack { 2 } else { 1 }, first, |ui| {
        heading(ui, tr("Connect to your PC"));
        for ((title, words), icon) in
            PAIRING_STEPS
                .into_iter()
                .zip([Icon::Monitor, Icon::Key, Icon::Gamepad])
        {
            ui.add_space(gaps(ui).0);
            step(ui, icon, Some(tr(title)), tr(words));
        }
    });
    if crate::device::HAS_BROWSER {
        let (done, guide) = buttons(ui, done, guide, stack, true);
        (done, Some(guide))
    } else {
        (
            button_at_least(
                ui,
                None,
                None,
                done,
                None,
                Tone::Primary,
                BUTTON,
                ui.available_width(),
            ),
            None,
        )
    }
}

/// Show the complete reason supplied by the pairing policy, including its recovery step.
pub(super) fn failed(
    ui: &mut Ui,
    name: &str,
    why: &str,
    first: bool,
    can_retry: bool,
) -> (Response, Response) {
    fit_width(ui, WIDTH);
    let (retry, close) = (tr("Try again"), tr("Close"));
    let stack = stacked(ui, retry, close);
    let (_, small) = gaps(ui);
    body(ui, if stack { 2 } else { 1 }, first, |ui| {
        mark(ui, |out, ctx, well| {
            well_under(out, ctx, well);
            alert(out, well, *ERROR);
        });
        heading(ui, &trf("Pairing with {} failed", &[&name]));
        ui.add_space(small);
        ui.vertical_centered(|ui| ui.label(RichText::new(why).color(ERROR)));
    });
    buttons(ui, retry, close, stack, can_retry)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_alert_is_one_ink_inside_its_well() {
        let well = Rect::from_min_size(pos2(10.0, 10.0), Vec2::splat(WELL));
        let ink = Color32::from_rgb(9, 8, 7);
        let mut out = Vec::new();
        alert(&mut out, well, ink);
        for shape in &out {
            assert!(
                well.shrink(8.0).contains_rect(shape.visual_bounding_rect()),
                "{shape:?}"
            );
            let one_ink = match shape {
                Shape::Circle(c) => {
                    (c.fill == ink) != (c.stroke.color == ink && c.fill == Color32::TRANSPARENT)
                }
                Shape::LineSegment { stroke, .. } => stroke.color == ink,
                _ => false,
            };
            assert!(one_ink, "{shape:?}");
        }
    }
}
