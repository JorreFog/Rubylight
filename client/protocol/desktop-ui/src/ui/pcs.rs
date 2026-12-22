//! The PCs page: a large card per PC, with a small screen on a stand, one line of state and one
//! action. The screen, the word and the action all say the same thing.

use super::design_tokens as t;
use super::first_run::first_run_of;
use super::*;
use super::{glass, spring};
use egui::Shape;
use nightjar_policy::away::{Advice, Readiness};
use nightjar_policy::internet_path::InternetPath;

mod glyph;
pub(super) use glyph::{display_well, well_under};

const PC_CARD_H: f32 = 216.0;
const PC_CARD_PAD: f32 = 22.0;
const SCREEN_W: f32 = 132.0;
const ACTION_H: f32 = 48.0;
const HOVER_RISE: f32 = 2.0;
/// Where the PCs' cards start below the page's title.
const TITLE_GAP: f32 = 18.0;
/// Centre of the icon and label in a PC-generated cover, measured from its top.
const APP_ART_Y: f32 = 0.41;
/// What is left out at each side of such a cover: at its very edge the far side is mixed in.
const APP_ART_SIDE: f32 = 0.015;
/// An asleep PC's dark screen, what the stage shows through it.
const FACE_OFF: Color32 = Color32::from_rgba_premultiplied(26, 27, 31, 56);
const MORE_DOTS_R: f32 = 1.9;
const MORE_DOTS_APART: f32 = 6.0;

/// A manual retry remains associated with the selected PC through discovery and
/// reordering. A manually entered address may learn its unique ID on first contact.
pub(super) struct Recheck {
    id: u64,
    uid: String,
    result: Option<(Reach, f64)>,
}

impl Launcher {
    /// Called only when the desktop has actually scheduled an offline retry.
    /// A fast refusal can arrive before any frame has drawn Checking….
    pub fn pc_recheck_started(&mut self, id: u64, uid: &str) {
        self.pc_rechecks.retain(|check| check.id != id);
        self.pc_rechecks.push(Recheck {
            id,
            uid: uid.to_owned(),
            result: None,
        });
    }

    pub(super) fn update_pc_rechecks(&mut self, ctx: &egui::Context, hosts: &Hosts) {
        if self.pc_rechecks.is_empty() {
            return;
        }
        let now = ctx.input(|i| i.time);
        self.pc_rechecks.retain_mut(|check| {
            let Some(host) = hosts.get(check.id) else {
                return false;
            };
            if !check.uid.is_empty() && check.uid != host.record.unique_id {
                return false;
            }
            if host.checking || host.reach == Reach::Unknown {
                return check.result.is_none();
            }
            let (answer, until) = *check.result.get_or_insert_with(|| {
                check.uid.clone_from(&host.record.unique_id);
                (host.reach, now + 5.0)
            });
            if host.reach != answer || now >= until {
                return false;
            }
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(until - now));
            true
        });
    }

    pub(super) fn draw_pc_recheck(&self, ctx: &egui::Context, hosts: &Hosts) {
        let latest = self
            .pc_rechecks
            .iter()
            .filter_map(|c| c.result.map(|(answer, until)| (c.id, answer, until)))
            .max_by(|a, b| a.2.total_cmp(&b.2));
        if let Some((id, answer, _)) = latest
            && let Some(host) = hosts.get(id)
        {
            let name = short_device_name(host.display_name());
            let message = if answer == Reach::Offline {
                trf("{} is still offline.", &[&name])
            } else {
                trf("{} is online.", &[&name])
            };
            Self::paint_toast(ctx, &message);
        }
    }

    pub(super) fn pc_status<'a>(&self, id: u64, line: &'a PcLine) -> &'a str {
        if matches!(line, PcLine::Offline)
            && self
                .pc_rechecks
                .iter()
                .any(|c| c.id == id && c.result.is_some())
        {
            tr("Still offline")
        } else {
            line.words()
        }
    }
}

/// The one thing a PC's card offers. Selecting the card itself does what it always did
/// ([`host_clicked`]), so a quick resume or a look at an asleep PC's covers stays a click away.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub(super) enum PcAction {
    Resume(i32),
    Open,
    Wake,
    TryAgain,
    Pair,
}

impl Launcher {
    pub(super) fn pc_action(&self, host: &Host) -> PcAction {
        match (host.reach, host.paired()) {
            (Reach::Offline, _) if self.can_wake(host) => PcAction::Wake,
            (Reach::Offline, _) => PcAction::TryAgain,
            (Reach::Unknown, false) => PcAction::TryAgain,
            (Reach::Online, false) => PcAction::Pair,
            (_, true) => running_entry(host).map_or(PcAction::Open, |app| PcAction::Resume(app.id)),
        }
    }
}

impl PcAction {
    pub(super) fn checking(self, host: &Host) -> bool {
        self == Self::TryAgain && host.checking
    }

    pub(super) fn words(self) -> &'static str {
        match self {
            Self::Resume(_) => tr("Resume"),
            Self::Open => tr("Open"),
            Self::Wake => tr("Wake up"),
            Self::TryAgain => tr("Try again"),
            Self::Pair => tr("Pair"),
        }
    }

    pub(super) fn icon(self) -> Option<Icon> {
        match self {
            Self::Resume(_) => Some(Icon::Play),
            Self::Open => Some(Icon::Grid),
            Self::Wake => Some(Icon::Power),
            Self::TryAgain => Some(Icon::Refresh),
            Self::Pair => None,
        }
    }

    pub(super) fn command(self, id: u64) -> Command {
        match self {
            Self::Resume(app) => Command::Launch {
                host: id,
                app,
                resume: true,
            },
            Self::Open => Command::OpenApps(id),
            Self::Wake => Command::Wake(id),
            Self::TryAgain => Command::Refresh(id),
            Self::Pair => Command::Pair(id),
        }
    }
}

/// The line under a PC's name.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) enum PcLine {
    Running(String),
    Online,
    /// Online through the internet rather than the local network: the words name the path.
    Away(String),
    Offline,
    NotPaired,
    Checking,
}

pub(super) fn pc_line_of(host: &Host) -> PcLine {
    match (host.reach, host.paired()) {
        (Reach::Offline, _) if host.checking => PcLine::Checking,
        (Reach::Offline, _) => PcLine::Offline,
        (Reach::Unknown, _) => PcLine::Checking,
        (Reach::Online, false) => PcLine::NotPaired,
        (Reach::Online, true) => match host.running_app() {
            Some(_) => PcLine::Running(at_sentence_start(&running_name(host))),
            None => match host.path() {
                Some(path) if path != InternetPath::Lan => {
                    PcLine::Away(trf("Online · {}", &[&tr(path_words(path))]))
                }
                _ => PcLine::Online,
            },
        },
    }
}

/// What to do about a PC that cannot be reached from the network this device is on.
fn away_advice_words(advice: Advice) -> &'static str {
    match advice {
        Advice::SetUpAtHome => tr(
            "This device isn’t on this PC’s network, and the PC isn’t set up for playing away from home yet. Once you’re home, open Play away from home for this PC in Nightjar.",
        ),
        Advice::CheckVpn => tr(
            "This device isn’t on this PC’s network. If you use a VPN such as Tailscale, turn it on here and check that it’s running on the PC.",
        ),
        Advice::TurnOnHere => tr(
            "This device isn’t on this PC’s network. Turn on Play over the internet in Nightjar’s settings to reach it from here.",
        ),
        Advice::PcSilent => tr(
            "The PC didn’t answer over the internet. It may be off, asleep or without internet. Wake it or have it turned on, then check again.",
        ),
        Advice::NetworkBlocks => tr(
            "No direct connection to the PC is possible from this network. Try another network or a phone’s hotspot, or use a VPN such as Tailscale.",
        ),
    }
}

