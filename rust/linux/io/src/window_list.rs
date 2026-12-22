//! The desktop's windows, for the host to tell a launcher showing a prompt from a game and to
//! follow the window in front with the sound. A desktop that does not tell its windows has none.
use butterpollo_session::audio_scope::DisplayWindow;
pub(crate) use rubylight_linux_desktop::windows::activate;
use rubylight_linux_desktop::{Output, windows};

pub struct TopWindow {
    pub pid: u32,
    pub title: String,
    pub foreground: bool,
    pub minimized: bool,
    /// These three are Windows' ways to hide a window: compositors list none that are.
    pub owned: bool,
    pub tool: bool,
    pub cloaked: bool,
}
pub fn visible() -> Vec<TopWindow> {
    windows::windows()
        .into_iter()
        .filter(|window| !window.title.trim().is_empty())
        .map(|window| TopWindow {
            pid: window.pid,
            title: window.title,
            foreground: window.focused,
            minimized: window.minimized,
            owned: false,
            tool: false,
            cloaked: false,
        })
        .collect()
}
/// Front-to-back application windows with the output each is mostly on.
pub fn audio_windows() -> anyhow::Result<Vec<DisplayWindow>> {
    let windows = windows::windows();
    anyhow::ensure!(
        !windows.is_empty(),
        "this desktop does not tell which windows are open"
    );
    Ok(display_windows(
        windows,
        &rubylight_linux_desktop::outputs()?,
    ))
}
fn display_windows(windows: Vec<windows::Window>, outputs: &[Output]) -> Vec<DisplayWindow> {
    let shared = |window: &windows::Window, output: &Output| {
        let (a, b) = (window.rect, output.rect);
        let width = a.right.min(b.right) - a.left.max(b.left);
        let height = a.bottom.min(b.bottom) - a.top.max(b.top);
        i64::from(width.max(0)) * i64::from(height.max(0))
    };
    windows
        .into_iter()
        .map(|window| DisplayWindow {
            pid: window.pid,
            output: outputs
                .iter()
                .map(|output| (shared(&window, output), output))
                .filter(|(area, _)| *area > 0)
                .max_by_key(|(area, _)| *area)
                .map(|(_, output)| output.name.clone())
                .unwrap_or_default(),
            selectable: !window.title.is_empty() && !window.minimized,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rubylight_linux_desktop::RECT;

    #[test]
    fn a_window_belongs_to_the_output_that_shows_most_of_it() {
        let rect = |left, right| RECT {
            left,
            top: 0,
            right,
            bottom: 100,
        };
        let output = |name: &str, rect| Output {
            name: name.into(),
            rect,
            ..Default::default()
        };
        let window = |rect, minimized| windows::Window {
            pid: 7,
            title: "Game".into(),
            rect,
            minimized,
            ..Default::default()
        };
        let found = display_windows(
            vec![
                window(rect(60, 200), false),
                window(rect(-50, -10), false),
                window(rect(0, 50), true),
            ],
            &[output("DP-1", rect(0, 100)), output("DP-2", rect(100, 200))],
        );
        assert_eq!(found[0].output, "DP-2");
        assert_eq!(found[1].output, "");
        assert!(found[0].selectable && !found[2].selectable);
    }
}
