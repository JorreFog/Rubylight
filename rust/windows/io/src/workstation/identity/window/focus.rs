//! Read-only exact foreground and pointer targeting guards for a bound window.
//!
//! The guards observe only window metadata: foreground/active/focus/capture and
//! menu/move-size state, enabled/visible/minimized/cloaked state, client bounds
//! and a physical-point hit test. They never activate a window, send messages,
//! inject input, install hooks, read titles or content, log identifiers, or
//! enumerate unrelated windows.
//!
//! [`FocusPin`] pins the exact verified foreground, active, focus, capture,
//! owning thread, and optional pointer-hit control on a pinned [`BoundWindow`]
//! and permanently refuses after any change or error, closing the gap where a
//! held key or button could otherwise be released onto a different control
//! inside the same approved app root or under a changed capture target.
//!
//! These are point-in-time checks bracketed by fresh binding/process checks.
//! They cannot close the race between a passing check and a later input action,
//! nor prove that content or child controls inside the exact target are safe.

mod input;
pub use input::WindowInput;

use super::{
    BoundWindow, ClientGeometry, WindowEvidence, handle_usize, hwnd_of, valid_process_pid,
    valid_window_handle, validate_client_geometry, validate_window_evidence,
    window_client_geometry,
};
use anyhow::{Context, Result, ensure};
use std::{cell::Cell, mem::size_of};
use windows::Win32::{
    Foundation::{HWND, POINT},
    Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute},
    UI::{
        Input::KeyboardAndMouse::IsWindowEnabled,
        WindowsAndMessaging::{
            GA_ROOT, GUI_INMENUMODE, GUI_INMOVESIZE, GUI_POPUPMENUMODE, GUI_SYSTEMMENUMODE,
            GUITHREADINFO, GW_ENABLEDPOPUP, GetAncestor, GetForegroundWindow, GetGUIThreadInfo,
            GetLastActivePopup, GetWindow, GetWindowInfo, GetWindowThreadProcessId, IsIconic,
            IsWindow, IsWindowVisible, WINDOWINFO, WS_CHILD, WS_DISABLED, WS_VISIBLE,
            WindowFromPhysicalPoint,
        },
    },
};

const ACTIVE_GUI_FLAGS: u32 =
    GUI_INMENUMODE.0 | GUI_INMOVESIZE.0 | GUI_POPUPMENUMODE.0 | GUI_SYSTEMMENUMODE.0;

#[derive(Clone, PartialEq, Eq)]
struct ObservedWindow {
    handle: usize,
    root: usize,
    pid: u32,
    thread_id: u32,
    enabled: bool,
    visible: bool,
    iconic: bool,
    style: u32,
    ex_style: u32,
    cloaked: u32,
}

#[derive(Clone, PartialEq, Eq)]
struct FocusObservation {
    target: ObservedWindow,
    foreground: usize,
    active: usize,
    focus: Option<ObservedWindow>,
    capture: Option<ObservedWindow>,
    menu_owner: usize,
    move_size: usize,
    gui_flags: u32,
    last_active_popup: usize,
    enabled_popup: usize,
}

#[derive(Clone, PartialEq, Eq)]
struct PointerObservation {
    focus: FocusObservation,
    client: ClientGeometry,
    screen_x: i32,
    screen_y: i32,
    hit: Option<ObservedWindow>,
}

#[derive(Clone, PartialEq, Eq)]
struct PinnedFocus {
    target: ObservedWindow,
    foreground: usize,
    active: usize,
    focus: ObservedWindow,
    capture: Option<ObservedWindow>,
}

#[derive(Clone, PartialEq, Eq)]
struct PinnedPointer {
    focus: PinnedFocus,
    x: u32,
    y: u32,
    client: ClientGeometry,
    screen_x: i32,
    screen_y: i32,
    hit: ObservedWindow,
}

#[derive(Clone, PartialEq, Eq)]
enum PinnedTarget {
    Keyboard(PinnedFocus),
    Pointer(PinnedPointer),
}

struct PinGuard {
    target: PinnedTarget,
    retired: Cell<bool>,
}

/// Opaque read-only pin of one exact keyboard or pointer target on a pinned
/// [`BoundWindow`].
///
/// Rechecking revalidates the pinned window binding together with the exact
/// foreground, active, keyboard focus, mouse capture, owning thread, and (for
/// pointer pins) client geometry and physical hit-test control across two
/// identical observations. Any change or error permanently retires this pin so
/// a held key or pointer button cannot be released onto a different control
/// inside the same approved app root or a changed capture target.
pub struct FocusPin {
    window: BoundWindow,
    guard: PinGuard,
    last_point: Cell<Option<(u32, u32)>>,
}

impl FocusPin {
    fn new(window: BoundWindow, target: PinnedTarget) -> Self {
        Self {
            window,
            guard: PinGuard::new(target),
            last_point: Cell::new(None),
        }
    }

    /// Freshly revalidate the pinned [`BoundWindow`] and require the exact
    /// pinned foreground, active, focus, capture, thread and optional
    /// pointer-hit identity across two identical observations. Any change or
    /// error permanently retires this pin.
    pub fn recheck(&self) -> Result<()> {
        self.recheck_at(self.last_point.get())
    }

    /// Movement within the same control is permitted. Idle checks then use
    /// the last verified position, never a new hit-test as the authority.
    pub fn recheck_pointer(&self, x: u32, y: u32) -> Result<()> {
        self.recheck_at(Some((x, y)))?;
        self.last_point.set(Some((x, y)));
        Ok(())
    }

    fn recheck_at(&self, point: Option<(u32, u32)>) -> Result<()> {
        let result = self.guard.recheck_with(|target| {
            self.window.guarded_target_check(|bound| match target {
                PinnedTarget::Keyboard(_) if point.is_some() => {
                    anyhow::bail!("expected a pointer pin")
                }
                PinnedTarget::Keyboard(pinned) => observe_stable_with(
                    || bound.observe_focus_target(),
                    |observation| validate_pinned_focus(&bound.evidence, pinned, observation),
                )
                .map(|_| ()),
                PinnedTarget::Pointer(pinned) => {
                    let at = pinned.at(point.unwrap_or((pinned.x, pinned.y)))?;
                    observe_stable_with(
                        || bound.observe_pointer_target(at.x, at.y),
                        |observation| validate_pinned_pointer(&bound.evidence, &at, observation),
                    )
                    .map(|_| ())
                }
            })
        });
        if result.is_err() {
            self.window.retired.set(true);
        }
        result
    }
}

impl PinGuard {
    fn new(target: PinnedTarget) -> Self {
        Self {
            target,
            retired: Cell::new(false),
        }
    }

    fn recheck_with<F>(&self, check: F) -> Result<()>
    where
        F: FnOnce(&PinnedTarget) -> Result<()>,
    {
        ensure!(!self.retired.replace(true), "workstation focus pin retired");
        check(&self.target)?;
        self.retired.set(false);
        Ok(())
    }
}

impl PinnedTarget {
    fn keyboard(expected: &WindowEvidence, observation: &FocusObservation) -> Result<Self> {
        PinnedFocus::from_observation(expected, observation).map(Self::Keyboard)
    }

    fn pointer(
        expected: &WindowEvidence,
        x: u32,
        y: u32,
        observation: &PointerObservation,
    ) -> Result<Self> {
        PinnedPointer::from_observation(expected, x, y, observation).map(Self::Pointer)
    }
}