/// Whether a PC is set up for playing away from home, and the step that is left if not.
pub(super) fn away_readiness_words(readiness: Readiness) -> &'static str {
    match readiness {
        Readiness::Ready => tr(
            "Ready to play away from home: Nightjar reaches this PC over the internet by itself while the PC is on. Try it once from another network before you need it.",
        ),
        Readiness::TurnOnHere => tr(
            "This PC can be reached over the internet, but that’s off on this device. Turn on Play over the internet in Nightjar’s settings.",
        ),
        Readiness::TurnOnPc => tr(
            "One step is left on the PC: turn on Play over the internet in its web UI, under All settings › Network, and restart its streaming app. Then open Nightjar once at home.",
        ),
        Readiness::ConnectAtHome => tr(
            "Almost ready: open Nightjar once on your home network while the PC is on. After that, this device can reach the PC from other networks.",
        ),
        Readiness::NotOffered => tr(
            "This PC’s streaming app doesn’t offer Play over the internet. To play away from home, use a VPN such as Tailscale on the PC and on this device.",
        ),
        Readiness::AddressChosen => tr(
            "Not ready yet: Nightjar only tries the address you chose for this PC, and that one works only at home. Set Connection address to Automatic.",
        ),
    }
}

/// PC cards and menus give a next step. The worker's exact error belongs in View details.
pub(super) fn offline_guidance(host: &Host) -> Option<&'static str> {
    (host.reach == Reach::Offline && !host.checking).then(|| {
        if host.paired() {
            host.away_advice.map_or(
                tr("Check that the PC is awake, connected and running its streaming app."),
                away_advice_words,
            )
        } else {
            tr("Check the PC’s address and make sure its streaming app is running.")
        }
    })
}

/// Selecting the body of a paired PC still opens its saved library during a check.
pub(super) fn card_checking(host: &Host) -> bool {
    !host.paired() && host.reach != Reach::Online && host.checking
}

/// The words for a path to a PC (`nightjar_core::internet`), to translate where shown.
pub(super) fn path_words(path: InternetPath) -> &'static str {
    match path {
        InternetPath::Lan => en("Local network"),
        InternetPath::Ipv6 => en("Internet (IPv6)"),
        InternetPath::MappedIpv4 => en("Internet (forwarded port)"),
        InternetPath::Punched => en("Internet (direct path)"),
    }
}

impl PcLine {
    pub(super) fn words(&self) -> &str {
        match self {
            Self::Running(game) => game,
            Self::Away(words) => words,
            Self::Online => tr("Online"),
            Self::Offline => tr("Offline"),
            Self::NotPaired => tr("Not paired"),
            Self::Checking => tr("Checking…"),
        }
    }
}

/// Fit an entire poster or landscape image on the PC screen.
fn fitted_cover(art: Vec2, face: Rect) -> Rect {
    let scale = (face.width() / art.x).min(face.height() / art.y);
    Rect::from_center_size(face.center(), art * scale)
}

/// Fit the icon and up to two lines of text into a square in the middle. Extend only
/// the plain edges of the background to fill the rest of the monitor or Home banner.
fn app_face(art: Vec2, face: Rect) -> [(Rect, Rect); 3] {
    let width = face.height().min(0.82 * face.width());
    let middle = Rect::from_center_size(face.center(), vec2(width, face.height()));
    let whole = cover_uv(art, middle.size());
    let mut uv = Rect::from_center_size(whole.center(), whole.size() * (1.0 - 2.0 * APP_ART_SIDE));
    let top = (APP_ART_Y - uv.height() / 2.0).clamp(0.0, 1.0 - uv.height());
    uv = uv.translate(vec2(0.0, top - uv.top()));
    let x = face.center().x;
    let edge = |u: f32| Rect::from_min_max(pos2(u, uv.top()), pos2(u, uv.bottom()));
    [
        (
            Rect::from_min_max(face.min, pos2(x, face.bottom())),
            edge(uv.left()),
        ),
        (
            Rect::from_min_max(pos2(x, face.top()), face.max),
            edge(uv.right()),
        ),
        (middle, uv),
    ]
}

pub(super) fn paint_app_cover(
    out: &mut Vec<Shape>,
    ctx: &egui::Context,
    face: Rect,
    r: f32,
    texture: &egui::TextureHandle,
    tint: Color32,
) {
    let [left, right, middle] = app_face(texture.size_vec2(), face);
    for ((part, uv), radius) in [(left, r), (right, r), (middle, 0.0)] {
        glass::image(out, ctx, part, radius, texture.id(), uv, tint);
    }
}

/// Keeps a point inside a rounded rect: the nearest point of it, for a point outside.
fn into_rounded(rect: Rect, r: f32, p: Pos2) -> Pos2 {
    let inner = rect.shrink(r);
    let nearest = pos2(
        p.x.clamp(inner.left(), inner.right()),
        p.y.clamp(inner.top(), inner.bottom()),
    );
    let away = p - nearest;
    if away.length() <= r {
        p
    } else {
        nearest + away.normalized() * r
    }
}

/// The game a PC's card shows on its screen, as Android's PC tile does: the one it runs, else the
/// last this device played there. None for a PC that is away or not paired. The id its cover is
/// kept under: a library game is found again by its install id, which outlasts a changed app id.
pub(super) fn card_game(host: &Host, recents: &[crate::config::Recent]) -> Option<i32> {
    if host.reach == Reach::Offline || !host.paired() {
        return None;
    }
    if let Some(app) = host.running_app() {
        return Some(app);
    }
    let unique = host.record.unique_id.as_str();
    let last = recents
        .iter()
        .filter(|r| !unique.is_empty() && r.host == unique)
        .max_by_key(|r| r.at)?;
    let listed = host
        .library()
        .and_then(|l| {
            l.games
                .iter()
                .find(|g| !last.install_id.is_empty() && g.install_id == last.install_id)
        })
        .map(|g| g.app_id as i32);
    Some(listed.unwrap_or(last.app_id as i32))
}

