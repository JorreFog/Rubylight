//! Which compositions of a display have a new frame of the foreground window, for
//! `Freshness::observe_focus`: a window animating beside a game, or on top of it,
//! made every refresh a composition of its own. `FocusFrames` decides; this reads
//! the rectangles Windows reports and the window's bounds.
use butterpollo_media_policy::capture_policy::{
    FocusFrames, FocusWindow, focus_on_display, merge_focus,
};
use std::time::{Duration, Instant};
use windows::Graphics::Capture::Direct3D11CaptureFrame;
use windows::Win32::{
    Foundation::RECT,
    Graphics::{
        Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute},
        Dxgi::{DXGI_OUTDUPL_FRAME_INFO, DXGI_OUTDUPL_MOVE_RECT, IDXGIOutputDuplication},
    },
    UI::WindowsAndMessaging::{GetForegroundWindow, IsIconic},
};

pub(super) struct Focus {
    /// The captured display's desktop rectangle; `None` for a window
    /// capture, whose every update is the window's own.
    display: Option<[i32; 4]>,
    window: Option<FocusWindow>,
    frames: FocusFrames,
    checked: Option<Instant>,
    /// Cleared once a frame cannot report dirty regions (before Windows 11
    /// 24H2): every composition is then unlabelled, as before.
    regions: bool,
    dirty: Vec<[i32; 4]>,
    /// What Desktop Duplication writes its rectangles to, kept so that a frame
    /// allocates nothing.
    changed: Vec<RECT>,
    moved: Vec<DXGI_OUTDUPL_MOVE_RECT>,
    /// The label of the compositions since the last `take`.
    since: Option<bool>,
}
impl Focus {
    /// The foreground window moves or changes rarely; one asked this often
    /// costs a DWM query only between frames.
    const CHECK: Duration = Duration::from_millis(50);
    pub(super) fn new(display: Option<[i32; 4]>) -> Self {
        Self {
            display,
            window: None,
            frames: FocusFrames::default(),
            checked: None,
            regions: true,
            dirty: Vec::new(),
            changed: Vec::new(),
            moved: Vec::new(),
            since: None,
        }
    }
    /// Label a composition taken from the frame pool, published or not: a
    /// dropped one's focus change belongs to the next published picture.
    pub(super) fn observe(&mut self, frame: &Direct3D11CaptureFrame) {
        if self.display.is_none() || !self.regions {
            return;
        }
        let regions = match frame.DirtyRegions() {
            Ok(regions) => regions,
            Err(error) => {
                self.regions = false;
                tracing::debug!(%error, "WGC reports no dirty regions; another window's updates count as pictures");
                return;
            }
        };
        self.dirty.clear();
        let read = (|| -> windows::core::Result<()> {
            for index in 0..regions.Size()? {
                let rect = regions.GetAt(index)?;
                self.dirty.push([
                    rect.X,
                    rect.Y,
                    rect.X.saturating_add(rect.Width),
                    rect.Y.saturating_add(rect.Height),
                ]);
            }
            Ok(())
        })();
        // A list read only in part could miss the focus window's rectangle:
        // that composition is a picture of its own, as without the labels.
        if let Err(error) = read {
            tracing::debug!(%error, "WGC dirty regions unreadable for one composition");
            self.since = Some(true);
            return;
        }
        let label = self
            .frames
            .observe(Instant::now(), &self.dirty, self.window);
        self.label(label);
    }
    /// Label a desktop update Desktop Duplication handed over, before its frame is
    /// released. Windows put its rectangles together when the frame was acquired, so
    /// both calls only copy them, and only while the foreground window is on the
    /// display. A pointer move brings no desktop update and is left out.
    pub(super) fn observe_duplication(
        &mut self,
        duplicate: &IDXGIOutputDuplication,
        info: &DXGI_OUTDUPL_FRAME_INFO,
    ) {
        if info.LastPresentTime == 0 || self.window.is_none() {
            return;
        }
        self.dirty.clear();
        if let Err(error) = self.duplication_rectangles(duplicate, info.TotalMetadataBufferSize) {
            tracing::debug!(%error, "Desktop Duplication rectangles unreadable for one update");
            self.dirty.clear();
        }
        let label = self
            .frames
            .observe_update(Instant::now(), &self.dirty, self.window);
        self.label(label);
    }
    /// Read the changed and the moved rectangles of the acquired frame, `bytes` long
    /// together, into `dirty`. A moved one changed where it moved to; Windows names
    /// what it left behind as changed.
    fn duplication_rectangles(
        &mut self,
        duplicate: &IDXGIOutputDuplication,
        bytes: u32,
    ) -> windows::core::Result<()> {
        if bytes == 0 {
            return Ok(());
        }
        let sides = |rect: &RECT| [rect.left, rect.top, rect.right, rect.bottom];
        self.changed
            .resize(bytes as usize / size_of::<RECT>(), RECT::default());
        let mut used = 0;
        // SAFETY: the caller holds an acquired frame of `duplicate`; the buffer is
        // live and at least as long as the size given, and `used` is a live local.
        unsafe {
            duplicate.GetFrameDirtyRects(
                size_of_val(&self.changed[..]) as u32,
                self.changed.as_mut_ptr(),
                &mut used,
            )?;
        }
        let count = used as usize / size_of::<RECT>();
        self.dirty
            .extend(self.changed.iter().take(count).map(sides));
        let left = bytes.saturating_sub(used) as usize / size_of::<DXGI_OUTDUPL_MOVE_RECT>();
        if left == 0 {
            return Ok(());
        }
        self.moved.resize(left, DXGI_OUTDUPL_MOVE_RECT::default());
        // SAFETY: as above.
        unsafe {
            duplicate.GetFrameMoveRects(
                size_of_val(&self.moved[..]) as u32,
                self.moved.as_mut_ptr(),
                &mut used,
            )?;
        }
        let count = used as usize / size_of::<DXGI_OUTDUPL_MOVE_RECT>();
        let moved = self.moved.iter().take(count);
        self.dirty
            .extend(moved.map(|moved| sides(&moved.DestinationRect)));
        Ok(())
    }
    /// Keep `label` of the composition whose rectangles are in `dirty` for the
    /// next published picture.
    fn label(&mut self, label: Option<bool>) {
        self.since = merge_focus(self.since, label);
        let (share, usual) = self.frames.shares();
        // Belongs to the next `publish` line. The shares are of `whole`, and
        // from before when the composition could not tell (`focus` is `None`).
        tracing::trace!(
            target: "pacing",
            focus = ?label,
            share,
            usual,
            whole = FocusFrames::WHOLE,
            window = ?self.window,
            dirty = ?self.dirty,
            "regions"
        );
    }
    /// The label of the compositions since the last call, for the picture
    /// published now.
    pub(super) fn take(&mut self) -> Option<bool> {
        self.since.take()
    }
    /// Ask for the foreground window's bounds once they are `CHECK` old;
    /// called while no frame waits.
    pub(super) fn refresh(&mut self, now: Instant) {
        let Some(display) = self.display else {
            return;
        };
        if !self.regions
            || self
                .checked
                .is_some_and(|checked| now.duration_since(checked) < Self::CHECK)
        {
            return;
        }
        self.checked = Some(now);
        self.window = foreground().and_then(|(id, bounds)| {
            focus_on_display(bounds, display).map(|bounds| FocusWindow { id, bounds })
        });
    }
}
/// The foreground window and its visible bounds in desktop coordinates.
fn foreground() -> Option<(usize, [i32; 4])> {
    // SAFETY: GetForegroundWindow and IsIconic take no pointers; each
    // DwmGetWindowAttribute writes at most the size given into a live local.
    unsafe {
        let window = GetForegroundWindow();
        if window.is_invalid() || IsIconic(window).as_bool() {
            return None;
        }
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(window, DWMWA_CLOAKED, (&mut cloaked as *mut u32).cast(), 4);
        if cloaked != 0 {
            return None;
        }
        let mut rect = RECT::default();
        DwmGetWindowAttribute(
            window,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&mut rect as *mut RECT).cast(),
            std::mem::size_of::<RECT>() as u32,
        )
        .ok()?;
        let bounds = [rect.left, rect.top, rect.right, rect.bottom];
        Some((window.0 as usize, bounds))
    }
}