impl PinnedFocus {
    fn from_observation(expected: &WindowEvidence, observation: &FocusObservation) -> Result<Self> {
        validate_focus_observation(expected, observation)?;
        let focus = observation
            .focus
            .clone()
            .context("workstation target keyboard focus is unavailable")?;
        Ok(Self {
            target: observation.target.clone(),
            foreground: observation.foreground,
            active: observation.active,
            focus,
            capture: observation.capture.clone(),
        })
    }
}

impl PinnedPointer {
    fn at(&self, (x, y): (u32, u32)) -> Result<Self> {
        let (screen_x, screen_y) = client_to_screen(&self.client, x, y)?;
        Ok(Self {
            x,
            y,
            screen_x,
            screen_y,
            ..self.clone()
        })
    }

    fn from_observation(
        expected: &WindowEvidence,
        x: u32,
        y: u32,
        observation: &PointerObservation,
    ) -> Result<Self> {
        validate_pointer_observation(expected, x, y, observation)?;
        let focus = PinnedFocus::from_observation(expected, &observation.focus)?;
        let hit = observation
            .hit
            .clone()
            .context("workstation pointer hit-test is unavailable")?;
        Ok(Self {
            focus,
            x,
            y,
            client: observation.client.clone(),
            screen_x: observation.screen_x,
            screen_y: observation.screen_y,
            hit,
        })
    }
}

impl BoundWindow {
    /// Require the exact bound window to be the enabled, active, visible
    /// foreground window with eligible focus on its GUI thread, no active
    /// menu/move-size loop, trusted or absent capture, and no active or enabled
    /// owned modal/popup. The binding, worker and process are rechecked before
    /// and after two identical observations. A focus mismatch denies input.
    pub fn check_keyboard_target(&self) -> Result<()> {
        self.observe_checked_focus().map(|_| ())
    }

    /// Pin the exact verified keyboard target so a held key can only continue
    /// or release while the same [`BoundWindow`], foreground, active, focus,
    /// capture, and GUI thread remain intact.
    pub fn pin_keyboard_target(&self) -> Result<FocusPin> {
        let observation = self.observe_checked_focus()?;
        let target = PinnedTarget::keyboard(&self.evidence, &observation)?;
        Ok(FocusPin::new(self.clone_pinned_window()?, target))
    }

    /// Pin the exact verified pointer target at physical client coordinates
    /// `(x, y)` so a held pointer button can only continue or release while the
    /// same [`BoundWindow`], foreground, active, focus, capture, thread, client
    /// geometry, and physical hit-test control remain intact.
    pub fn pin_pointer_target(&self, x: u32, y: u32) -> Result<FocusPin> {
        let observation = self.observe_checked_pointer(x, y)?;
        let target = PinnedTarget::pointer(&self.evidence, x, y, &observation)?;
        Ok(FocusPin::new(self.clone_pinned_window()?, target))
    }

    fn observe_checked_focus(&self) -> Result<FocusObservation> {
        self.guarded_target_check(|bound| {
            observe_stable_with(
                || bound.observe_focus_target(),
                |observation| validate_focus_observation(&bound.evidence, observation),
            )
        })
    }

    fn observe_checked_pointer(&self, x: u32, y: u32) -> Result<PointerObservation> {
        self.guarded_target_check(|bound| {
            observe_stable_with(
                || bound.observe_pointer_target(x, y),
                |observation| validate_pointer_observation(&bound.evidence, x, y, observation),
            )
        })
    }

    fn clone_pinned_window(&self) -> Result<BoundWindow> {
        ensure!(!self.retired.get(), "workstation window binding retired");
        Ok(BoundWindow {
            worker: self.worker.clone(),
            process: self.process.clone(),
            evidence: self.evidence.clone(),
            retired: Cell::new(false),
        })
    }

    fn guarded_target_check<T>(&self, check: impl FnOnce(&Self) -> Result<T>) -> Result<T> {
        // A foreground change is ordinary in a multi-window workspace.
        // Recheck even on a miss. Only a failed identity check retires the
        // binding shared with WGC.
        self.recheck()?;
        let result = check(self);
        self.recheck()?;
        result
    }

    fn observe_focus_target(&self) -> Result<FocusObservation> {
        let expected = &self.evidence;
        let target = observe_window_metadata(expected.handle)?;
        // SAFETY: GetForegroundWindow takes no arguments and only reads the
        // current foreground window handle.
        let foreground = handle_usize(unsafe { GetForegroundWindow() });
        let mut info = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: `info` is a live local with `cbSize` set; GetGUIThreadInfo
        // reads only GUI thread metadata into it and sends no messages.
        unsafe { GetGUIThreadInfo(expected.thread_id, &mut info) }
            .context("workstation target GUI thread information is unavailable")?;
        let focus = observe_optional_window(info.hwndFocus)?;
        let capture = observe_optional_window(info.hwndCapture)?;
        let target_handle = hwnd_of(expected.handle);
        // SAFETY: GetLastActivePopup is a read-only owned-popup query on the
        // validated target handle; it sends no messages.
        let last_active_popup = handle_usize(unsafe { GetLastActivePopup(target_handle) });
        // SAFETY: GetWindow is a read-only relationship query on the validated
        // target handle; it sends no messages.
        let enabled_popup = match unsafe { GetWindow(target_handle, GW_ENABLEDPOPUP) } {
            Ok(popup) if !popup.is_invalid() => popup,
            // Some RDP desktops return NULL even for a focused, unowned
            // top-level window. Absence requires an independent complete
            // scan of the pinned GUI thread, never the null result alone.
            _ => verify_no_enabled_popup(target_handle, expected.thread_id)?,
        };
        Ok(FocusObservation {
            target,
            foreground,
            active: handle_usize(info.hwndActive),
            focus,
            capture,
            menu_owner: handle_usize(info.hwndMenuOwner),
            move_size: handle_usize(info.hwndMoveSize),
            gui_flags: info.flags.0,
            last_active_popup,
            enabled_popup: handle_usize(enabled_popup),
        })
    }