/// A small screen on a stand, in the state of its PC, showing `game`'s cover once it is here
/// ([`card_game`]). `face` is the screen's rect; the stand hangs below it.
fn monitor(
    ui: &Ui,
    out: &mut Vec<Shape>,
    host: &Host,
    game: Option<i32>,
    face: Rect,
    reveal_id: Id,
) {
    use nightjar_policy::tile::{tile_pair, title_hash};
    let ctx = ui.ctx();
    let w = face.width();
    let r = (w * 0.075).max(5.0);
    let offline = host.reach == Reach::Offline;
    let flat = high_contrast();

    let art = game
        .filter(|_| !offline && host.paired())
        .and_then(|app| host.art.get(&app))
        .and_then(|art| match art {
            Art::Ready(texture) => Some(texture),
            Art::Loading | Art::Missing | Art::Dropped => None,
        });
    if let Some(texture) = art {
        crate::hosts::cover_used(ctx, texture);
    }
    let name = host.display_name();
    if offline {
        glass::solid(out, ctx, face, r, if flat { *SURFACE } else { FACE_OFF });
    } else {
        let (top, bottom) = tile_colors(tile_pair(title_hash(name)));
        let fill = glass::gradient(face, 165.0, &[(0.0, top), (1.0, bottom)]);
        glass::shaded(out, ctx, face, r, &[], &fill);
        // The disc of a no-art tile, cut by the screen's round edge. Under art it never shows.
        if art.is_none() {
            let radius = 0.35 * w;
            let center = pos2(
                face.left() + 0.42 * w + radius,
                face.top() + 0.2 * face.height() + radius,
            );
            let edge: Vec<Pos2> = (0..96)
                .map(|i| {
                    let a = i as f32 / 96.0 * std::f32::consts::TAU;
                    into_rounded(face, r, center + radius * vec2(a.cos(), a.sin()))
                })
                .collect();
            out.push(Shape::convex_polygon(
                edge,
                Color32::WHITE.gamma_multiply(t::TILE_DISC_ALPHA),
                Stroke::NONE,
            ));
        }
    }
    if let Some(texture) = art {
        let seconds = if ui.style().animation_time > 0.0 {
            t::MOTION_COVER_IN_MS as f32 / 1000.0
        } else {
            0.0
        };
        let reveal = ctx.animate_bool_with_time(reveal_id, true, seconds);
        let tint = Color32::WHITE.gamma_multiply(reveal);
        let size = texture.size_vec2();
        if crate::ambient::is_app_cover(ctx, texture) {
            paint_app_cover(out, ctx, face, r, texture, tint);
        } else {
            // The cover worker already supplies the blurred colours for the sides.
            if !flat && let Some(back) = game.and_then(|app| host.ambient.get(&app)) {
                glass::image(
                    out,
                    ctx,
                    face,
                    r,
                    back.id(),
                    cover_uv(back.size_vec2(), face.size()),
                    tint,
                );
            }
            let poster = fitted_cover(size, face);
            let inset = (face.size() - poster.size()).max_elem() * 0.5;
            glass::image(
                out,
                ctx,
                poster,
                (r - inset).max(0.0),
                texture.id(),
                Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)),
                tint,
            );
        }
    } else {
        ctx.animate_bool_with_time(reveal_id, false, 0.0);
    }
    let glyph = if offline {
        Some((Icon::Moon, *ON_SURFACE_VARIANT))
    } else if !host.paired() {
        Some((Icon::Lock, Color32::WHITE))
    } else {
        None
    };
    if let Some((icon, ink)) = glyph {
        out.extend(icons::shapes(
            icon,
            Rect::from_center_size(face.center(), Vec2::splat((0.3 * w).round())),
            ink,
        ));
    }
    if flat {
        glass::rim(out, ctx, face, r, 1.5, &|_| t::HC_COLOR_RIM);
    } else {
        let rim = if offline {
            shade::TINT_CONTROL_RIM_BOTTOM.get()
        } else {
            Color32::WHITE.gamma_multiply(0.2)
        };
        glass::rim(out, ctx, face, r, 1.0, &|_| rim);
    }
    // The stand.
    let neck = Rect::from_min_size(
        pos2(face.center().x - 0.05 * w, face.bottom()),
        vec2(0.1 * w, 0.07 * w),
    );
    out.push(Shape::rect_filled(
        neck,
        CornerRadius::ZERO,
        shade::TINT_TRACK_FILL.get(),
    ));
    let base = Rect::from_min_size(
        pos2(face.center().x - 0.15 * w, neck.bottom()),
        vec2(0.3 * w, (0.028 * w).max(2.0)),
    );
    out.push(Shape::rect_filled(
        base,
        CornerRadius::same(2),
        ON_SURFACE_VARIANT.gamma_multiply(0.5),
    ));
}

/// A word and its icon in a capsule's middle.
fn action_words(
    ui: &Ui,
    out: &mut Vec<Shape>,
    rect: Rect,
    icon: Option<Icon>,
    words: &str,
    ink: Color32,
) {
    const ICON: f32 = 18.0;
    const GAP: f32 = 8.0;
    let room = rect.width() - 2.0 * space::M - icon.map_or(0.0, |_| ICON + GAP);
    let mut job = egui::text::LayoutJob::simple_singleline(
        words.to_owned(),
        semibold(t::TYPE_BODY_SIZE),
        ink,
    );
    job.wrap = egui::text::TextWrapping::truncate_at_width(room);
    let galley = ui.painter().layout_job(job);
    let total = icon.map_or(0.0, |_| ICON + GAP) + galley.size().x;
    let mut x = rect.center().x - total / 2.0;
    if let Some(icon) = icon {
        out.extend(icons::shapes(
            icon,
            Rect::from_min_size(pos2(x, rect.center().y - ICON / 2.0), Vec2::splat(ICON)),
            ink,
        ));
        x += ICON + GAP;
    }
    out.push(Shape::galley(
        pos2(x, rect.center().y - galley.size().y / 2.0),
        galley,
        ink,
    ));
}

/// How wide a PC's action is: Resume is solid and roomier, Pair has no icon.
pub(super) fn action_width(ui: &Ui, action: PcAction, most: f32) -> f32 {
    let words = ui
        .painter()
        .layout_no_wrap(
            action.words().to_owned(),
            semibold(t::TYPE_BODY_SIZE),
            Color32::WHITE,
        )
        .size()
        .x;
    let wanted = match action {
        PcAction::Resume(_) => 24.0 + 18.0 + 8.0 + words + 24.0,
        PcAction::Pair => 20.0 + words + 20.0,
        _ => 20.0 + 18.0 + 8.0 + words + 20.0,
    };
    wanted.min(most)
}

/// A PC's action. Its halo paints after the page so the next card never cuts it.
pub(super) fn action_button(
    ui: &mut Ui,
    rect: Rect,
    id: Id,
    action: PcAction,
    said: &str,
    checking: bool,
) -> Response {
    let sense = if checking {
        Sense::focusable_noninteractive()
    } else {
        Sense::click()
    };
    let response = ui.interact(rect, id, sense);
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled() && !checking, said)
    });
    let ctx = ui.ctx().clone();
    let feel = glass::feel(&ctx, &response, t::FOCUS_SCALE_CONTROL, 1.0);
    let shown = glass::scaled_rect(rect, feel.scale);
    let r = t::RADIUS_CONTROL;
    let solid = matches!(action, PcAction::Resume(_));
    let mut out = Vec::new();
    if solid {
        glass::play(&mut out, &ctx, shown, r);
    } else {
        glass::control(&mut out, &ctx, shown, r);
    }
    if !checking {
        paint_lift(&mut out, &ctx, shown, r, feel.lift);
    }
    let ink = match action {
        PcAction::Resume(_) => glass::on_play(),
        // The one PC action in ruby text accent, on a smoked surface: never a second filled Play CTA.
        PcAction::Pair => *ACCENT_TEXT,
        _ if checking => *ON_SURFACE_VARIANT,
        _ => *ON_SURFACE,
    };
    action_words(ui, &mut out, shown, action.icon(), action.words(), ink);
    ui.painter().extend(out);
    if let Some(bounds) = focus_bounds(&ctx, shown, &response) {
        let mut ring = Vec::new();
        glass::focus(&mut ring, &ctx, bounds, r, solid);
        glass::defer_focused(ui, ring);
    }
    response
}

/// Actionable one-click host update pill on a PC card when the host advertises `Feature::HostUpdate`
/// and an available update: soft ruby tint + rim, download icon, crisp focus ring, and 48 px height.
fn update_host_button(ui: &mut Ui, rect: Rect, id: Id, words: &str, said: &str) -> Response {
    let mut response = ui.interact(rect, id, Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), said));
    let ctx = ui.ctx().clone();
    let feel = glass::feel(&ctx, &response, t::FOCUS_SCALE_CONTROL, 1.0);
    let shown = glass::scaled_rect(rect, feel.scale);
    let r = shown.height() / 2.0;
    let high = high_contrast();
    let mut out = Vec::new();
    let fill = *crate::theme::MOON_CONTAINER;
    glass::solid(&mut out, &ctx, shown, r, fill);
    paint_lift(&mut out, &ctx, shown, r, feel.lift);
    let rim_color = if high {
        t::HC_COLOR_RIM
    } else {
        *crate::theme::MOON
    };
    let rim_w = if high { 2.0 } else { 1.0 };
    glass::rim(&mut out, &ctx, shown, r, rim_w, &|_| rim_color);
    let ink = *crate::theme::ON_MOON_CONTAINER;
    action_words(ui, &mut out, shown, Some(Icon::Download), words, ink);
    ui.painter().extend(out);
    if let Some(bounds) = focus_bounds(&ctx, shown, &response) {
        let mut ring = Vec::new();
        glass::focus(&mut ring, &ctx, bounds, r, false);
        glass::defer_focused(ui, ring);
    }
    response = response.on_hover_text(said);
    response
}

