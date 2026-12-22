//! The window in front and its program, as far as the desktop tells other programs of them.
use crate::capture::{Display, display_rect as capture_rect};
use crate::kwin;
use butterpollo_media_policy::capture_policy::InFront;
use rubylight_linux_desktop::{
    RECT,
    windows::{self, Window},
};
use std::sync::{Arc, Mutex, PoisonError, mpsc};

#[derive(Clone, PartialEq, Eq)]
struct Request {
    owned: Vec<u32>,
    rect: [i32; 4],
}
struct Snapshot {
    request: Request,
    /// The selected window's program and process.
    selected: Option<(String, u32)>,
}
/// Finds the program on a display. Asking the desktop never runs on the encode thread.
pub struct Tracker {
    sender: Option<mpsc::SyncSender<Request>>,
    result: Arc<Mutex<Option<Snapshot>>>,
}
impl Default for Tracker {
    fn default() -> Self {
        kwin::watch();
        let (sender, receiver) = mpsc::sync_channel::<Request>(1);
        let result = Arc::new(Mutex::new(None));
        let worker = result.clone();
        let started = std::thread::Builder::new()
            .name("visible-game".into())
            .spawn(move || {
                while let Ok(request) = receiver.recv() {
                    let selected = select(&windows::windows(), &request)
                        .and_then(|pid| Some((program(pid)?, pid)));
                    *worker.lock().unwrap_or_else(PoisonError::into_inner) =
                        Some(Snapshot { request, selected });
                }
            })
            .is_ok();
        Self {
            sender: started.then_some(sender),
            result,
        }
    }
}
impl Tracker {
    pub fn poll(&self, owned: &[u32], display: &Display) -> Option<String> {
        self.poll_process(owned, display).map(|(exe, _)| exe)
    }
    /// The program and process of the selected window, as of the last scan.
    pub fn poll_process(&self, owned: &[u32], display: &Display) -> Option<(String, u32)> {
        let request = Request {
            owned: owned.to_vec(),
            rect: [
                display.x,
                display.y,
                display.x.saturating_add(display.width as i32),
                display.y.saturating_add(display.height as i32),
            ],
        };
        if let Some(sender) = &self.sender {
            let _ = sender.try_send(request.clone());
        }
        self.result
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .filter(|snapshot| snapshot.request == request)
            .and_then(|snapshot| snapshot.selected.clone())
    }
}
/// Desktop shells whose panels and backgrounds are ordinary windows on some desktops.
const SHELLS: [&str; 6] = [
    "plasmashell",
    "org.kde.plasmashell",
    "gnome-shell",
    "xfdesktop",
    "xfce4-panel",
    "waybar",
];
fn is_shell(window: &Window) -> bool {
    SHELLS
        .iter()
        .any(|shell| window.app_id.eq_ignore_ascii_case(shell))
}
/// The process whose window shows the game: of a launched app, its fullscreen window; without one,
/// the topmost window that is worth naming.
fn select(windows: &[Window], request: &Request) -> Option<u32> {
    let c = request.rect;
    let attributed = !request.owned.is_empty();
    windows
        .iter()
        .filter(|w| !w.minimized && w.pid != 0 && w.pid != std::process::id() && !is_shell(w))
        .filter_map(|w| {
            let width = w.rect.right.min(c[2]) - w.rect.left.max(c[0]);
            let height = w.rect.bottom.min(c[3]) - w.rect.top.max(c[1]);
            (width >= 3 && height >= 3).then_some((w, width, height))
        })
        .find(|(w, width, height)| {
            let full = covers(w, c);
            if attributed {
                full && request.owned.contains(&w.pid)
            } else {
                full || (*width >= 160 && *height >= 120)
            }
        })
        .map(|(w, _, _)| w.pid)
}
fn covers(window: &Window, display: [i32; 4]) -> bool {
    let RECT {
        left,
        top,
        right,
        bottom,
    } = window.rect;
    // A tiling desktop makes a lone window as large as the display without it being fullscreen.
    window.fullscreen
        && left <= display[0].saturating_add(2)
        && top <= display[1].saturating_add(2)
        && right >= display[2].saturating_sub(2)
        && bottom >= display[3].saturating_sub(2)
}
/// A process' program. Under Wine and Proton that is the Windows program, not the loader.
fn program(pid: u32) -> Option<String> {
    let exe = std::fs::read_link(format!("/proc/{pid}/exe")).ok()?;
    if exe
        .file_name()
        .is_some_and(|name| name.to_string_lossy().starts_with("wine"))
        && let Ok(line) = std::fs::read(format!("/proc/{pid}/cmdline"))
        && let Some(windows) = line
            .split(|b| *b == 0)
            .map(String::from_utf8_lossy)
            .find(|argument| argument.to_ascii_lowercase().ends_with(".exe"))
    {
        return Some(windows.into_owned());
    }
    Some(exe.to_string_lossy().into_owned())
}
/// The process of the focused window.
pub fn process() -> Option<u32> {
    kwin::watch();
    windows::focused().map(|w| w.pid).filter(|pid| *pid != 0)
}
fn active() -> Option<Window> {
    kwin::watch();
    windows::focused()
        .filter(|w| w.pid != 0 && w.pid != std::process::id() && !w.minimized && !is_shell(w))
}
/// The process of the focused window, without the desktop's own windows and this process.
pub fn active_process() -> Option<u32> {
    active().map(|w| w.pid)
}
/// The focused window of a program.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ForegroundWindow {
    pub pid: u32,
    /// `[left, top, right, bottom]` in the desktop's coordinates.
    pub window_rect: [i32; 4],
    /// The display the window is mostly on.
    pub window_monitor_rect: Option<[i32; 4]>,
    pub exclusive_fullscreen: bool,
}
fn array(r: RECT) -> [i32; 4] {
    [r.left, r.top, r.right, r.bottom]
}
pub fn active_window() -> Option<ForegroundWindow> {
    let window = active()?;
    let area = |o: &RECT| {
        let w = i64::from((window.rect.right.min(o.right) - window.rect.left.max(o.left)).max(0));
        w * i64::from((window.rect.bottom.min(o.bottom) - window.rect.top.max(o.top)).max(0))
    };
    let on = rubylight_linux_desktop::outputs()
        .unwrap_or_default()
        .into_iter()
        .map(|output| output.rect)
        .filter(|rect| area(rect) > 0)
        .max_by_key(area);
    Some(ForegroundWindow {
        pid: window.pid,
        window_rect: array(window.rect),
        window_monitor_rect: on.map(array),
        exclusive_fullscreen: false,
    })
}
/// Desktop rectangle of `display`, or the primary display when `display` is empty.
pub fn display_rect(display: &str) -> Option<[i32; 4]> {
    capture_rect(display)
}
/// What sits in front of `display` now. Only the focused window counts, as upstream.
pub fn in_front(display: &str) -> InFront {
    let (Some(rect), Some(window)) = (capture_rect(display), active()) else {
        return InFront::Nothing;
    };
    if covers(&window, rect) {
        InFront::Covering
    } else {
        InFront::Partial
    }
}
/// No program can take a display from the compositor.
pub fn exclusive_fullscreen() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(pid: u32, right: i32, fullscreen: bool) -> Window {
        Window {
            pid,
            rect: RECT {
                left: 0,
                top: 0,
                right,
                bottom: 1080,
            },
            fullscreen,
            ..Default::default()
        }
    }
    #[test]
    fn a_launched_game_is_found_behind_another_window_and_an_unknown_one_in_front() {
        let request = |owned: &[u32]| Request {
            owned: owned.into(),
            rect: [0, 0, 1920, 1080],
        };
        let stack = [window(7, 800, false), window(8, 1920, true)];
        assert_eq!(select(&stack, &request(&[8, 9])), Some(8));
        assert_eq!(select(&stack, &request(&[7])), None);
        assert_eq!(select(&stack, &request(&[])), Some(7));
        let mut panel = window(6, 1920, false);
        panel.app_id = "plasmashell".into();
        assert_eq!(
            select(&[panel, window(8, 1920, true)], &request(&[])),
            Some(8)
        );
        let other = Request {
            owned: vec![],
            rect: [1920, 0, 3840, 1080],
        };
        assert_eq!(select(&stack, &other), None);
    }
    #[test]
    fn only_a_fullscreen_window_covers_the_display() {
        let display = [0, 0, 1920, 1080];
        assert!(covers(&window(1, 1920, true), display));
        assert!(!covers(&window(1, 1920, false), display));
        assert!(!covers(&window(1, 1920, true), [0, 0, 3840, 2160]));
    }
    #[test]
    fn a_program_is_named_by_its_file() {
        assert!(program(std::process::id()).unwrap().contains("rubylight"));
    }
}