    fn observe_pointer_target(&self, x: u32, y: u32) -> Result<PointerObservation> {
        let focus = self.observe_focus_target()?;
        let expected = &self.evidence;
        let handle = hwnd_of(expected.handle);
        let mut info = WINDOWINFO {
            cbSize: size_of::<WINDOWINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: `info` is a live local with `cbSize` set and the call only
        // reads window information into it.
        unsafe { GetWindowInfo(handle, &mut info) }
            .context("cannot read workstation target window information")?;
        let client = window_client_geometry(handle, &info)?;
        let (screen_x, screen_y) = client_to_screen(&client, x, y)?;
        // SAFETY: WindowFromPhysicalPoint is a read-only hit test for physical
        // screen coordinates and sends no messages.
        let hit_window = unsafe {
            WindowFromPhysicalPoint(POINT {
                x: screen_x,
                y: screen_y,
            })
        };
        let hit = if hit_window.is_invalid() {
            None
        } else {
            let value = handle_usize(hit_window);
            ensure!(
                valid_window_handle(value),
                "workstation pointer target handle is malformed"
            );
            Some(observe_window_metadata(value)?)
        };
        Ok(PointerObservation {
            focus,
            client,
            screen_x,
            screen_y,
            hit,
        })
    }
}

fn verify_no_enabled_popup(target: HWND, thread: u32) -> Result<HWND> {
    use windows::Win32::{
        Foundation::LPARAM,
        UI::WindowsAndMessaging::{EnumThreadWindows, GA_ROOTOWNER},
    };
    struct Scan {
        target: HWND,
        seen: bool,
    }
    unsafe extern "system" fn visit(window: HWND, context: LPARAM) -> windows::core::BOOL {
        // SAFETY: EnumThreadWindows runs synchronously on the calling thread.
        // The stack-local scan remains exclusively borrowed until it returns.
        let scan = unsafe { &mut *(context.0 as *mut Scan) };
        if window == scan.target {
            scan.seen = true;
            return true.into();
        }
        // SAFETY: both calls query window metadata only. An unknown
        // relationship or an enabled owned window aborts the enumeration.
        unsafe {
            let root = GetAncestor(window, GA_ROOTOWNER);
            (!root.is_invalid()
                && (root != scan.target || !IsWindowEnabled(window).as_bool())
                && IsWindow(Some(window)).as_bool())
            .into()
        }
    }
    let mut scan = Scan {
        target,
        seen: false,
    };
    ensure!(thread != 0, "workstation target popup enumeration refused");
    // SAFETY: visit keeps no references after this synchronous enumeration.
    let enumerated = unsafe {
        EnumThreadWindows(
            thread,
            Some(visit),
            LPARAM((&mut scan as *mut Scan) as isize),
        )
    };
    ensure!(
        enumerated.as_bool(),
        "workstation target popup enumeration refused"
    );
    ensure!(scan.seen, "workstation target missing from desktop");
    Ok(target)
}

fn observe_optional_window(handle: HWND) -> Result<Option<ObservedWindow>> {
    if handle.is_invalid() {
        return Ok(None);
    }
    let value = handle_usize(handle);
    ensure!(
        valid_window_handle(value),
        "workstation target window handle is malformed"
    );
    observe_window_metadata(value).map(Some)
}

fn observe_window_metadata(handle: usize) -> Result<ObservedWindow> {
    ensure!(
        valid_window_handle(handle),
        "workstation observed window handle is malformed"
    );
    let hwnd = hwnd_of(handle);
    // SAFETY: `hwnd` is a handle value passed by value; IsWindow only checks
    // whether it names an existing window.
    let exists = unsafe { IsWindow(Some(hwnd)) }.as_bool();
    ensure!(exists, "workstation observed window does not exist");
    let mut pid = 0u32;
    // SAFETY: `pid` is a live local out-pointer and the call only reads the
    // window's owning thread and process id.
    let thread_id = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    ensure!(
        thread_id != 0 && valid_process_pid(pid),
        "workstation observed window identity is unavailable"
    );
    let mut info = WINDOWINFO {
        cbSize: size_of::<WINDOWINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: `info` is a live local with `cbSize` set and the call only reads
    // window information into it.
    unsafe { GetWindowInfo(hwnd, &mut info) }
        .context("workstation observed window information is unavailable")?;
    // SAFETY: GetAncestor takes the window handle by value and only reads the
    // root relationship without sending a message.
    let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
    ensure!(
        !root.is_invalid(),
        "workstation observed window root is unavailable"
    );
    let root = handle_usize(root);
    ensure!(
        valid_window_handle(root),
        "workstation observed window root is malformed"
    );
    // SAFETY: IsWindowVisible takes the window handle by value and only reads
    // the window's visibility state.
    let visible = unsafe { IsWindowVisible(hwnd) }.as_bool();
    // SAFETY: IsWindowEnabled takes the window handle by value and only reads
    // the window's enabled state.
    let enabled = unsafe { IsWindowEnabled(hwnd) }.as_bool();
    // SAFETY: IsIconic takes the window handle by value and only reads its
    // minimized state.
    let iconic = unsafe { IsIconic(hwnd) }.as_bool();
    let cloaked = if root == handle {
        let mut cloaked = 0u32;
        // SAFETY: `cloaked` is a live local of the exact size passed and the
        // DWM attribute query is read-only.
        unsafe {
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED,
                (&mut cloaked as *mut u32).cast(),
                size_of::<u32>() as u32,
            )
        }
        .context("workstation observed window cloaking is unavailable")?;
        cloaked
    } else {
        0
    };
    Ok(ObservedWindow {
        handle,
        root,
        pid,
        thread_id,
        enabled,
        visible,
        iconic,
        style: info.dwStyle.0,
        ex_style: info.dwExStyle.0,
        cloaked,
    })
}

fn validate_focus_observation(
    expected: &WindowEvidence,
    observation: &FocusObservation,
) -> Result<()> {
    validate_expected_window(expected)?;
    validate_root_target(&observation.target, expected)?;
    ensure!(
        observation.foreground == expected.handle,
        "workstation target is not the exact foreground window"
    );
    ensure!(
        observation.active == expected.handle,
        "workstation target is not the active window"
    );
    ensure!(
        observation.menu_owner == 0,
        "workstation target has an active menu"
    );
    ensure!(
        observation.move_size == 0,
        "workstation target is being moved or resized"
    );
    ensure!(
        observation.gui_flags & ACTIVE_GUI_FLAGS == 0,
        "workstation target is in an active menu or move-size loop"
    );
    ensure!(
        valid_window_handle(observation.last_active_popup)
            && observation.last_active_popup == expected.handle,
        "workstation target has an active popup"
    );
    ensure!(
        valid_window_handle(observation.enabled_popup)
            && observation.enabled_popup == expected.handle,
        "workstation target has an enabled popup"
    );
    let focus = observation
        .focus
        .as_ref()
        .context("workstation target keyboard focus is unavailable")?;
    validate_eligible_window(focus, expected, "keyboard focus")?;
    if let Some(capture) = &observation.capture {
        validate_eligible_window(capture, expected, "mouse capture")?;
    }
    Ok(())
}

fn validate_pointer_observation(
    expected: &WindowEvidence,
    x: u32,
    y: u32,
    observation: &PointerObservation,
) -> Result<()> {
    validate_focus_observation(expected, &observation.focus)?;
    validate_client_geometry(&observation.client)?;
    ensure!(
        observation.client == expected.client,
        "workstation target client geometry changed"
    );
    let (screen_x, screen_y) = client_to_screen(&observation.client, x, y)?;
    ensure!(
        observation.screen_x == screen_x && observation.screen_y == screen_y,
        "workstation pointer conversion changed"
    );
    let hit = observation
        .hit
        .as_ref()
        .context("workstation pointer hit-test is unavailable")?;
    validate_eligible_window(hit, expected, "pointer target")?;
    ensure!(
        observation
            .focus
            .capture
            .as_ref()
            .is_none_or(|capture| capture == hit),
        "workstation mouse capture differs from the pointer target"
    );
    Ok(())
}

fn validate_expected_window(expected: &WindowEvidence) -> Result<()> {
    validate_window_evidence(expected, expected.process.pid, &expected.desktop.name)?;
    validate_client_geometry(&expected.client)?;
    Ok(())
}

fn validate_root_target(observed: &ObservedWindow, expected: &WindowEvidence) -> Result<()> {
    ensure!(
        valid_window_handle(observed.handle),
        "workstation target window handle is malformed"
    );
    ensure!(
        observed.handle == expected.handle,
        "workstation target window changed"
    );
    ensure!(
        observed.root == expected.handle,
        "workstation target is not a top-level root"
    );
    ensure!(
        valid_process_pid(observed.pid) && observed.pid == expected.process.pid,
        "workstation target belongs to another process"
    );
    ensure!(
        observed.thread_id != 0 && observed.thread_id == expected.thread_id,
        "workstation target belongs to another thread"
    );
    ensure!(
        observed.style == expected.style && observed.ex_style == expected.ex_style,
        "workstation target style changed"
    );
    ensure!(
        observed.style & WS_CHILD.0 == 0,
        "workstation target is a child window"
    );
    ensure!(
        observed.enabled && observed.style & WS_DISABLED.0 == 0,
        "workstation target is disabled"
    );
    ensure!(
        observed.visible && observed.style & WS_VISIBLE.0 != 0,
        "workstation target is hidden"
    );
    ensure!(!observed.iconic, "workstation target is minimized");
    ensure!(observed.cloaked == 0, "workstation target is cloaked");
    Ok(())
}

fn validate_eligible_window(
    observed: &ObservedWindow,
    expected: &WindowEvidence,
    role: &'static str,
) -> Result<()> {
    ensure!(
        valid_window_handle(observed.handle),
        "workstation {role} handle is malformed"
    );
    ensure!(
        observed.root == expected.handle,
        "workstation {role} belongs to another root"
    );
    ensure!(
        valid_process_pid(observed.pid) && observed.pid == expected.process.pid,
        "workstation {role} belongs to another process"
    );
    ensure!(
        observed.thread_id != 0 && observed.thread_id == expected.thread_id,
        "workstation {role} belongs to another thread"
    );
    ensure!(
        observed.enabled && observed.style & WS_DISABLED.0 == 0,
        "workstation {role} is disabled"
    );
    ensure!(
        observed.visible && observed.style & WS_VISIBLE.0 != 0,
        "workstation {role} is hidden"
    );
    ensure!(!observed.iconic, "workstation {role} is minimized");
    ensure!(observed.cloaked == 0, "workstation {role} is cloaked");
    if observed.handle == expected.handle {
        ensure!(
            observed.style & WS_CHILD.0 == 0,
            "workstation {role} is not a top-level root"
        );
        ensure!(
            observed.style == expected.style && observed.ex_style == expected.ex_style,
            "workstation {role} style changed"
        );
    } else {
        ensure!(
            observed.style & WS_CHILD.0 != 0,
            "workstation {role} is not a child control"
        );
    }
    Ok(())
}

fn client_to_screen(client: &ClientGeometry, x: u32, y: u32) -> Result<(i32, i32)> {
    validate_client_geometry(client)?;
    ensure!(
        x < client.width && y < client.height,
        "workstation pointer is outside the client area"
    );
    let dx = i32::try_from(x).context("workstation pointer coordinate is out of range")?;
    let dy = i32::try_from(y).context("workstation pointer coordinate is out of range")?;
    let screen_x = client
        .origin_x
        .checked_add(dx)
        .context("workstation pointer coordinate overflowed")?;
    let screen_y = client
        .origin_y
        .checked_add(dy)
        .context("workstation pointer coordinate overflowed")?;
    Ok((screen_x, screen_y))
}

fn validate_pinned_focus(
    expected: &WindowEvidence,
    pinned: &PinnedFocus,
    fresh: &FocusObservation,
) -> Result<()> {
    validate_focus_observation(expected, fresh)?;
    validate_root_target(&pinned.target, expected)?;
    ensure!(
        pinned.foreground == expected.handle && pinned.active == expected.handle,
        "workstation pinned foreground target is inconsistent"
    );
    validate_eligible_window(&pinned.focus, expected, "pinned keyboard focus")?;
    if let Some(capture) = &pinned.capture {
        validate_eligible_window(capture, expected, "pinned mouse capture")?;
    }
    ensure!(
        fresh.target == pinned.target,
        "workstation target window changed while pinned"
    );
    ensure!(
        fresh.foreground == pinned.foreground,
        "workstation foreground window changed while pinned"
    );
    ensure!(
        fresh.active == pinned.active,
        "workstation active window changed while pinned"
    );
    let fresh_focus = fresh
        .focus
        .as_ref()
        .context("workstation target keyboard focus is unavailable")?;
    ensure!(
        fresh_focus == &pinned.focus,
        "workstation keyboard focus control changed while pinned"
    );
    ensure!(
        fresh.capture == pinned.capture,
        "workstation mouse capture target changed while pinned"
    );
    Ok(())
}

fn validate_pinned_pointer(
    expected: &WindowEvidence,
    pinned: &PinnedPointer,
    fresh: &PointerObservation,
) -> Result<()> {
    validate_pointer_observation(expected, pinned.x, pinned.y, fresh)?;
    validate_pinned_focus(expected, &pinned.focus, &fresh.focus)?;
    validate_client_geometry(&pinned.client)?;
    ensure!(
        pinned.client == expected.client,
        "workstation pinned client geometry is inconsistent"
    );
    let (expected_screen_x, expected_screen_y) =
        client_to_screen(&pinned.client, pinned.x, pinned.y)?;
    ensure!(
        pinned.screen_x == expected_screen_x && pinned.screen_y == expected_screen_y,
        "workstation pinned pointer conversion is inconsistent"
    );
    validate_eligible_window(&pinned.hit, expected, "pinned pointer target")?;
    ensure!(
        pinned
            .focus
            .capture
            .as_ref()
            .is_none_or(|capture| capture == &pinned.hit),
        "workstation pinned mouse capture differs from the pointer target"
    );
    ensure!(
        fresh.client == pinned.client,
        "workstation target client geometry changed while pinned"
    );
    ensure!(
        fresh.screen_x == pinned.screen_x && fresh.screen_y == pinned.screen_y,
        "workstation pointer conversion changed while pinned"
    );
    let fresh_hit = fresh
        .hit
        .as_ref()
        .context("workstation pointer hit-test is unavailable")?;
    ensure!(
        fresh_hit == &pinned.hit,
        "workstation pointer target control changed while pinned"
    );
    Ok(())
}

fn observe_stable_with<T: PartialEq>(
    mut observe: impl FnMut() -> Result<T>,
    mut validate: impl FnMut(&T) -> Result<()>,
) -> Result<T> {
    let first = observe()?;
    validate(&first)?;
    let second = observe()?;
    validate(&second)?;
    ensure_observation_stable(&first, &second)?;
    Ok(second)
}

fn ensure_observation_stable<T: PartialEq>(first: &T, second: &T) -> Result<()> {
    ensure!(
        first == second,
        "workstation target observation changed during check"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::{DisplayEvidence, WindowDesktopEvidence, WindowProcessEvidence};
    use super::*;
    use windows::Win32::{
        System::Threading::PROTECTION_LEVEL_NONE,
        UI::WindowsAndMessaging::{MONITORINFOF_PRIMARY, WDA_NONE},
    };

    const PID: u32 = 5050;
    const HANDLE: usize = 0x1000;
    const CHILD: usize = 0x1100;

    #[test]
    fn fallback_requires_the_exact_root_and_refuses_an_enabled_owned_window() {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WS_EX_NOACTIVATE, WS_POPUP,
        };
        struct Hidden(HWND);
        impl Drop for Hidden {
            fn drop(&mut self) {
                // SAFETY: this test owns both windows on the creating thread.
                unsafe {
                    let _ = DestroyWindow(self.0);
                }
            }
        }
        let create = |owner: Option<HWND>| {
            // SAFETY: neither static window is shown or activated. The owner
            // stays alive until after the popup has been destroyed.
            Hidden(unsafe {
                CreateWindowExW(
                    WS_EX_NOACTIVATE,
                    windows::core::w!("STATIC"),
                    None,
                    WS_POPUP,
                    0,
                    0,
                    8,
                    8,
                    owner,
                    None,
                    None,
                    None,
                )
                .unwrap()
            })
        };
        // SAFETY: no inputs or resource ownership.
        let thread = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
        let root = create(None);
        assert!(verify_no_enabled_popup(HWND::default(), thread).is_err());
        assert_eq!(verify_no_enabled_popup(root.0, thread).unwrap(), root.0);
        let popup = create(Some(root.0));
        assert!(verify_no_enabled_popup(root.0, thread).is_err());
        drop(popup);
        assert_eq!(verify_no_enabled_popup(root.0, thread).unwrap(), root.0);
    }

    fn valid_evidence() -> WindowEvidence {
        WindowEvidence {
            handle: HANDLE,
            process: WindowProcessEvidence {
                pid: PID,
                protection_level: PROTECTION_LEVEL_NONE.0,
            },
            thread_id: 0x22,
            owner: None,
            class_name: "RubylightTestWindow".into(),
            style: WS_VISIBLE.0,
            ex_style: 0,
            visible: true,
            root: HANDLE,
            cloaked: 0,
            iconic: false,
            desktop: WindowDesktopEvidence {
                name: "Default".into(),
                receives_input: true,
            },
            display_affinity: WDA_NONE.0,
            client: ClientGeometry {
                origin_x: 100,
                origin_y: 120,
                width: 640,
                height: 480,
            },
            dpi: 96,
            display: DisplayEvidence {
                monitor: 0x2000,
                device: r"\\.\DISPLAY1".into(),
                monitor_rect: [0, 0, 1920, 1080],
                work_rect: [0, 0, 1920, 1040],
                flags: MONITORINFOF_PRIMARY,
                dpi_x: 96,
                dpi_y: 96,
            },
        }
    }

    fn valid_observed(handle: usize) -> ObservedWindow {
        ObservedWindow {
            handle,
            root: HANDLE,
            pid: PID,
            thread_id: 0x22,
            enabled: true,
            visible: true,
            iconic: false,
            style: WS_VISIBLE.0,
            ex_style: 0,
            cloaked: 0,
        }
    }

    fn valid_child(handle: usize) -> ObservedWindow {
        ObservedWindow {
            handle,
            root: HANDLE,
            pid: PID,
            thread_id: 0x22,
            enabled: true,
            visible: true,
            iconic: false,
            style: WS_CHILD.0 | WS_VISIBLE.0,
            ex_style: 0,
            cloaked: 0,
        }
    }

    fn valid_focus() -> FocusObservation {
        FocusObservation {
            target: valid_observed(HANDLE),
            foreground: HANDLE,
            active: HANDLE,
            focus: Some(valid_observed(HANDLE)),
            capture: None,
            menu_owner: 0,
            move_size: 0,
            gui_flags: 0,
            last_active_popup: HANDLE,
            enabled_popup: HANDLE,
        }
    }

    fn valid_pointer() -> PointerObservation {
        let client = valid_evidence().client;
        let (screen_x, screen_y) = client_to_screen(&client, 10, 20).unwrap();
        PointerObservation {
            focus: valid_focus(),
            client,
            screen_x,
            screen_y,
            hit: Some(valid_observed(HANDLE)),
        }
    }

    #[test]
    fn valid_keyboard_and_pointer_targets_pass() {
        let expected = valid_evidence();
        let focus = valid_focus();
        validate_focus_observation(&expected, &focus).unwrap();

        let mut child_focus = focus.clone();
        child_focus.focus = Some(valid_child(CHILD));
        validate_focus_observation(&expected, &child_focus).unwrap();

        let mut child_capture = focus.clone();
        child_capture.capture = Some(valid_child(CHILD + 1));
        validate_focus_observation(&expected, &child_capture).unwrap();

        let pointer = valid_pointer();
        validate_pointer_observation(&expected, 10, 20, &pointer).unwrap();

        let mut child_hit = pointer.clone();
        child_hit.hit = Some(valid_child(CHILD + 2));
        validate_pointer_observation(&expected, 10, 20, &child_hit).unwrap();
    }

    #[test]
    fn keyboard_refuses_inexact_or_unsafe_target_state() {
        let expected = valid_evidence();
        let base = valid_focus();
        validate_focus_observation(&expected, &base).unwrap();
        let mut cases: Vec<(&str, FocusObservation)> = Vec::new();

        let mut observation = base.clone();
        observation.target.handle = CHILD;
        cases.push(("changed target handle", observation));
        let mut observation = base.clone();
        observation.target.root = CHILD;
        cases.push(("changed target root", observation));
        let mut observation = base.clone();
        observation.target.pid = PID + 1;
        cases.push(("changed target pid", observation));
        let mut observation = base.clone();
        observation.target.thread_id = 0x23;
        cases.push(("changed target thread", observation));
        let mut observation = base.clone();
        observation.target.enabled = false;
        cases.push(("disabled target", observation));
        let mut observation = base.clone();
        observation.target.visible = false;
        cases.push(("hidden target", observation));
        let mut observation = base.clone();
        observation.target.iconic = true;
        cases.push(("minimized target", observation));
        let mut observation = base.clone();
        observation.target.cloaked = 1;
        cases.push(("cloaked target", observation));
        let mut observation = base.clone();
        observation.target.style = WS_VISIBLE.0 | WS_DISABLED.0;
        cases.push(("disabled target style", observation));
        let mut observation = base.clone();
        observation.target.style = WS_VISIBLE.0 | WS_CHILD.0;
        cases.push(("child target style", observation));
        let mut observation = base.clone();
        observation.target.ex_style = 1;
        cases.push(("changed target ex style", observation));
        let mut observation = base.clone();
        observation.foreground = 0;
        cases.push(("missing foreground", observation));
        let mut observation = base.clone();
        observation.foreground = CHILD;
        cases.push(("other foreground", observation));
        let mut observation = base.clone();
        observation.active = CHILD;
        cases.push(("other active", observation));
        let mut observation = base.clone();
        observation.menu_owner = CHILD;
        cases.push(("active menu owner", observation));
        let mut observation = base.clone();
        observation.move_size = CHILD;
        cases.push(("active move-size", observation));
        for (label, flag) in [
            ("menu mode", GUI_INMENUMODE.0),
            ("move-size mode", GUI_INMOVESIZE.0),
            ("popup menu mode", GUI_POPUPMENUMODE.0),
            ("system menu mode", GUI_SYSTEMMENUMODE.0),
        ] {
            let mut observation = base.clone();
            observation.gui_flags = flag;
            cases.push((label, observation));
        }
        let mut observation = base.clone();
        observation.last_active_popup = CHILD;
        cases.push(("active owned popup", observation));
        let mut observation = base.clone();
        observation.enabled_popup = CHILD;
        cases.push(("enabled owned popup", observation));
        let mut observation = base.clone();
        observation.last_active_popup = 0;
        cases.push(("missing active popup identity", observation));
        let mut observation = base.clone();
        observation.focus = None;
        cases.push(("missing focus", observation));

        for (label, focus) in [
            ("disabled focus", {
                let mut window = valid_child(CHILD);
                window.enabled = false;
                window
            }),
            ("hidden focus", {
                let mut window = valid_child(CHILD);
                window.visible = false;
                window
            }),
            ("foreign focus root", {
                let mut window = valid_child(CHILD);
                window.root = CHILD;
                window
            }),
            ("foreign focus pid", {
                let mut window = valid_child(CHILD);
                window.pid = PID + 1;
                window
            }),
            ("foreign focus thread", {
                let mut window = valid_child(CHILD);
                window.thread_id = 0x23;
                window
            }),
            ("non-child focus", {
                let mut window = valid_child(CHILD);
                window.style = WS_VISIBLE.0;
                window
            }),
        ] {
            let mut observation = base.clone();
            observation.focus = Some(focus);
            cases.push((label, observation));
        }

        for (label, capture) in [
            ("foreign capture root", {
                let mut window = valid_child(CHILD);
                window.root = CHILD;
                window
            }),
            ("foreign capture pid", {
                let mut window = valid_child(CHILD);
                window.pid = PID + 1;
                window
            }),
            ("foreign capture thread", {
                let mut window = valid_child(CHILD);
                window.thread_id = 0x23;
                window
            }),
            ("disabled capture", {
                let mut window = valid_child(CHILD);
                window.enabled = false;
                window
            }),
        ] {
            let mut observation = base.clone();
            observation.capture = Some(capture);
            cases.push((label, observation));
        }

        for (label, observation) in cases {
            assert!(
                validate_focus_observation(&expected, &observation).is_err(),
                "{label}"
            );
        }

        ensure_observation_stable(&base, &base).unwrap();
        let mut changed = base.clone();
        changed.active = CHILD;
        assert!(ensure_observation_stable(&base, &changed).is_err());
        let pointer = valid_pointer();
        let mut changed_pointer = pointer.clone();
        changed_pointer.hit = None;
        assert!(ensure_observation_stable(&pointer, &changed_pointer).is_err());
    }

    #[test]
    fn pointer_refuses_out_of_bounds_conversion_hit_or_focus() {
        let expected = valid_evidence();
        let base = valid_pointer();
        validate_pointer_observation(&expected, 10, 20, &base).unwrap();

        assert!(validate_pointer_observation(&expected, 640, 20, &base).is_err());
        assert!(validate_pointer_observation(&expected, 10, 480, &base).is_err());
        assert!(validate_pointer_observation(&expected, u32::MAX, u32::MAX, &base).is_err());
        assert!(validate_pointer_observation(&expected, 0, 0, &base).is_err());

        let mut cases: Vec<(&str, PointerObservation)> = Vec::new();
        let mut observation = base.clone();
        observation.focus.capture = Some(valid_child(CHILD));
        cases.push(("an eligible sibling holds capture", observation));
        let mut observation = base.clone();
        observation.screen_x += 1;
        cases.push(("changed converted screen x", observation));
        let mut observation = base.clone();
        observation.screen_y += 1;
        cases.push(("changed converted screen y", observation));
        let mut observation = base.clone();
        observation.client.origin_x += 1;
        cases.push(("changed client origin", observation));
        let mut observation = base.clone();
        observation.client.width += 1;
        cases.push(("changed client width", observation));
        let mut observation = base.clone();
        observation.hit = None;
        cases.push(("missing hit target", observation));

        let mut observation = base.clone();
        observation.focus.foreground = CHILD;
        cases.push(("changed foreground during pointer check", observation));

        for (label, hit) in [
            ("foreign hit root", {
                let mut window = valid_child(CHILD);
                window.root = CHILD;
                window
            }),
            ("overlay hit root", {
                let mut window = valid_observed(CHILD);
                window.root = CHILD;
                window
            }),
            ("foreign hit pid", {
                let mut window = valid_child(CHILD);
                window.pid = PID + 1;
                window
            }),
            ("foreign hit thread", {
                let mut window = valid_child(CHILD);
                window.thread_id = 0x23;
                window
            }),
            ("disabled hit target", {
                let mut window = valid_child(CHILD);
                window.enabled = false;
                window
            }),
            ("hidden hit target", {
                let mut window = valid_child(CHILD);
                window.visible = false;
                window
            }),
            ("minimized hit target", {
                let mut window = valid_child(CHILD);
                window.iconic = true;
                window
            }),
            ("cloaked hit target", {
                let mut window = valid_child(CHILD);
                window.cloaked = 1;
                window
            }),
            ("non-child hit target", {
                let mut window = valid_child(CHILD);
                window.style = WS_VISIBLE.0;
                window
            }),
        ] {
            let mut observation = base.clone();
            observation.hit = Some(hit);
            cases.push((label, observation));
        }

        for (label, observation) in cases {
            assert!(
                validate_pointer_observation(&expected, 10, 20, &observation).is_err(),
                "{label}"
            );
        }
    }

    #[test]
    fn pointer_conversion_rejects_overflow_and_malformed_bounds() {
        let negative = ClientGeometry {
            origin_x: -1920,
            origin_y: -120,
            width: 1920,
            height: 120,
        };
        assert_eq!(client_to_screen(&negative, 0, 0).unwrap(), (-1920, -120));
        assert_eq!(client_to_screen(&negative, 1919, 119).unwrap(), (-1, -1));
        assert!(client_to_screen(&negative, 1920, 0).is_err());

        let edge = ClientGeometry {
            origin_x: i32::MAX - 1,
            origin_y: i32::MAX - 1,
            width: 2,
            height: 2,
        };
        assert_eq!(client_to_screen(&edge, 1, 1).unwrap(), (i32::MAX, i32::MAX));
        assert!(client_to_screen(&edge, 2, 0).is_err());

        for client in [
            ClientGeometry {
                origin_x: i32::MAX,
                origin_y: 0,
                width: 2,
                height: 1,
            },
            ClientGeometry {
                origin_x: 0,
                origin_y: 0,
                width: u32::MAX,
                height: 10,
            },
            ClientGeometry {
                origin_x: 0,
                origin_y: 0,
                width: 0,
                height: 10,
            },
            ClientGeometry {
                origin_x: 0,
                origin_y: i32::MAX,
                width: 1,
                height: 2,
            },
        ] {
            assert!(client_to_screen(&client, 0, 0).is_err());
        }
    }

    #[test]
    fn guard_errors_do_not_echo_window_identifiers() {
        let mut expected = valid_evidence();
        expected.process.pid = 0x2468_1357;
        let mut focus = valid_focus();
        focus.target.pid = expected.process.pid;
        if let Some(window) = focus.focus.as_mut() {
            window.pid = expected.process.pid;
        }
        focus.foreground = 0x9999_8888;
        let error = validate_focus_observation(&expected, &focus)
            .unwrap_err()
            .to_string();
        assert!(!error.contains("2468"));
        assert!(!error.contains("1357"));
        assert!(!error.contains("9999"));
        assert!(!error.contains("8888"));
    }

    #[test]
    fn keyboard_pin_requires_exact_focus_and_capture_identity() {
        let expected = valid_evidence();
        let root_focus = valid_focus();
        let pinned_root = PinnedFocus::from_observation(&expected, &root_focus).unwrap();
        validate_pinned_focus(&expected, &pinned_root, &root_focus).unwrap();

        // Caret blinking (outside ACTIVE_GUI_FLAGS) must not break a held pin.
        let mut caret_blink = root_focus.clone();
        caret_blink.gui_flags = 1;
        validate_pinned_focus(&expected, &pinned_root, &caret_blink).unwrap();

        let mut child_a_focus = valid_focus();
        child_a_focus.focus = Some(valid_child(CHILD));
        child_a_focus.capture = Some(valid_child(CHILD + 1));
        let pinned_child = PinnedFocus::from_observation(&expected, &child_a_focus).unwrap();
        validate_pinned_focus(&expected, &pinned_child, &child_a_focus).unwrap();

        let mut root_cases: Vec<(&str, FocusObservation)> = Vec::new();
        let mut moved_to_child = root_focus.clone();
        moved_to_child.focus = Some(valid_child(CHILD));
        root_cases.push(("focus moved from root to child control", moved_to_child));
        let mut gained_root_capture = root_focus.clone();
        gained_root_capture.capture = Some(valid_observed(HANDLE));
        root_cases.push(("capture changed from none to root", gained_root_capture));
        let mut gained_child_capture = root_focus.clone();
        gained_child_capture.capture = Some(valid_child(CHILD));
        root_cases.push(("capture changed from none to child", gained_child_capture));
        let mut changed_thread = root_focus.clone();
        changed_thread.target.thread_id = 0x23;
        root_cases.push(("target thread changed", changed_thread));
        let mut changed_fg = root_focus.clone();
        changed_fg.foreground = CHILD;
        root_cases.push(("foreground changed", changed_fg));
        let mut menu_mode = root_focus.clone();
        menu_mode.gui_flags = GUI_INMENUMODE.0;
        root_cases.push(("entered menu mode", menu_mode));
        for (label, fresh) in root_cases {
            assert!(
                validate_pinned_focus(&expected, &pinned_root, &fresh).is_err(),
                "{label}"
            );
        }

        let mut child_cases: Vec<(&str, FocusObservation)> = Vec::new();
        let mut moved_to_sibling = child_a_focus.clone();
        moved_to_sibling.focus = Some(valid_child(CHILD + 2));
        child_cases.push(("focus moved to sibling child control", moved_to_sibling));
        let mut moved_to_root = child_a_focus.clone();
        moved_to_root.focus = Some(valid_observed(HANDLE));
        child_cases.push(("focus moved from child control to root", moved_to_root));
        let mut focus_style_changed = child_a_focus.clone();
        if let Some(window) = focus_style_changed.focus.as_mut() {
            window.ex_style = 1;
        }
        child_cases.push(("focused child ex_style changed", focus_style_changed));
        let mut lost_capture = child_a_focus.clone();
        lost_capture.capture = None;
        child_cases.push(("capture changed from child to none", lost_capture));
        let mut capture_to_sibling = child_a_focus.clone();
        capture_to_sibling.capture = Some(valid_child(CHILD + 3));
        child_cases.push(("capture changed to sibling child", capture_to_sibling));
        let mut capture_to_root = child_a_focus.clone();
        capture_to_root.capture = Some(valid_observed(HANDLE));
        child_cases.push(("capture changed from child to root", capture_to_root));
        let mut capture_style_changed = child_a_focus.clone();
        if let Some(window) = capture_style_changed.capture.as_mut() {
            window.ex_style = 1;
        }
        child_cases.push(("captured child ex_style changed", capture_style_changed));
        for (label, fresh) in child_cases {
            assert!(
                validate_pinned_focus(&expected, &pinned_child, &fresh).is_err(),
                "{label}"
            );
        }

        // Corrupted pin evidence must also be rejected against expected window.
        let mut bad_pinned = pinned_child.clone();
        bad_pinned.foreground = CHILD;
        assert!(validate_pinned_focus(&expected, &bad_pinned, &child_a_focus).is_err());

        let mut bad_expected = expected.clone();
        bad_expected.thread_id = 0x23;
        assert!(validate_pinned_focus(&bad_expected, &pinned_root, &root_focus).is_err());
    }

    #[test]
    fn moving_pointer_keeps_the_original_control_and_capture() {
        let expected = valid_evidence();
        let mut sample = valid_pointer();
        sample.hit = Some(valid_child(CHILD));
        let original = PinnedPointer::from_observation(&expected, 10, 20, &sample).unwrap();
        let moved = original.at((11, 23)).unwrap();
        sample.screen_x += 1;
        sample.screen_y += 3;
        assert!(validate_pinned_pointer(&expected, &original, &sample).is_err());
        validate_pinned_pointer(&expected, &moved, &sample).unwrap();
        sample.hit = Some(valid_child(CHILD + 1));
        assert!(validate_pinned_pointer(&expected, &moved, &sample).is_err());
        sample.hit = Some(valid_child(CHILD));
        sample.focus.capture = sample.hit.clone();
        assert!(validate_pinned_pointer(&expected, &moved, &sample).is_err());
        assert!(moved.at((u32::MAX, 23)).is_err());
    }

    #[test]
    fn pointer_pin_requires_exact_hit_focus_and_capture_identity() {
        let expected = valid_evidence();
        let root_pointer = valid_pointer();
        let pinned_root =
            PinnedPointer::from_observation(&expected, 10, 20, &root_pointer).unwrap();
        validate_pinned_pointer(&expected, &pinned_root, &root_pointer).unwrap();

        let mut child_pointer = valid_pointer();
        child_pointer.focus.focus = Some(valid_child(CHILD));
        child_pointer.hit = Some(valid_child(CHILD + 1));
        child_pointer.focus.capture = Some(valid_child(CHILD + 1));
        let pinned_child =
            PinnedPointer::from_observation(&expected, 10, 20, &child_pointer).unwrap();
        validate_pinned_pointer(&expected, &pinned_child, &child_pointer).unwrap();

        let mut root_cases: Vec<(&str, PointerObservation)> = Vec::new();
        let mut hit_child = root_pointer.clone();
        hit_child.hit = Some(valid_child(CHILD));
        root_cases.push(("pointer hit moved from root to child", hit_child));
        let mut gained_same_capture = root_pointer.clone();
        gained_same_capture.focus.capture = Some(valid_observed(HANDLE));
        root_cases.push(("capture changed from none to hit root", gained_same_capture));
        let mut focus_to_child = root_pointer.clone();
        focus_to_child.focus.focus = Some(valid_child(CHILD));
        root_cases.push(("focus moved to child while pointer pinned", focus_to_child));
        for (label, fresh) in root_cases {
            assert!(
                validate_pinned_pointer(&expected, &pinned_root, &fresh).is_err(),
                "{label}"
            );
        }

        let mut child_cases: Vec<(&str, PointerObservation)> = Vec::new();
        let mut hit_sibling = child_pointer.clone();
        hit_sibling.hit = Some(valid_child(CHILD + 2));
        hit_sibling.focus.capture = Some(valid_child(CHILD + 2));
        child_cases.push((
            "pointer hit and capture moved to sibling child",
            hit_sibling,
        ));
        let mut hit_root = child_pointer.clone();
        hit_root.hit = Some(valid_observed(HANDLE));
        hit_root.focus.capture = Some(valid_observed(HANDLE));
        child_cases.push(("pointer hit and capture moved to root", hit_root));
        let mut hit_style_changed = child_pointer.clone();
        if let Some(window) = hit_style_changed.hit.as_mut() {
            window.ex_style = 1;
        }
        if let Some(window) = hit_style_changed.focus.capture.as_mut() {
            window.ex_style = 1;
        }
        child_cases.push(("pointer hit control ex_style changed", hit_style_changed));
        let mut lost_capture = child_pointer.clone();
        lost_capture.focus.capture = None;
        child_cases.push(("capture released while pointer pinned", lost_capture));
        let mut focus_changed = child_pointer.clone();
        focus_changed.focus.focus = Some(valid_child(CHILD + 3));
        child_cases.push((
            "focus moved to sibling child during pointer pin",
            focus_changed,
        ));
        let mut moved_client = child_pointer.clone();
        moved_client.client.origin_x += 1;
        moved_client.screen_x += 1;
        child_cases.push(("client origin changed while pointer pinned", moved_client));
        let mut missing_hit = child_pointer.clone();
        missing_hit.hit = None;
        child_cases.push(("pointer hit disappeared while pinned", missing_hit));
        for (label, fresh) in child_cases {
            assert!(
                validate_pinned_pointer(&expected, &pinned_child, &fresh).is_err(),
                "{label}"
            );
        }

        let mut bad_pinned = pinned_child.clone();
        bad_pinned.focus.capture = Some(valid_child(CHILD + 4));
        assert!(validate_pinned_pointer(&expected, &bad_pinned, &child_pointer).is_err());
    }

    #[test]
    fn focus_pin_permanently_refuses_after_change_or_error() {
        let expected = valid_evidence();
        let focus = valid_focus();
        let guard = PinGuard::new(PinnedTarget::keyboard(&expected, &focus).unwrap());

        // Repeated identical stable observations succeed while pinned state holds.
        for _ in 0..2 {
            guard
                .recheck_with(|target| match target {
                    PinnedTarget::Keyboard(pinned) => observe_stable_with(
                        || Ok(focus.clone()),
                        |obs| validate_pinned_focus(&expected, pinned, obs),
                    )
                    .map(|_| ()),
                    PinnedTarget::Pointer(_) => unreachable!(),
                })
                .unwrap();
        }

        // Moving focus to a child inside the same root fails and permanently retires the pin.
        let mut moved = focus.clone();
        moved.focus = Some(valid_child(CHILD));
        assert!(
            guard
                .recheck_with(|target| match target {
                    PinnedTarget::Keyboard(pinned) => {
                        validate_pinned_focus(&expected, pinned, &moved)
                    }
                    PinnedTarget::Pointer(_) => unreachable!(),
                })
                .is_err()
        );

        // Even after focus returns to the original control, the retired pin refuses
        // permanently without running another observation.
        let mut ran = false;
        let retired = guard.recheck_with(|_| {
            ran = true;
            Ok(())
        });
        assert!(retired.is_err());
        assert!(!ran);

        // Pointer pin permanently retires on a second-sample change.
        let pointer = valid_pointer();
        let pointer_guard =
            PinGuard::new(PinnedTarget::pointer(&expected, 10, 20, &pointer).unwrap());
        let mut changed_hit = pointer.clone();
        changed_hit.hit = Some(valid_child(CHILD));
        let mut step = 0usize;
        let second_changed = pointer_guard.recheck_with(|target| match target {
            PinnedTarget::Pointer(pinned) => observe_stable_with(
                || {
                    step += 1;
                    Ok(if step == 1 {
                        pointer.clone()
                    } else {
                        changed_hit.clone()
                    })
                },
                |obs| validate_pinned_pointer(&expected, pinned, obs),
            )
            .map(|_| ()),
            PinnedTarget::Keyboard(_) => unreachable!(),
        });
        assert!(second_changed.is_err());
        assert!(pointer_guard.recheck_with(|_| Ok(())).is_err());

        // Pin permanently retires if two otherwise-valid observations disagree.
        let unstable_guard = PinGuard::new(PinnedTarget::keyboard(&expected, &focus).unwrap());
        let mut caret_blink = focus.clone();
        caret_blink.gui_flags = 1;
        let mut sample = 0usize;
        let unstable = unstable_guard.recheck_with(|target| match target {
            PinnedTarget::Keyboard(pinned) => observe_stable_with(
                || {
                    sample += 1;
                    Ok(if sample == 1 {
                        focus.clone()
                    } else {
                        caret_blink.clone()
                    })
                },
                |obs| validate_pinned_focus(&expected, pinned, obs),
            )
            .map(|_| ()),
            PinnedTarget::Pointer(_) => unreachable!(),
        });
        assert!(unstable.is_err());
        assert!(unstable_guard.recheck_with(|_| Ok(())).is_err());

        let error_guard = PinGuard::new(PinnedTarget::keyboard(&expected, &focus).unwrap());
        assert!(
            error_guard
                .recheck_with(|_| anyhow::bail!("simulated observation failure"))
                .is_err()
        );
        assert!(error_guard.recheck_with(|_| Ok(())).is_err());
    }

    #[test]
    fn pin_errors_do_not_echo_window_identifiers() {
        let mut expected = valid_evidence();
        expected.process.pid = 0x2468_1357;
        expected.handle = 0x7777_6666;
        expected.root = expected.handle;
        expected.thread_id = 0x3333_4444;

        let mut base = valid_focus();
        base.target.handle = expected.handle;
        base.target.root = expected.handle;
        base.target.pid = expected.process.pid;
        base.target.thread_id = expected.thread_id;
        base.foreground = expected.handle;
        base.active = expected.handle;
        base.last_active_popup = expected.handle;
        base.enabled_popup = expected.handle;
        base.focus = Some(base.target.clone());

        let pinned = PinnedFocus::from_observation(&expected, &base).unwrap();
        let mut moved = base.clone();
        let mut child = valid_child(0x9999_8888);
        child.root = expected.handle;
        child.pid = expected.process.pid;
        child.thread_id = expected.thread_id;
        moved.focus = Some(child.clone());

        let mut captured = base.clone();
        captured.capture = Some(child.clone());

        let mut pointer = valid_pointer();
        pointer.focus = base.clone();
        pointer.hit = Some(base.target.clone());
        let pinned_pointer = PinnedPointer::from_observation(&expected, 10, 20, &pointer).unwrap();
        let mut moved_hit = pointer.clone();
        moved_hit.hit = Some(child);

        let guard = PinGuard::new(PinnedTarget::Keyboard(pinned.clone()));
        let _ = guard.recheck_with(|_| anyhow::bail!("failed"));

        for error in [
            validate_pinned_focus(&expected, &pinned, &moved)
                .unwrap_err()
                .to_string(),
            validate_pinned_focus(&expected, &pinned, &captured)
                .unwrap_err()
                .to_string(),
            validate_pinned_pointer(&expected, &pinned_pointer, &moved_hit)
                .unwrap_err()
                .to_string(),
            guard.recheck_with(|_| Ok(())).unwrap_err().to_string(),
        ] {
            for needle in [
                "2468", "1357", "7777", "6666", "3333", "4444", "9999", "8888",
            ] {
                assert!(!error.contains(needle), "{error}");
            }
        }
    }
}