fn update_pill_width(ui: &Ui, words: &str, most: f32) -> f32 {
    let text_w = ui
        .painter()
        .layout_no_wrap(
            words.to_owned(),
            semibold(t::TYPE_BODY_SIZE),
            Color32::WHITE,
        )
        .size()
        .x;
    // Match `action_words` horizontal budget (`2 * space::M` + 18 px icon + 8 px gap + rounding slack).
    (2.0 * space::M + 18.0 + 8.0 + text_w + 4.0).min(most)
}

/// The More button at a card's end.
fn more_button(ui: &mut Ui, rect: Rect, id: Id, said: &str) -> Response {
    let response = ui
        .interact(rect, id, Sense::click())
        .on_hover_text(tr("Options"));
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), said));
    let ctx = ui.ctx().clone();
    let feel = glass::feel(&ctx, &response, t::FOCUS_SCALE_CONTROL, 1.0);
    let shown = glass::scaled_rect(rect, feel.scale);
    let r = t::RADIUS_CONTROL;
    let mut out = Vec::new();
    glass::control(&mut out, &ctx, shown, r);
    paint_lift(&mut out, &ctx, shown, r, feel.lift);
    for step in [-1.0, 0.0, 1.0] {
        out.push(Shape::circle_filled(
            shown.center() + vec2(step * MORE_DOTS_APART, 0.0),
            MORE_DOTS_R,
            *ON_SURFACE,
        ));
    }
    ui.painter().extend(out);
    if let Some(bounds) = focus_bounds(&ctx, shown, &response) {
        let mut ring = Vec::new();
        glass::focus(&mut ring, &ctx, bounds, r, false);
        glass::defer_focused(ui, ring);
    }
    response
}

/// The dot or lock and its status, sometimes with the PC's address. True when the line was cut.
pub(super) fn status_words(
    ui: &Ui,
    out: &mut Vec<Shape>,
    at: Pos2,
    room: f32,
    line: &PcLine,
    words: &str,
) -> bool {
    const FONT: f32 = 15.0;
    let ink: Color32 = match line {
        PcLine::Running(_) | PcLine::Online | PcLine::Away(_) => *ON_SURFACE,
        PcLine::Offline | PcLine::NotPaired | PcLine::Checking => *ON_SURFACE_VARIANT,
    };
    let lead = match line {
        PcLine::NotPaired => {
            out.extend(icons::shapes(
                Icon::Lock,
                Rect::from_center_size(pos2(at.x + 7.5, at.y), Vec2::splat(15.0)),
                ink,
            ));
            15.0
        }
        PcLine::Running(_) | PcLine::Online | PcLine::Away(_) => {
            let dot = pos2(at.x + 4.5, at.y);

            out.push(Shape::circle_filled(dot, 4.5, *OK));
            9.0
        }
        PcLine::Offline | PcLine::Checking => {
            out.push(Shape::circle_filled(
                pos2(at.x + 4.5, at.y),
                4.5,
                shade::COLOR_OFFLINE.get(),
            ));
            9.0
        }
    };
    let mut job = egui::text::LayoutJob::simple_singleline(words.to_owned(), regular(FONT), ink);
    job.wrap = egui::text::TextWrapping::truncate_at_width(room - lead - 8.0);
    let galley = ui.painter().layout_job(job);
    let cut = galley.elided;
    out.push(Shape::galley(
        pos2(at.x + lead + 8.0, at.y - galley.size().y / 2.0),
        galley,
        ink,
    ));
    cut
}

impl Launcher {
    pub(super) fn hosts(&mut self, ui: &mut Ui, view: &View<'_>, commands: &mut Vec<Command>) {
        if let Some(state) = first_run_of(view.hosts) {
            self.first_run(ui, view, state, commands);
            return;
        }
        if self.found_shown
            && self.restore_key.is_none()
            && self
                .focused_key
                .as_deref()
                .is_some_and(|key| key.starts_with("host:"))
        {
            self.restore_key.clone_from(&self.focused_key);
        }
        self.found_shown = false;
        if ui.ctx().content_rect().height() >= 540.0 {
            ui.horizontal(|ui| {
                ui.set_min_height(44.0);
                ui.label(
                    RichText::new(tr("PCs"))
                        .font(bold(text::LARGE_TITLE))
                        .color(ON_SURFACE),
                );
            });
            ui.add_space(TITLE_GAP - ui.spacing().item_spacing.y);
        }
        let (columns, width) = card_grid_on(ui, CARD_GAP);
        for (row, chunk) in view.hosts.list.chunks(columns).enumerate() {
            let (band, _) =
                ui.allocate_exact_size(vec2(ui.available_width(), PC_CARD_H), Sense::hover());
            // iPhone Duo held sideways: a card at each side of the fold, none across it.
            let halves = (columns == 2)
                .then(|| super::safe_area::duo_columns(ui.ctx(), band.left(), band.right()))
                .flatten();
            for (i, host) in chunk.iter().enumerate() {
                let slot = match halves {
                    Some(halves) => Rect::from_x_y_ranges(halves[i], band.y_range()),
                    None => Rect::from_min_size(
                        band.min + vec2(i as f32 * (width + CARD_GAP), 0.0),
                        vec2(width, PC_CARD_H),
                    ),
                };
                self.pc_card(ui, view, host, slot, row == 0 && i == 0, commands);
            }
            ui.add_space(CARD_GAP - ui.spacing().item_spacing.y);
        }
        if let [host] = view.hosts.list.as_slice()
            && host.reach == Reach::Offline
            && !host.paired()
        {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = space::S;
                let advice =
                    tr("Check the PC’s address and make sure its streaming app is running.");
                ui.label(RichText::new(advice).color(ON_SURFACE));
                let details = link_button(ui, "View details");
                self.focus_item(&details, "pc-details", false);
                if clicked_for(&details, (host.id, &host.record.unique_id)) {
                    self.open(Screen::HostDetails(host.id));
                }
            });
        }
        // A short list may not be all of them: say whether the search goes on (or offer it again
        // when it could not start) and where help is.
        if view.hosts.list.len() <= columns {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = space::S;
                let words = if view.hosts.discovering {
                    tr("Looking for other PCs on this network")
                } else {
                    tr("Can’t search this network for PCs")
                };
                ui.label(RichText::new(words).color(ON_SURFACE_VARIANT));
                ui.label(RichText::new("·").color(OUTLINE));
                if !view.hosts.discovering {
                    let again = link_button(ui, "Search again");
                    self.focus_item(&again, "pcs-search-again", false);
                    if again.clicked() {
                        commands.push(Command::SearchAgain);
                    }
                    ui.label(RichText::new("·").color(OUTLINE));
                }
                let help = how_to_connect(ui, commands);
                self.focus_item(&help, "how-to-connect", false);
            });
        }
        ui.add_space(space::L);
    }

    fn pc_card(
        &mut self,
        ui: &mut Ui,
        view: &View<'_>,
        host: &Host,
        slot: Rect,
        first: bool,
        commands: &mut Vec<Command>,
    ) {
        let id = Id::unique(("pc-card", host.id));
        let line = pc_line_of(host);
        let status = self.pc_status(host.id, &line);
        let action = self.pc_action(host);
        let checking = action.checking(host);
        let name = host.display_name();
        let ctx = ui.ctx().clone();
        // Clicking the card itself does what it always did; only its action and More take focus.
        let clickable = !card_checking(host);
        let card = ui.interact(
            slot,
            id,
            if clickable {
                Sense::CLICK
            } else {
                Sense::hover()
            },
        );
        let said = format!("{name}, {status}");
        card.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, clickable, said.clone()));
        // Over its action the card is still pointed at.
        let hovered = card.contains_pointer() && ui.is_enabled();
        let rise = if spring::motion(&ctx) {
            spring::animate(
                &ctx,
                id.with("rise"),
                if hovered { HOVER_RISE } else { 0.0 },
                spring::FOCUS,
            )
        } else {
            0.0
        };
        let rect = slot.translate(vec2(0.0, -rise));
        let r = t::RADIUS_PANEL;
        // The game on its screen: its cover is asked for although no page of it is open.
        let game = card_game(host, &self.recents);
        if let Some(app) = game {
            request_cover_unseen(ui, view, host.id, app as u32, commands);
        }
        let inner = rect.shrink(PC_CARD_PAD);
        // Keep the address and result legible on a handheld. Shrink the monitor
        // before taking space from the text, then omit it on the narrowest cards.
        let monitor_w = (inner.width() - 166.0).clamp(0.0, SCREEN_W);
        let face = Rect::from_min_size(inner.min, vec2(monitor_w, (0.62 * monitor_w).round()));
        let stand = 0.07 * SCREEN_W + (0.028 * SCREEN_W).max(2.0);
        let words_left = if monitor_w >= 48.0 {
            face.right() + 18.0
        } else {
            inner.left()
        };
        let words_room = inner.right() - words_left;
        let name_center = face.top() + ((0.62 * SCREEN_W).round() + stand) / 2.0 - 25.0 + 13.0;
        let line_center = name_center + 13.0 + 4.0 + 10.0;
        let mut name_cut = false;
        let mut line_cut = false;
        if ui.is_rect_visible(slot.expand(40.0)) {
            let mut out = Vec::new();

            glass::group(&mut out, &ctx, rect, r, group_fill());
            lift_shapes(
                &mut out,
                &ctx,
                rect,
                r,
                hovered,
                card.is_pointer_button_down_on(),
            );
            if monitor_w >= 48.0 {
                let dy = ((0.62 * SCREEN_W).round() - face.height()) / 2.0;
                monitor(
                    ui,
                    &mut out,
                    host,
                    game,
                    face.translate(vec2(0., dy)),
                    id.with("art-in"),
                );
            }
            // The name takes two lines before it is cut: the card has room above its action, and
            // two similar names stay apart. The status line moves down by what the second adds.
            let font = bold(t::TYPE_SECTION_SIZE);
            let mut job = egui::text::LayoutJob::simple(
                name.to_owned(),
                font.clone(),
                *ON_SURFACE,
                words_room,
            );
            job.wrap.max_rows = 2;
            let galley = ui.painter().layout_job(job);
            name_cut = galley.elided;
            let one_row = ui
                .painter()
                .layout_no_wrap("A".to_owned(), font, *ON_SURFACE)
                .size()
                .y;
            let extra = (galley.size().y - one_row).max(0.0);
            out.push(Shape::galley(
                pos2(words_left, name_center - one_row / 2.0 - extra / 2.0),
                galley,
                *ON_SURFACE,
            ));
            line_cut = status_words(
                ui,
                &mut out,
                pos2(words_left, line_center + extra / 2.0),
                words_room,
                &line,
                status,
            );
            ui.painter().extend(out);
        }
        // Why an offline PC did not answer, with its next step, where the card has no room for it.
        let why = offline_guidance(host);
        if name_cut || line_cut || why.is_some() {
            let _ = card.clone().on_hover_text(match why {
                Some(why) => format!("{said}\n{why}"),
                None => said.clone(),
            });
        }
        // A running PC's art comes as any cover does; its list comes first when nothing asked yet.
        if host.reach == Reach::Online && host.paired() && host.running_app().is_some() {
            match running_entry(host) {
                Some(app) => request_cover(ui, view, host.id, app.id as u32, &card, commands),
                None if matches!(host.apps, Apps::NotLoaded) => {
                    commands.push(Command::LoadApps(host.id))
                }
                None => {}
            }
        }
        let foot = pos2(inner.left(), inner.bottom() - ACTION_H);
        let more_rect = Rect::from_min_size(
            pos2(inner.right() - ACTION_H, foot.y),
            Vec2::splat(ACTION_H),
        );
        let update_offer = host.update_offer().map(str::to_owned);
        let avail_buttons = (more_rect.left() - 10.0 - foot.x).max(ACTION_H);
        let update_label = update_offer
            .as_deref()
            .map(|ver| trf("Update to {}", &[&ver]));
        let (action_w, update_rect) = if let Some(words) = update_label.as_deref() {
            let act_w = action_width(ui, action, (avail_buttons * 0.45).max(ACTION_H));
            let ux = foot.x + act_w + 8.0;
            let rem = (more_rect.left() - 8.0 - ux).max(0.0);
            let wanted_pill = update_pill_width(ui, words, rem);
            let pill_rect = (rem >= 88.0)
                .then(|| Rect::from_min_size(pos2(ux, foot.y), vec2(wanted_pill, ACTION_H)));
            if pill_rect.is_some() {
                (act_w, pill_rect)
            } else {
                (action_width(ui, action, avail_buttons), None)
            }
        } else {
            (action_width(ui, action, avail_buttons), None)
        };
        let action_rect = Rect::from_min_size(foot, vec2(action_w, ACTION_H));
        let action_id = Id::unique(("pc-action", host.id));
        ui.painter().hline(
            inner.x_range(),
            foot.y - 12.0,
            Stroke::new(1.0, *OUTLINE_VARIANT),
        );
        let action_response = action_button(
            ui,
            action_rect,
            action_id,
            action,
            &format!("{}, {name}, {status}", action.words()),
            checking,
        );
        let update_response = match (
            update_rect,
            update_offer.as_deref(),
            update_label.as_deref(),
        ) {
            (Some(urect), Some(version), Some(words)) => Some(update_host_button(
                ui,
                urect,
                action_id.with("update-host"),
                words,
                &trf("Update the streaming app on {} to {}?", &[&name, &version]),
            )),
            _ => None,
        };
        // The card's options also open from its smaller buttons, as the hint beside them says.
        let mut asked = None;
        // A host update keeps priority in a narrow footer. The menu always has
        // the same scoped route for cards without room for a dedicated shortcut.
        let gear = more_rect.translate(vec2(-ACTION_H - space::S, 0.0));
        if host.paired() && update_rect.unwrap_or(action_rect).right() + space::S <= gear.left() {
            let label = tr("Customize for this PC");
            let settings = ui
                .interact(gear, action_id.with("settings"), Sense::click())
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .on_hover_text(label);
            settings.widget_info(|| {
                egui::WidgetInfo::labeled(egui::Role::Button, true, format!("{label}, {name}"))
            });
            let feel = glass::feel(ui.ctx(), &settings, 1.0, 1.0);
            chrome::hover_lift(ui, gear, design_tokens::RADIUS_CONTROL, feel);
            icons::paint(
                ui.painter(),
                Icon::Gear,
                gear.shrink(14.0),
                *ON_SURFACE_VARIANT,
            );
            focus_ring(ui, gear, &settings, radius::CONTROL);
            let mut whole_settings = settings.clone();
            whole_settings.rect = slot;
            self.focus_item(&whole_settings, &format!("pc-settings:{}", host.id), false);
            asked = menu_request_going(ui, &settings, None, label);
            if clicked_for(&settings, (host.id, &host.record.unique_id)) {
                commands.push(Command::HostSettings(host.id));
            }
        }
        let more = more_button(
            ui,
            more_rect,
            action_id.with("options"),
            &format!("{}, {name}", tr("Options")),
        );
        // Focus on any footer control brings the whole card into view, clear of the chrome.
        let key = format!("host:{}", host.id);
        let mut whole = action_response.clone();
        whole.rect = slot;
        self.focus_item(&whole, &key, first);
        let update_key = format!("update:{}", host.id);
        if let Some(ref update_btn) = update_response {
            let mut whole_update = update_btn.clone();
            whole_update.rect = slot;
            self.focus_item(&whole_update, &update_key, false);
        }
        let mut whole_more = more.clone();
        whole_more.rect = slot;
        self.focus_item(&whole_more, &format!("options:{}", host.id), false);
        if let Some(ref update_btn) = update_response {
            asked = asked.or_else(|| menu_request_going(ui, update_btn, None, tr("Update host")));
            if update_btn.clicked()
                && let Some(version) = update_offer
            {
                self.focused_key = Some(update_key);
                self.dialog = Dialog::ConfirmUpdate {
                    host: host.id,
                    name: name.to_owned(),
                    version,
                };
                self.focus_dialog = true;
            }
        }
        if clicked_for(&action_response, (action, checking, running_target(host))) && !checking {
            commands.push(action.command(host.id));
        } else if pc_card_clicked(&card, host, self.settings.quick_resume) {
            host_clicked(host, self.settings.quick_resume, commands);
        }
        let anchor = menu_request(ui, &card, Some(&more))
            .or_else(|| menu_request(ui, &action_response, None))
            .or(asked);
        if action_response.has_focus() {
            hint_here(ui.ctx(), action.words());
        }
        if let Some(anchor) = anchor {
            let beside_card = if matches!(anchor, Anchor::Beside(_)) {
                Anchor::Beside(slot)
            } else {
                anchor
            };
            self.open_menu(Dialog::HostOptions { host: host.id }, beside_card, key);
        }
    }
}

/// Host DVR clip API calls for the Host Details Clips browser; implemented for `HostClient` in
/// `nightjar-desktop` and fakes in unit tests.
pub trait DvrClipSource: Send + Sync {
    fn list(
        &self,
        limit: u32,
        cursor: Option<&str>,
    ) -> Result<rubylight_native_api::dvr::ClipList, String>;
    fn download(
        &self,
        id: &str,
        dest: &std::path::Path,
        progress: &mut dyn FnMut(u64, u64),
    ) -> Result<(std::path::PathBuf, u64), String>;
    fn delete(&self, id: &str) -> Result<(), String>;
    fn cancel(&self);
}

/// Live atomic byte progress of an in-flight DVR clip download.
#[derive(Default)]
pub struct ClipDownloadProgress {
    done: std::sync::atomic::AtomicU64,
    total: std::sync::atomic::AtomicU64,
}

impl ClipDownloadProgress {
    pub fn get(&self) -> (u64, u64) {
        use std::sync::atomic::Ordering;
        (
            self.done.load(Ordering::Relaxed),
            self.total.load(Ordering::Relaxed),
        )
    }

    pub fn set(&self, done: u64, total: u64) {
        use std::sync::atomic::Ordering;
        self.done.store(done, Ordering::Relaxed);
        self.total.store(total, Ordering::Relaxed);
    }
}

/// Active clip download shown with a progress bar on Host Details.
pub struct ActiveClipDownload {
    pub id: String,
    pub title: String,
    pub progress: std::sync::Arc<ClipDownloadProgress>,
}

enum ClipAnswer {
    Listed {
        ask: u64,
        append: bool,
        result: Result<rubylight_native_api::dvr::ClipList, String>,
    },
    Downloaded {
        id: String,
        result: Result<(std::path::PathBuf, u64), String>,
    },
    Deleted {
        id: String,
        result: Result<(), String>,
    },
}

/// Async Host Details browser for Stream DVR clips (list, Save to device, Delete).
#[derive(Default)]
pub struct DvrClips {
    open: Option<OpenDvrClips>,
    failed: Option<(u64, String)>,
}

pub struct OpenDvrClips {
    pub host: u64,
    source: std::sync::Arc<dyn DvrClipSource>,
    dest_dir: Result<std::path::PathBuf, String>,
    waker: crate::hosts::Waker,
    pub clips: Vec<rubylight_native_api::dvr::ClipSummary>,
    pub next_cursor: Option<String>,
    pub quota_used_bytes: u64,
    pub quota_limit_bytes: u64,
    pub loading: bool,
    ask: u64,
    pub downloading: Option<ActiveClipDownload>,
    pub deleting_id: Option<String>,
    pub confirm_delete_id: Option<String>,
    pub error: Option<String>,
    pub action_error: Option<String>,
    pub done: Option<String>,
    /// The clip `done` tells of, when it was saved on this device.
    pub saved: Option<std::path::PathBuf>,
    sender: std::sync::mpsc::Sender<ClipAnswer>,
    answers: std::sync::mpsc::Receiver<ClipAnswer>,
}

impl Drop for OpenDvrClips {
    fn drop(&mut self) {
        self.source.cancel();
    }
}

impl DvrClips {
    const PAGE_LIMIT: u32 = 50;

    /// Opens the Clips browser for `host` and fetches the first page asynchronously.
    pub fn open(
        &mut self,
        host: u64,
        source: std::sync::Arc<dyn DvrClipSource>,
        dest_dir: Result<std::path::PathBuf, String>,
        waker: crate::hosts::Waker,
    ) {
        let (sender, answers) = std::sync::mpsc::channel();
        self.failed = None;
        self.open = Some(OpenDvrClips {
            host,
            source,
            dest_dir,
            waker,
            clips: Vec::new(),
            next_cursor: None,
            quota_used_bytes: 0,
            quota_limit_bytes: 0,
            loading: false,
            ask: 0,
            downloading: None,
            deleting_id: None,
            confirm_delete_id: None,
            error: None,
            action_error: None,
            done: None,
            saved: None,
            sender,
            answers,
        });
        self.list(false);
    }

    pub fn fail(&mut self, host: u64, error: String) {
        self.open = None;
        self.failed = Some((host, error));
    }

    pub fn close(&mut self) {
        self.open = None;
        self.failed = None;
    }

    pub fn failure_for(&self, host: u64) -> Option<&str> {
        self.failed
            .as_ref()
            .filter(|(h, _)| *h == host)
            .map(|(_, e)| e.as_str())
    }

    pub fn state_for(&self, host: u64) -> Option<&OpenDvrClips> {
        self.open.as_ref().filter(|open| open.host == host)
    }

    pub fn request_confirm_delete(&mut self, host: u64, clip_id: Option<String>) {
        if let Some(open) = self.open.as_mut().filter(|o| o.host == host) {
            open.confirm_delete_id = clip_id;
        }
    }

    pub fn list(&mut self, append: bool) {
        let Some(open) = &mut self.open else { return };
        let cursor = if append {
            match open.next_cursor.clone() {
                Some(c) if !c.is_empty() => Some(c),
                _ => return,
            }
        } else {
            None
        };
        open.ask += 1;
        open.loading = true;
        open.error = None;
        let (ask, source, sender, waker) = (
            open.ask,
            open.source.clone(),
            open.sender.clone(),
            open.waker.clone(),
        );
        if let Err(e) = std::thread::Builder::new()
            .name("dvr-clips-list".into())
            .spawn(move || {
                let result = source.list(Self::PAGE_LIMIT, cursor.as_deref());
                let _ = sender.send(ClipAnswer::Listed {
                    ask,
                    append,
                    result,
                });
                waker();
            })
        {
            open.loading = false;
            open.error = Some(e.to_string());
        }
    }

    /// Downloads `clip` into OS Videos/`Nightjar Clips` on a background thread.
    pub fn save_clip(&mut self, host: u64, clip: &rubylight_native_api::dvr::ClipSummary) {
        let Some(open) = self.open.as_mut().filter(|o| o.host == host) else {
            return;
        };
        if open.downloading.is_some() {
            return;
        }
        let dir = match &open.dest_dir {
            Ok(dir) => dir.clone(),
            Err(why) => {
                open.action_error = Some(why.clone());
                return;
            }
        };
        let dest = clip_destination_path(&dir, clip);
        let progress = std::sync::Arc::new(ClipDownloadProgress::default());
        progress.set(0, clip.size_bytes);
        let id = clip.id.clone();
        let title = if clip.app_title.trim().is_empty() {
            tr("Desktop").to_owned()
        } else {
            clip.app_title.clone()
        };
        open.downloading = Some(ActiveClipDownload {
            id: id.clone(),
            title,
            progress: progress.clone(),
        });
        open.action_error = None;
        open.done = None;
        open.saved = None;
        let (source, sender, waker) =
            (open.source.clone(), open.sender.clone(), open.waker.clone());
        if let Err(e) = std::thread::Builder::new()
            .name("dvr-clip-download".into())
            .spawn(move || {
                let mut on_progress = |done: u64, total: u64| {
                    progress.set(done, total);
                    waker();
                };
                let result = source.download(&id, &dest, &mut on_progress);
                let _ = sender.send(ClipAnswer::Downloaded { id, result });
                waker();
            })
        {
            open.downloading = None;
            open.action_error = Some(e.to_string());
        }
    }

    /// Deletes a saved DVR clip on the host asynchronously (caller checks `host_control`).
    pub fn delete_clip(&mut self, host: u64, id: String) {
        let Some(open) = self.open.as_mut().filter(|o| o.host == host) else {
            return;
        };
        if open.deleting_id.is_some() {
            return;
        }
        open.confirm_delete_id = None;
        open.deleting_id = Some(id.clone());
        open.action_error = None;
        open.done = None;
        open.saved = None;
        let (source, sender, waker) =
            (open.source.clone(), open.sender.clone(), open.waker.clone());
        if let Err(e) = std::thread::Builder::new()
            .name("dvr-clip-delete".into())
            .spawn(move || {
                let result = source.delete(&id);
                let _ = sender.send(ClipAnswer::Deleted { id, result });
                waker();
            })
        {
            open.deleting_id = None;
            open.action_error = Some(e.to_string());
        }
    }

    /// Polls async results and closes the browser cleanly when leaving its Host Details page.
    /// Returns an optional toast message for completed saves or deletes.
    pub fn poll(&mut self, page: Option<u64>) -> Option<String> {
        if self
            .open
            .as_ref()
            .is_some_and(|open| page != Some(open.host))
        {
            self.open = None;
        }
        if self.failed.as_ref().is_some_and(|(h, _)| page != Some(*h)) {
            self.failed = None;
        }
        let Some(open) = &mut self.open else {
            return None;
        };
        let mut toast = None;
        while let Ok(answer) = open.answers.try_recv() {
            match answer {
                ClipAnswer::Listed {
                    ask,
                    append,
                    result,
                } => {
                    if ask != open.ask {
                        continue;
                    }
                    open.loading = false;
                    match result {
                        Ok(list) => {
                            if append {
                                for clip in list.clips {
                                    if !open.clips.iter().any(|c| c.id == clip.id) {
                                        open.clips.push(clip);
                                    }
                                }
                            } else {
                                open.clips = list.clips;
                            }
                            open.next_cursor = list.next_cursor;
                            open.quota_used_bytes = list.quota_used_bytes;
                            open.quota_limit_bytes = list.quota_limit_bytes;
                            open.error = None;
                        }
                        Err(e) => {
                            open.error = Some(e);
                        }
                    }
                }
                ClipAnswer::Downloaded { id, result } => {
                    if open.downloading.as_ref().is_some_and(|d| d.id == id) {
                        open.downloading = None;
                    }
                    match result {
                        Ok((saved_path, _)) => {
                            let msg = trf(
                                en("Saved clip to {}"),
                                &[&nightjar_desktop_config::shown_path(&saved_path)],
                            );
                            open.done = Some(msg.clone());
                            open.saved = Some(saved_path);
                            open.action_error = None;
                            toast = Some(msg);
                        }
                        Err(e) => {
                            open.action_error = Some(trf(en("Could not save clip: {}"), &[&e]));
                        }
                    }
                }
                ClipAnswer::Deleted { id, result } => {
                    if open.deleting_id.as_deref() == Some(id.as_str()) {
                        open.deleting_id = None;
                    }
                    match result {
                        Ok(()) => {
                            if let Some(pos) = open.clips.iter().position(|c| c.id == id) {
                                let removed = open.clips.remove(pos);
                                open.quota_used_bytes =
                                    open.quota_used_bytes.saturating_sub(removed.size_bytes);
                            }
                            let msg = tr(en("Clip deleted.")).to_owned();
                            open.done = Some(msg.clone());
                            open.action_error = None;
                            toast = Some(msg);
                        }
                        Err(e) => {
                            open.action_error = Some(trf(en("Could not delete clip: {}"), &[&e]));
                        }
                    }
                }
            }
        }
        toast
    }
}

/// Builds a sanitized, non-clobbering local destination path inside `dir` for a saved DVR clip.
pub(crate) fn clip_destination_path(
    dir: &std::path::Path,
    clip: &rubylight_native_api::dvr::ClipSummary,
) -> std::path::PathBuf {
    let mut stem: String = clip
        .app_title
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, ' ' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = stem.trim().trim_matches('_');
    stem = if trimmed.is_empty() {
        "clip".to_owned()
    } else {
        trimmed.chars().take(48).collect()
    };
    let ext = match clip.container.trim().to_ascii_lowercase().as_str() {
        "mkv" => "mkv",
        "webm" => "webm",
        _ => "mp4",
    };
    let base = format!("{stem}-{}", clip.id);
    let candidate = dir.join(format!("{base}.{ext}"));
    if !candidate.exists() {
        return candidate;
    }
    (2u64..)
        .map(|n| dir.join(format!("{base} ({n}).{ext}")))
        .find(|p| !p.exists())
        .unwrap_or_else(|| dir.join(format!("{base}-{}.{ext}", std::process::id())))
}

/// Formats clip duration from milliseconds (`00:30` or `1:02:14`).
pub(crate) fn format_clip_duration(duration_ms: u64) -> String {
    let secs = duration_ms.div_ceil(1000);
    let h = secs / 3600;
    let m = (secs / 60) % 60;
    let s = secs % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

/// Formats a UTC Unix-ms timestamp into `YYYY-MM-DD HH:MM UTC` without external date crates.
pub(crate) fn format_clip_timestamp(unix_ms: u64) -> String {
    if unix_ms == 0 {
        return String::new();
    }
    let total_secs = (unix_ms / 1000) as i64;
    let days = total_secs.div_euclid(86_400);
    let secs_of_day = total_secs.rem_euclid(86_400);
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    // Howard Hinnant's civil_from_days algorithm (days since 1970-01-01).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakeClipSource {
        list: std::sync::Mutex<Result<rubylight_native_api::dvr::ClipList, String>>,
        deleted: std::sync::Mutex<Vec<String>>,
        downloaded: std::sync::Mutex<Vec<(String, std::path::PathBuf)>>,
    }

    impl DvrClipSource for FakeClipSource {
        fn list(
            &self,
            _limit: u32,
            _cursor: Option<&str>,
        ) -> Result<rubylight_native_api::dvr::ClipList, String> {
            self.list.lock().unwrap().clone()
        }
        fn download(
            &self,
            id: &str,
            dest: &std::path::Path,
            progress: &mut dyn FnMut(u64, u64),
        ) -> Result<(std::path::PathBuf, u64), String> {
            progress(512, 1024);
            progress(1024, 1024);
            self.downloaded
                .lock()
                .unwrap()
                .push((id.to_owned(), dest.to_path_buf()));
            Ok((dest.to_path_buf(), 1024))
        }
        fn delete(&self, id: &str) -> Result<(), String> {
            self.deleted.lock().unwrap().push(id.to_owned());
            Ok(())
        }
        fn cancel(&self) {}
    }

    #[test]
    fn dvr_clips_lists_downloads_and_deletes_with_sanitized_filenames() {
        use rubylight_native_api::dvr::{ClipKind, ClipList, ClipSummary};
        let clip = ClipSummary {
            id: "20261126-120000-replay-ab12".into(),
            app_title: "Cyber: Drift / 2099".into(),
            created_unix_ms: 1_764_158_400_000, // 2025-11-26 12:00 UTC
            duration_ms: 30_000,
            width: 2560,
            height: 1440,
            fps: 120.0,
            codec: "hevc".into(),
            hdr: true,
            container: "mp4".into(),
            size_bytes: 42_000_000,
            kind: ClipKind::Replay,
            recovered: false,
        };
        assert_eq!(format_clip_duration(30_000), "00:30");
        assert_eq!(format_clip_duration(3_734_000), "1:02:14");
        assert_eq!(format_clip_timestamp(1_764_158_400_000), "2025-11-26 12:00");
        let dest = clip_destination_path(std::path::Path::new("/tmp/Nightjar Clips"), &clip);
        assert_eq!(
            dest.file_name().and_then(|n| n.to_str()),
            Some("Cyber_ Drift _ 2099-20261126-120000-replay-ab12.mp4")
        );

        let src = std::sync::Arc::new(FakeClipSource {
            list: std::sync::Mutex::new(Ok(ClipList {
                clips: vec![clip.clone()],
                next_cursor: None,
                quota_used_bytes: 42_000_000,
                quota_limit_bytes: 20_000_000_000,
            })),
            deleted: Default::default(),
            downloaded: Default::default(),
        });
        let mut browser = DvrClips::default();
        browser.open(
            7,
            src.clone(),
            Ok(std::path::PathBuf::from("/tmp/Nightjar Clips")),
            std::sync::Arc::new(|| {}),
        );
        for _ in 0..100 {
            let _ = browser.poll(Some(7));
            if browser
                .state_for(7)
                .is_some_and(|s| !s.loading && !s.clips.is_empty())
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(browser.state_for(7).unwrap().clips.len(), 1);

        browser.save_clip(7, &clip);
        let mut save_toast = None;
        for _ in 0..100 {
            if let Some(t) = browser.poll(Some(7)) {
                save_toast = Some(t);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(save_toast.is_some());
        assert_eq!(src.downloaded.lock().unwrap().len(), 1);
        assert_eq!(
            browser.state_for(7).unwrap().saved,
            Some(src.downloaded.lock().unwrap()[0].1.clone())
        );

        browser.delete_clip(7, clip.id.clone());
        let mut del_toast = None;
        for _ in 0..100 {
            if let Some(t) = browser.poll(Some(7)) {
                del_toast = Some(t);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(del_toast.is_some());
        assert!(browser.state_for(7).unwrap().clips.is_empty());
        assert!(
            browser.state_for(7).unwrap().saved.is_none(),
            "no Share beside \"Clip deleted.\""
        );
        assert_eq!(src.deleted.lock().unwrap().as_slice(), &[clip.id]);

        // Leaving Host Details closes the browser cleanly.
        let _ = browser.poll(None);
        assert!(browser.state_for(7).is_none());
    }

    #[test]
    fn clip_destination_path_never_returns_existing_file_on_collision() {
        use rubylight_native_api::dvr::{ClipKind, ClipSummary};
        let dir =
            std::env::temp_dir().join(format!("nightjar-pcs-clip-dest-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let clip = ClipSummary {
            id: "20261126-120000-replay-ab12".into(),
            app_title: "Game".into(),
            created_unix_ms: 1_764_158_400_000,
            duration_ms: 10_000,
            width: 1920,
            height: 1080,
            fps: 60.0,
            codec: "hevc".into(),
            hdr: false,
            container: "mp4".into(),
            size_bytes: 1024,
            kind: ClipKind::Replay,
            recovered: false,
        };
        let first = clip_destination_path(&dir, &clip);
        std::fs::write(&first, b"1").unwrap();
        let second = clip_destination_path(&dir, &clip);
        assert_ne!(second, first);
        assert!(!second.exists());
        assert_eq!(
            second.file_name().and_then(|n| n.to_str()),
            Some("Game-20261126-120000-replay-ab12 (2).mp4")
        );
        std::fs::write(&second, b"2").unwrap();
        let third = clip_destination_path(&dir, &clip);
        assert!(!third.exists());
        assert_eq!(
            third.file_name().and_then(|n| n.to_str()),
            Some("Game-20261126-120000-replay-ab12 (3).mp4")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Desktop's and Steam's covers, as the PC makes them (600 x 800), show whole icons
    /// and names with room above and below, and the cover covers the side parts' round inner corners.
    #[test]
    fn an_apps_cover_shows_its_whole_picture_in_the_middle_of_the_screen() {
        let face = Rect::from_min_size(pos2(10.0, 20.0), vec2(132.0, 82.0));
        let [left, right, (middle, uv)] = app_face(vec2(600.0, 800.0), face);
        for (top, bottom) in [(0.209, 0.623), (0.182, 0.623)] {
            let at = |v: f32| (v - uv.top()) / uv.height();
            assert!(at(top) > 0.08 && at(bottom) < 0.92, "{uv:?}");
            assert!(
                (at(top) + at(bottom) - 1.0).abs() < 0.06,
                "in the middle: {uv:?}"
            );
        }
        assert!(
            (uv.width() * 600.0 / (uv.height() * 800.0) - middle.width() / middle.height()).abs()
                < 1e-3,
            "not stretched"
        );
        assert_eq!(
            (left.0.left(), right.0.right()),
            (face.left(), face.right())
        );
        assert!(left.0.right() == right.0.left() && middle.contains(left.0.right_top()));
        assert!(
            middle.left() - face.left() > (0.075 * face.width()).max(5.0),
            "clear of the round corners"
        );
        for (_, uv) in [left, right] {
            assert!(uv.left() > 0.0 && uv.right() < 1.0 && uv.top() >= 0.0 && uv.bottom() <= 1.0);
        }
    }

    #[test]
    fn a_pc_screen_fits_posters_and_wide_app_art_without_stretching() {
        let face = Rect::from_min_size(pos2(10.0, 20.0), vec2(132.0, 82.0));
        for size in [vec2(400.0, 600.0), vec2(1600.0, 400.0), Vec2::splat(300.0)] {
            let poster = fitted_cover(size, face);
            assert!(face.contains_rect(poster));
            assert_eq!(poster.center(), face.center());
            assert!(poster.width() == face.width() || poster.height() == face.height());
            assert!((poster.aspect_ratio() - size.x / size.y).abs() < 1e-4);
        }
    }

    #[test]
    fn the_disc_stays_inside_the_round_screen() {
        let face = Rect::from_min_size(pos2(10.0, 20.0), vec2(132.0, 82.0));
        let r = 10.0;
        assert_eq!(into_rounded(face, r, face.center()), face.center());
        // Far past the corner it lands on the corner's arc.
        let corner = into_rounded(face, r, face.right_bottom() + vec2(50.0, 50.0));
        let arc_center = face.right_bottom() - Vec2::splat(r);
        assert!(
            ((corner - arc_center).length() - r).abs() < 1e-3,
            "{corner:?}"
        );
        // Past the right edge it lands on the edge.
        let side = into_rounded(face, r, pos2(face.right() + 30.0, face.center().y));
        assert_eq!(side, pos2(face.right(), face.center().y));
    }
}
