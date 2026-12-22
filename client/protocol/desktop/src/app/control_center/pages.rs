//! The Control Center's pages over a stream: a module's cards (`stream_menu::cards`), the bitrate
//! in its wide card with the stream's quality rows under it, the rows the 6.x menu kept one level
//! down, and the pages a card opens (the shortcuts, their editor, the PC's commands and the
//! question before a way out). Every action is the one the 6.x stream menu ran; what changed is
//! where it stands.

use nightjar_desktop_ui::ui::control_center::DrawerTab;
use nightjar_desktop_ui::ui::control_center_cards as cards;
use nightjar_policy::control_center::{Dock, Module};
use nightjar_policy::stream_menu::{Cell, Hotkey};

use super::*;

/// Reconnect, on Power and under a problem a reconnect solves.
fn reconnect_row(ui: &mut egui::Ui, s: &mut Streaming) {
    if menu_style::action(ui, glyphs::Icon::Reconnect, tr("Reconnect"), None).clicked() {
        s.exit = Some(Exit::Reconnect);
    }
}

/// What a page needs of the app while it draws, and what it asks for.
pub(super) struct Host<'a> {
    pub(super) ctx: &'a egui::Context,
    pub(super) window: *mut SDL_Window,
    pub(super) renderer_name: &'a str,
    pub(super) s: &'a mut Streaming,
    pub(super) pads: &'a mut Gamepads,
    pub(super) shortcuts: &'a mut shortcuts::Shortcuts,
    pub(super) command_focus: &'a mut Option<egui::Id>,
    pub(super) controller_audio: &'a mut overlay::ControllerAudioCache,
    pub(super) session_page_requested: &'a mut bool,
    /// Offered host update version for the streaming PC, if `Feature::HostUpdate` is supported.
    pub(super) host_update: Option<&'a str>,
    /// Set to true when the player confirms installing the host update from the Control Center.
    pub(super) install_host_update: &'a mut bool,
    /// On-screen virtual gamepad layout editor state.
    pub(super) osc_editor: &'a mut ui::onscreen_pad::EditorState,
    /// Translucent On-Screen PC Keyboard overlay state.
    pub(super) pc_keyboard: &'a mut ui::pc_keyboard::PcKeyboardState,
    /// Deferred request to open the system soft keyboard after closing Control Center.
    pub(super) open_soft_keyboard: &'a mut bool,
    /// Async in-stream Privacy Curtain control (`Feature::PrivacyCurtain`).
    pub(super) privacy_curtain: &'a mut overlay::PrivacyCurtainControl,
    /// Async in-stream Monitor Switcher control (`Feature::MonitorSwitch`).
    pub(super) monitor_switch: &'a mut overlay::MonitorSwitchControl,
    /// Armed when Screenshot tile is clicked so capture runs on the next clean video frame.
    pub(super) screenshot_after_menu: &'a mut bool,
    /// The page to show from the next frame on.
    pub(super) next: Option<stream_menu::Page>,
    /// The module to turn to.
    pub(super) select: Option<Module>,
    /// A shortcut was saved or deleted.
    pub(super) shortcuts_changed: bool,
    /// The bitrate slider was drawn this frame.
    pub(super) slider_drawn: bool,
    /// The controller audio fold body ran this frame.
    pub(super) audio_fold_drawn: bool,
}

/// The drawer supplies the active page and the current device's Back hint.
pub(super) struct Input<'a> {
    pub(super) dock: &'a Dock,
    pub(super) tab: DrawerTab,
    pub(super) page: &'a mut Page,
    pub(super) pressed: Option<Hotkey>,
    pub(super) focus_first: bool,
    pub(super) back: Option<&'a str>,
}

/// The menu reads only the names and shortcuts it can show. A selection is handed back
/// to the live host for I/O after the controls have handled the input.
pub(super) struct Controls<'a> {
    pub(super) platform: nightjar_policy::http::HostPlatform,
    pub(super) shortcuts: &'a mut shortcuts::Shortcuts,
    pub(super) commands: &'a [String],
    pub(super) command_focus: &'a mut Option<egui::Id>,
    pub(super) pending_command: &'a mut Option<usize>,
}

#[derive(Debug)]
pub(super) enum Choice {
    Stay,
    Open(stream_menu::Page),
    Card(stream_menu::Chosen),
    Run(usize),
    Send(shortcuts::Shortcut),
    Saved,
    InstallUpdate,
}

impl Controls<'_> {
    pub(super) fn page(&mut self, ui: &mut egui::Ui, input: Input<'_>) -> Choice {
        let Input {
            dock,
            tab,
            page,
            pressed,
            focus_first,
            back,
        } = input;
        use stream_menu::{Chosen, Edited, ShortcutChoice};

        let choice = match page {
            Page::Grid => {
                let chosen = stream_menu::tab_cards_for_platform(
                    ui,
                    dock,
                    tab,
                    self.shortcuts,
                    pressed,
                    focus_first,
                    self.platform,
                );
                // A pointer activation does not give the card keyboard focus. Remember the
                // actual opener before the drawer falls back to focusing the active tab.
                if let Some(Chosen::Tile(
                    id @ ("shortcuts" | "server_commands" | "native_page" | "party_mix"),
                )) = chosen
                {
                    ui.ctx()
                        .memory_mut(|m| m.request_focus(stream_menu::card_id(id)));
                }
                return match chosen {
                    Some(Chosen::Tile("shortcuts")) => Choice::Open(Page::Shortcuts),
                    Some(Chosen::Tile("server_commands")) => Choice::Open(Page::Commands),
                    Some(chosen) => Choice::Card(chosen),
                    None => Choice::Stay,
                };
            }
            Page::Confirm(_) | Page::ConfirmDisconnect => unreachable!("answered by the drawer"),
            Page::ConfirmUpdateHost { version } => {
                return match stream_menu::confirm_update_host(ui, version, focus_first) {
                    Some(true) => Choice::InstallUpdate,
                    Some(false) => Choice::Open(Page::Grid),
                    None => Choice::Stay,
                };
            }
            Page::Shortcuts => match stream_menu::shortcuts_page_for_platform(
                ui,
                self.shortcuts,
                focus_first,
                self.platform,
            ) {
                Some(ShortcutChoice::Send(shortcut)) => Choice::Send(shortcut),
                Some(ShortcutChoice::Edit(index)) => Choice::Open(Page::Editor(
                    stream_menu::Draft::edit(&self.shortcuts.data[index]),
                )),
                Some(ShortcutChoice::Add) => {
                    Choice::Open(Page::Editor(stream_menu::Draft::default()))
                }
                None => Choice::Stay,
            },
            Page::Editor(draft) => match stream_menu::editor_for_platform(
                ui,
                draft,
                self.shortcuts,
                focus_first,
                self.platform,
            ) {
                Edited::Stay => Choice::Stay,
                Edited::Changed => Choice::Saved,
                Edited::Cancel => Choice::Open(Page::Shortcuts),
            },
            Page::Commands => self.commands(ui, focus_first),
            Page::PartyAudio => Choice::Stay,
        };
        ui.add_space(theme::space::M);
        if menu_style::action_keys(ui, glyphs::Icon::Back, tr("Back"), back).clicked() {
            super::back(page, self.pending_command).map_or(Choice::Stay, Choice::Open)
        } else {
            choice
        }
    }

    fn commands(&mut self, ui: &mut egui::Ui, focus_first: bool) -> Choice {
        if let Some(index) = *self.pending_command {
            menu_style::text_block(ui, &trf("Run ‘{}’ on the PC?", &[&self.commands[index]]));
            ui.add_space(theme::space::M);
            let width = ((ui.available_width() - menu_style::TILE_GAP) / 2.0).floor();
            return ui
                .horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = menu_style::TILE_GAP;
                    let cancel = menu_style::exit_button(
                        ui,
                        width,
                        glyphs::Icon::Back,
                        tr("Cancel"),
                        None,
                        ui::Tone::Quiet,
                    );
                    let run = menu_style::exit_button(
                        ui,
                        width,
                        glyphs::Icon::Terminal,
                        tr("Run command"),
                        None,
                        ui::Tone::Quiet,
                    );
                    if focus_first {
                        cancel.request_focus();
                    }
                    if run.clicked() || cancel.clicked() {
                        *self.pending_command = None;
                    }
                    if run.clicked() {
                        Choice::Run(index)
                    } else {
                        Choice::Stay
                    }
                })
                .inner;
        }
        let restore = self.command_focus.take();
        let mut focus = focus_first && restore.is_none();
        for (index, name) in self
            .commands
            .iter()
            .enumerate()
            .filter(|(_, name)| !name.is_empty())
        {
            let response = menu_style::action(ui, glyphs::Icon::Terminal, name, None);
            if focus || restore == Some(response.id) {
                response.request_focus();
                focus = false;
            }
            if response.clicked() {
                *self.command_focus = Some(response.id);
                *self.pending_command = Some(index);
                ui.ctx()
                    .memory_mut(|m| m.surrender_focus(m.focused().unwrap_or(egui::Id::NULL)));
            }
        }
        Choice::Stay
    }
}

impl Host<'_> {
    pub(super) fn page(&mut self, ui: &mut egui::Ui, input: Input<'_>) {
        let (dock, tab, on_module) = (input.dock, input.tab, *input.page == Page::Grid);
        if *input.page == Page::PartyAudio {
            self.party_audio(ui, input.focus_first);
        }
        if on_module
            && tab == DrawerTab::Quick
            && let Some(notice) = self.s.launch_notice()
        {
            cards::notice_row(ui, notice);
            ui.add_space(cards::GAP);
        }
        if on_module && tab == DrawerTab::Quick {
            self.problems(ui);
        }
        let choice = Controls {
            platform: self.s.facts.host_platform,
            shortcuts: self.shortcuts,
            commands: &self.s.facts.server_commands,
            pending_command: &mut self.s.pending_command,
            command_focus: self.command_focus,
        }
        .page(ui, input);
        match choice {
            Choice::Stay => {}
            Choice::Open(next) => self.next = Some(next),
            Choice::Card(chosen) => self.chosen(Some(chosen)),
            Choice::Run(index) => self.s.server_command(index),
            Choice::Send(shortcut) => {
                self.s.toggle_menu(self.window, self.pads);
                self.s.send_shortcut(&shortcut);
            }
            Choice::Saved => {
                self.shortcuts_changed = true;
                self.next = Some(Page::Shortcuts);
            }
            Choice::InstallUpdate => {
                *self.install_host_update = true;
                self.s.exit = Some(Exit::User);
                self.next = Some(Page::Grid);
            }
        }
        if on_module {
            self.tab_page(ui, dock, tab);
        }
    }

    /// What this device and the PC say is wrong with the stream right now, each in a line, with
    /// Reconnect under them where a reconnect helps. A line goes with its cause: this device's at
    /// once, the PC's with its next answer.
    fn problems(&mut self, ui: &mut egui::Ui) {
        use nightjar_desktop_ui::ui::doctor_card::copy;
        for text in self.s.problems_here(self.pads) {
            cards::notice_row(ui, &text);
            ui.add_space(cards::GAP);
        }
        if self.s.controllers_off_here(self.pads).is_some() {
            let words = tr("Turn on controllers for this stream");
            if menu_style::action(ui, Icon::Controller, words, None).clicked() {
                self.s.turn_on_controllers(self.pads);
            }
            ui.add_space(cards::GAP);
        }
        let problems = self.s.pc_problems(self.pads);
        // A still picture draws no frames of its own: the page asks for the next look.
        ui.ctx()
            .request_repaint_after(stream::doctor_v2::PROBLEMS_EVERY);
        for text in problems
            .iter()
            .filter_map(|&problem| copy::problem(problem))
        {
            cards::notice_row(ui, text);
            ui.add_space(cards::GAP);
        }
        if nightjar_policy::stream_problems::reconnect_helps(&problems) {
            reconnect_row(ui, self.s);
            ui.add_space(cards::GAP);
        }
    }

    fn party_audio(&mut self, ui: &mut egui::Ui, focus_first: bool) {
        use nightjar_desktop_ui::ui::party_audio::{self, Action as PartyAction};
        let s = &mut *self.s;
        let actions = party_audio::show(
            ui,
            s.party_audio_state(),
            s.party_audio_loading(),
            s.party_audio_error(),
            focus_first,
        );
        for action in actions {
            match action {
                PartyAction::SetOwnMix {
                    game_volume_pct,
                    voice_volume_pct,
                    ducking,
                    muted,
                    continuous,
                } => {
                    s.set_party_own_mix(
                        game_volume_pct,
                        voice_volume_pct,
                        ducking,
                        muted,
                        continuous,
                    );
                }
                PartyAction::SetGuestSlot {
                    slot_id,
                    muted_for_me,
                    volume_pct,
                    pan,
                    continuous,
                } => {
                    s.set_party_guest_slot(slot_id, muted_for_me, volume_pct, pan, continuous);
                }
                PartyAction::SetHostOutput { couch_mirror } => {
                    s.set_party_host_output(couch_mirror)
                }
            }
        }
    }

    /// A drawer tab's page:
    /// - `Quick`: launch notice, Quick + Clips 2-col cards, live Bitrate slider directly on Quick,
    ///   DVR notes, and Quick rows.
    /// - `Picture`: Picture cards, Bitrate + Quality / Stream Doctor / Stream size controls,
    ///   video encoder load, and Picture rows.
    /// - `Audio`: Audio cards and host/controller audio rows.
    /// - `ControlsPc`: grouped Controller, PC, Guests, and Power cards and rows.
    fn tab_page(&mut self, ui: &mut egui::Ui, dock: &Dock, tab: DrawerTab) {
        let has_cards = tab
            .modules()
            .iter()
            .filter_map(|m| dock.page(*m))
            .flat_map(|p| p.cards.iter())
            .any(|cell| !matches!(cell, Cell::Tile { id, .. } if *id == stream_menu::SLIDER));
        if has_cards {
            ui.add_space(cards::GAP);
        }
        // In-stream Screenshot capture action tile on Quick (alongside Save Clip): closes
        // Control Center FIRST so the captured frame is pure clean game video.
        if tab == DrawerTab::Quick
            && self.s.facts.role != nightjar_core::http::AppRole::InputOnly
            && !self.s.mic_only()
            && nightjar_desktop_ui::device::HAS_FILES
        {
            if draw_screenshot_tile(ui) {
                self.s.toggle_menu(self.window, self.pads);
                *self.screenshot_after_menu = true;
                return;
            }
            ui.add_space(cards::GAP);
        }
        // Live Bitrate slider directly on Quick for one-step access during gameplay.
        if tab == DrawerTab::Quick && self.bitrate_slider_available() {
            let apply = self.bitrate_card(ui);
            if apply {
                self.s.change_rates();
            }
            ui.add_space(cards::GAP);
        }
        // One-tap host update banner on Quick when the streaming PC advertises Feature::HostUpdate.
        if tab == DrawerTab::Quick
            && let Some(version) = self.host_update
        {
            let title = trf("Update host to {}", &[&version]);
            if cards::update_banner(
                ui,
                egui::Id::unique("control-center-host-update"),
                &title,
                tr("Ends stream and restarts the PC’s streaming app"),
            )
            .clicked()
            {
                self.next = Some(stream_menu::Page::ConfirmUpdateHost {
                    version: version.to_owned(),
                });
            }
            ui.add_space(cards::GAP);
        }
        if tab == DrawerTab::Picture {
            // Live Monitor Switcher (gated strictly on Feature::MonitorSwitch and >= 2 eligible displays;
            // failed initial reads surface a retryable error state).
            if self.s.facts.role == nightjar_core::http::AppRole::Stream
                && self
                    .s
                    .plan
                    .info
                    .capabilities
                    .has(nightjar_core::http::Feature::MonitorSwitch)
            {
                if self.monitor_switch.can_show()
                    && let Some(snapshot) = self.monitor_switch.snapshot.clone()
                {
                    if let Some((display_name, friendly_label)) = draw_monitor_switcher_card(
                        ui,
                        &snapshot,
                        self.monitor_switch.switching_to.as_deref(),
                        self.monitor_switch.error.as_deref(),
                    ) && let Some(client) = self.s.host_client()
                    {
                        self.monitor_switch.switch(
                            display_name,
                            friendly_label,
                            client,
                            self.s.shared.waker(),
                        );
                    }
                    ui.add_space(cards::GAP);
                } else if self.monitor_switch.snapshot.is_none()
                    && let Some(err) = self.monitor_switch.error.clone()
                {
                    if draw_monitor_switcher_error_card(ui, self.monitor_switch.loading, &err)
                        && let Some(client) = self.s.host_client()
                    {
                        self.monitor_switch.refresh(client, self.s.shared.waker());
                    }
                    ui.add_space(cards::GAP);
                }
            }
            let has_slider_tile = dock.page(Module::Picture).is_some_and(|p| {
                p.cards
                    .iter()
                    .any(|cell| matches!(cell, Cell::Tile { id, .. } if *id == stream_menu::SLIDER))
            });
            if has_slider_tile {
                self.quality(ui);
                ui.add_space(cards::GAP);
            }
            if let Some(load) = self.s.encoder_load() {
                cards::status_row(ui, glyphs::Icon::Pulse, tr("Video encoder"), &load);
            }
        }
        if tab == DrawerTab::Audio && self.s.local_audio_available() {
            let mut volume = self.s.stream_volume();
            let mut muted = self.s.stream_muted();
            let (vol_changed, mute_changed) =
                draw_stream_volume_section(ui, &mut volume, &mut muted);
            if vol_changed {
                self.s.set_stream_volume(volume);
            }
            if mute_changed {
                self.s.set_stream_muted(muted);
            }
            ui.add_space(cards::GAP);
        }
        // Which controller is which player. A guest's number is the PC's to give.
        if tab == DrawerTab::ControlsPc && !self.s.plan.join && self.s.sends_controllers() {
            let players = self.pads.player_lines();
            for line in &players {
                menu_style::note(ui, line);
            }
            if !players.is_empty() {
                ui.add_space(cards::GAP);
            }
        }
        if tab == DrawerTab::ControlsPc
            && self.s.facts.role == nightjar_core::http::AppRole::Stream
            && self
                .s
                .plan
                .info
                .capabilities
                .has(nightjar_core::http::Feature::PrivacyCurtain)
        {
            match draw_privacy_curtain_card(
                ui,
                self.privacy_curtain.status.as_ref(),
                self.privacy_curtain.loading,
                self.privacy_curtain.toggling,
                self.privacy_curtain.error.as_deref(),
            ) {
                PrivacyCurtainCardAction::Cycle => {
                    if let Some(client) = self.s.host_client() {
                        self.privacy_curtain.cycle(client, self.s.shared.waker());
                    }
                }
                PrivacyCurtainCardAction::Retry => {
                    if let Some(client) = self.s.host_client() {
                        self.privacy_curtain.refresh(client, self.s.shared.waker());
                    }
                }
                PrivacyCurtainCardAction::None => {}
            }
            ui.add_space(cards::GAP);
        }
        if tab == DrawerTab::Quick
            && dock.page(Module::Clips).is_some()
            && let Some(entries) = self.s.dvr_menu()
        {
            let rows = entries.each_ref().map(|e| {
                (
                    e.op,
                    e.label.as_str(),
                    e.detail.as_str(),
                    e.enabled,
                    e.problem,
                )
            });
            stream_menu::dvr::notes(ui, &rows);
        }
        let rows: Vec<&'static str> = tab
            .modules()
            .iter()
            .filter_map(|m| dock.page(*m))
            .flat_map(|p| p.rows.iter().copied())
            // Rendered above as sculpted top-level Obsidian Ruby cards rather than quiet group rows.
            .filter(|id| !matches!(*id, "stream_volume" | "monitor_switch" | "privacy_curtain"))
            .collect();
        if !rows.is_empty() {
            menu_style::group(ui, |ui| {
                for id in rows {
                    self.row(ui, id);
                }
            });
        }
    }

    fn bitrate_slider_available(&self) -> bool {
        let controls = self.s.menu_controls();
        (self.s.facts.runtime_bitrate && controls.http_bitrate)
            || (controls.rate_change && self.s.rate_change.is_some())
    }

    /// Draws the wide Obsidian Ruby live Bitrate slider card; returns true if `change_rates` should run.
    fn bitrate_card(&mut self, ui: &mut egui::Ui) -> bool {
        use glyphs::Icon;
        use nightjar_desktop_ui::stream_overlay_widgets::{bitrate_slider_bar_for, slider_ceiling};
        let s = &mut *self.s;
        let controls = s.menu_controls();
        let http = s.facts.runtime_bitrate && controls.http_bitrate;
        let rate_change = controls.rate_change && s.rate_change.is_some();
        if !http && !rate_change {
            return false;
        }
        let max_kbps = nightjar_policy::bitrate::max_bitrate_kbps(
            s.facts.format & nightjar_core::sdp::VIDEO_FORMAT_MASK_PYROWAVE != 0,
        );
        self.slider_drawn = true;
        let mut apply = false;
        cards::wide(ui, Icon::Gauge, tr("Bitrate"), None, |ui| {
            let ceiling = slider_ceiling(ui.ctx(), max_kbps, s.bitrate_kbps);
            if http
                && bitrate_slider_bar_for(
                    ui,
                    &mut s.bitrate_kbps,
                    ceiling,
                    !s.adaptive_bitrate && !s.bitrate_busy,
                )
            {
                s.set_bitrate();
            }
            if let Some(rates) = s.rate_change.as_mut().filter(|_| rate_change) {
                let (busy, locked) = (rates.menu_busy(), rates.bitrate_locked());
                let ceiling = slider_ceiling(ui.ctx(), max_kbps, rates.menu_kbps);
                apply |=
                    bitrate_slider_bar_for(ui, &mut rates.menu_kbps, ceiling, !busy && !locked);
            }
        });
        // The row stays once pressed and says what it did, so the focus keeps its place.
        if let Some(kept) = s.start_bitrate() {
            let label = match kept {
                stream::StartBitrate::Offered => {
                    tr("Start with this bitrate from now on").to_owned()
                }
                stream::StartBitrate::Kept(kbps) => trf(
                    "The next stream starts with {}",
                    &[&nightjar_desktop_ui::stream_overlay_widgets::bitrate_label(
                        kbps,
                    )],
                ),
            };
            let pressed = menu_style::group(ui, |ui| {
                menu_style::action(ui, Icon::Gauge, &label, None).clicked()
            });
            if pressed {
                s.keep_start_bitrate();
            }
        }
        apply
    }

    /// Runs the card that was chosen, as the 6.x grid ran its tile.
    fn chosen(&mut self, chosen: Option<stream_menu::Chosen>) {
        let (window, s, pads) = (self.window, &mut *self.s, &mut *self.pads);
        match chosen {
            Some(stream_menu::Chosen::Tile(id)) => match id {
                "keyboard" => {
                    s.toggle_menu(window, pads);
                    *self.open_soft_keyboard = true;
                }
                "pc_keyboard" => {
                    s.release_virtual_pad(pads);
                    s.mobile.osc_was_active = false;
                    if self.pc_keyboard.visible {
                        let mut released = Vec::new();
                        self.pc_keyboard.close(&mut released);
                        if !released.is_empty() {
                            let keys: Vec<(u16, bool, u8, u8)> = released
                                .iter()
                                .map(|ev| (ev.vk, ev.down, ev.modifiers, ev.flags))
                                .collect();
                            s.send_pc_keys(&keys);
                        }
                        s.dismiss_text_field();
                        // Closing VK while Control Center is still open preserves the unified
                        // pre-overlay capture state so `toggle_menu` restores it cleanly.
                        s.set_virtual_keyboard_open(window, false);
                        s.toggle_menu(window, pads);
                    } else {
                        self.pc_keyboard.open(false);
                        // Opening VK while Control Center is open keeps the pre-menu capture state
                        // intact; `toggle_menu` closes Control Center while leaving capture off.
                        s.set_virtual_keyboard_open(window, true);
                        s.toggle_menu(window, pads);
                    }
                    s.needs_redraw = true;
                }
                "touch_mode" => {
                    s.settings.touch_mode = s.settings.touch_mode.next();
                    let label = ui::touch_mode_name(s.settings.touch_mode);
                    s.show_toast(trf("Touch input: {}", &[&label]));
                    s.needs_redraw = true;
                }
                "zoom_reset" => {
                    s.mobile.touch_sm.reset_zoom();
                    s.mobile.zoom_scale = 1.0;
                    s.mobile.pan_x = 0.0;
                    s.mobile.pan_y = 0.0;
                    s.needs_redraw = true;
                }
                "onscreen_controls" => {
                    s.toggle_onscreen_controls(pads);
                }
                "controls_layout" => {
                    s.release_virtual_pad(pads);
                    s.mobile.osc_was_active = false;
                    s.toggle_menu(window, pads);
                    self.osc_editor.active = true;
                    s.needs_redraw = true;
                }
                "flip_screen" => {
                    s.settings.flip_screen = !s.settings.flip_screen;
                    s.needs_redraw = true;
                }
                "audio_haptics" => {
                    s.settings.audio_haptics = !s.settings.audio_haptics;
                    s.needs_redraw = true;
                }
                "controller_mouse" => s.toggle_controller_mouse(pads),
                "overlay" => s.overlay_visible = !s.overlay_visible,
                "microphone" => {
                    let muted = !s.microphone_muted;
                    s.mute_microphone(muted, pads);
                }
                // Its card is the slider on Picture: a button given to it turns the page there.
                "bitrate" => self.select = Some(Module::Picture),
                "clipboard_send" => s.clipboard(true),
                "clipboard_receive" => s.clipboard(false),
                "native_page" => *self.session_page_requested = true,
                "suspend_game" | "resume_game" => s.quick_suspend_tile(id),
                // Save clip, then Start / Stop recording; one the host cannot take now says why below.
                "save_clip" | "record" => {
                    if let Some(entries) = s.dvr_menu() {
                        let entry = &entries[usize::from(id == "record")];
                        if entry.enabled {
                            s.dvr_request(entry.op);
                        }
                    }
                }
                "party_mix" => {
                    s.refresh_party_audio();
                    self.next = Some(stream_menu::Page::PartyAudio);
                }
                other => {
                    eprintln!("nightjar: the Control Center has no action for the card {other}")
                }
            },
            Some(stream_menu::Chosen::Shortcut(index)) => {
                let shortcut = self.shortcuts.data[index].clone();
                s.toggle_menu(window, pads);
                s.send_shortcut(&shortcut);
            }
            Some(stream_menu::Chosen::Add) => {
                self.next = Some(stream_menu::Page::Editor(stream_menu::Draft::default()))
            }
            None => {}
        }
    }

    /// The bitrate in its wide card, the track inside, and under it what the 6.x Quality page
    /// held: the adaptive bitrate, Keep my bitrate, the rates, the stutter report and the stream's
    /// size.
    fn quality(&mut self, ui: &mut egui::Ui) {
        use glyphs::Icon;
        use nightjar_core::http::AppRole;
        let window = self.window;
        let has_slider = self.bitrate_slider_available();
        let mut apply = self.bitrate_card(ui);
        let s = &mut *self.s;
        let controls = s.menu_controls();
        let adaptive =
            s.facts.runtime_bitrate && s.facts.role == AppRole::Stream && !s.client_hint_active();
        let rate_change = controls.rate_change && s.rate_change.is_some();
        let report = s.facts.role != AppRole::InputOnly;
        if adaptive || rate_change || report || controls.size_editor {
            if has_slider {
                ui.add_space(cards::GAP);
            }
            menu_style::group(ui, |ui| {
                if adaptive {
                    let mut enabled = s.adaptive_bitrate;
                    if ui
                        .add_enabled_ui(!s.bitrate_busy, |ui| {
                            menu_style::switch(
                                ui,
                                Icon::Gauge,
                                tr("Adaptive bitrate"),
                                &mut enabled,
                            )
                        })
                        .inner
                        .changed()
                    {
                        s.enable_adaptive_bitrate(enabled);
                    }
                }
                // Keep my bitrate right under the bitrate, where a player who saw the bitrate fall looks.
                let kept = s.bitrate_kept();
                let mut keep_to = None;
                if let Some(rates) = s.rate_change.as_mut().filter(|_| rate_change) {
                    if let Some(mut keep) = kept
                        && menu_style::switch(ui, Icon::Gauge, tr("Keep my bitrate"), &mut keep)
                            .changed()
                    {
                        keep_to = Some(keep);
                    }
                    menu_style::fold(
                        ui,
                        "rate-change",
                        Icon::Gauge,
                        tr("Change bitrate / frame rate"),
                        |ui| {
                            let busy = rates.menu_busy();
                            ui.add_enabled_ui(!busy, |ui| {
                                // The dock is narrow: what does not fit beside the bitrate goes under it.
                                ui.horizontal_wrapped(|ui| {
                                    ui.add_enabled_ui(!rates.bitrate_locked(), |ui| {
                                        theme::step_value(
                                            ui,
                                            &mut rates.menu_kbps,
                                            500..=2_000_000,
                                            1000.0,
                                            |d| d.speed(100).suffix(" kbps"),
                                        );
                                    });
                                    theme::step_value(
                                        ui,
                                        &mut rates.menu_fps,
                                        10.0..=500.0,
                                        1.0,
                                        |d| d.suffix(" fps").max_decimals(3),
                                    );
                                });
                                apply |= menu_style::button(ui, tr("Apply bitrate and frame rate"))
                                    .clicked();
                            });
                            if busy {
                                menu_style::text_block(ui, tr("Waiting for the PC…"));
                            }
                        },
                    );
                }
                if let Some(keep) = keep_to {
                    s.set_bitrate_kept(keep);
                }
                if report {
                    menu_style::fold(
                        ui,
                        "stream-health",
                        Icon::Pulse,
                        tr("Why did my stream stutter?"),
                        |ui| doctor(ui, s, window),
                    );
                }
                if controls.size_editor {
                    menu_style::fold(ui, "stream-size", Icon::Screen, tr("Stream size"), |ui| {
                        let mut quality = s.quality_mode;
                        Combo::from_id_salt("stream-quality")
                            .selected_text(tr(quality.label()))
                            .show_ui(ui, |ui| {
                                for mode in [
                                    config::QualityMode::Off,
                                    config::QualityMode::Motion,
                                    config::QualityMode::Detail,
                                    config::QualityMode::Battery,
                                ] {
                                    ui.selectable_value(&mut quality, mode, tr(mode.label()));
                                }
                            });
                        if quality != s.quality_mode {
                            s.set_quality(quality);
                        }
                        ui.add_enabled_ui(s.quality_mode == config::QualityMode::Off, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                theme::step_value(
                                    ui,
                                    &mut s.requested_mode.width,
                                    256..=8192,
                                    16.0,
                                    |d| d.speed(2),
                                );
                                ui.label("×");
                                theme::step_value(
                                    ui,
                                    &mut s.requested_mode.height,
                                    256..=8192,
                                    16.0,
                                    |d| d.speed(2),
                                );
                                // With 0x553C the rate is set above and the size keeps the current one.
                                if controls.size_editor_fps {
                                    let mut fps = s.requested_mode.fps_millihz as f64 / 1000.0;
                                    if theme::step_value(ui, &mut fps, 10.0..=500.0, 1.0, |d| {
                                        d.suffix(" fps").max_decimals(3)
                                    })
                                    .changed()
                                    {
                                        s.requested_mode.fps_millihz =
                                            (fps * 1000.0).round() as u32;
                                    }
                                }
                            });
                            let label = if controls.size_editor_fps {
                                tr("Apply stream size and rate")
                            } else {
                                tr("Apply stream size")
                            };
                            if menu_style::button(ui, label).clicked() {
                                s.set_mode(s.requested_mode);
                            }
                        });
                    });
                }
                if rate_change || controls.size_editor {
                    menu_style::note(
                        ui,
                        tr("The frame rate and size you set here are for this session only."),
                    );
                }
            });
        }
        if apply {
            s.change_rates();
        }
    }

    /// A row the 6.x menu kept under More, by its ID in the model's order
    /// (`nightjar_policy::stream_menu::TILES`): one row or group for each.
    fn row(&mut self, ui: &mut egui::Ui, id: &'static str) {
        use glyphs::Icon;
        // iPhone Duo: the touch rows, which do what their tiles do.
        let touched = match id {
            _ if !ios_bridge::known_foldable() => None,
            "flip_screen" => {
                let mut on = self.s.settings.flip_screen;
                Some(menu_style::switch(ui, Icon::Screen, tr("Flip screen"), &mut on).changed())
            }
            "audio_haptics" => {
                let mut on = self.s.settings.audio_haptics;
                Some(menu_style::switch(ui, Icon::Pulse, tr("Audio-to-haptics"), &mut on).changed())
            }
            "zoom_reset" => {
                Some(menu_style::action(ui, Icon::Screen, tr("Reset zoom"), None).clicked())
            }
            "controls_layout" => Some(
                menu_style::action(ui, Icon::Controller, tr("Controls layout"), None).clicked(),
            ),
            _ => None,
        };
        if let Some(chosen) = touched {
            if chosen {
                self.chosen(Some(stream_menu::Chosen::Tile(id)));
            }
            return;
        }
        let (ctx, s, pads, controller_audio, audio_fold_drawn) = (
            self.ctx,
            &mut *self.s,
            &mut *self.pads,
            &mut *self.controller_audio,
            &mut self.audio_fold_drawn,
        );
        match id {
            // A list is too wide to stand beside its label in the dock: it goes under it.
            "picture" => {
                cards::stacked(ui, Icon::Overlay, tr("Performance overlay"), |ui, width| {
                    let shown = if s.overlay_visible {
                        tr(s.overlay_mode.label())
                    } else {
                        tr("Off")
                    };
                    Combo::from_id_salt("stream-overlay")
                        .width(width)
                        .selected_text(shown)
                        .show_ui(ui, |ui| {
                            if ui.selectable_label(!s.overlay_visible, tr("Off")).clicked() {
                                s.overlay_visible = false;
                            }
                            for mode in config::OverlayMode::ALL {
                                if ui
                                    .selectable_label(
                                        s.overlay_visible && s.overlay_mode == mode,
                                        tr(mode.label()),
                                    )
                                    .clicked()
                                {
                                    (s.overlay_visible, s.overlay_mode) = (true, mode);
                                }
                            }
                        });
                });
                if s.overlay_visible {
                    cards::stacked(ui, Icon::Overlay, tr("Overlay opacity"), |ui, _| {
                        theme::slider(
                            ui,
                            &mut s.overlay_opacity,
                            nightjar_policy::overlay::OPACITY,
                            5.0,
                            theme::percent,
                            |rail| rail.step_by(5.0),
                            |field| field.suffix("%"),
                        );
                    });
                    cards::stacked(ui, Icon::Corner, tr("Overlay position"), |ui, width| {
                        Combo::from_id_salt("stream-overlay-corner")
                            .width(width)
                            .selected_text(tr(s.overlay_corner.label()))
                            .show_ui(ui, |ui| {
                                for corner in config::OverlayCorner::ALL {
                                    ui.selectable_value(
                                        &mut s.overlay_corner,
                                        corner,
                                        tr(corner.label()),
                                    );
                                }
                            });
                    });
                }
                let current = s.video_scaling();
                let (mut scaling, top) = current;
                cards::stacked(ui, Icon::Screen, tr("Video scaling"), |ui, width| {
                    Combo::from_id_salt("stream-scaling")
                        .width(width)
                        .selected_text(tr(scaling.label()))
                        .show_ui(ui, |ui| {
                            use config::VideoScaling;
                            for mode in [
                                VideoScaling::Fit,
                                VideoScaling::Fill,
                                VideoScaling::Stretch,
                                VideoScaling::Native,
                            ] {
                                ui.selectable_value(&mut scaling, mode, tr(mode.label()));
                            }
                        });
                });
                if scaling != current.0 {
                    s.set_video_scaling(scaling, top);
                }
            }
            "color_lut" => {
                if let Some((label, enabled)) = s.color_lut_toggle_available() {
                    let mut on = enabled;
                    let label = label.to_owned();
                    if menu_style::switch(ui, Icon::Screen, tr("3D LUT color calibration"), &mut on)
                        .changed()
                    {
                        s.set_color_lut_session_enabled(on);
                    }
                    if !label.is_empty() {
                        menu_style::note(ui, &label);
                    }
                }
            }
            // The PC's night mode and headphone surround, as it answered when the Control Center opened.
            "night_mode" => {
                for switch in s.host_audio.switches() {
                    let mut on = switch.on;
                    let label = stream::menu_extras::audio_label(switch.id);
                    if ui
                        .add_enabled_ui(switch.enabled, |ui| {
                            menu_style::switch(ui, Icon::Speaker, label, &mut on)
                        })
                        .inner
                        .changed()
                    {
                        s.set_host_audio(switch.id, on);
                    }
                    if let Some(note) = &switch.note {
                        menu_style::note(ui, note);
                    }
                }
                if let Some(problem) = s.host_audio.problem() {
                    menu_style::note(ui, problem);
                }
            }
            "image_clipboard_send" => {
                if menu_style::action(ui, Icon::Image, tr("Send image to PC"), None).clicked() {
                    s.clipboard_image(true);
                }
            }
            "image_clipboard_receive" => {
                if menu_style::action(ui, Icon::Image, tr("Copy PC image here"), None).clicked() {
                    s.clipboard_image(false);
                }
            }
            "controller_audio" => {
                menu_style::fold(
                    ui,
                    "controller-audio",
                    Icon::Controller,
                    tr("DualSense USB audio and waveform haptics"),
                    |ui| {
                        *audio_fold_drawn = true;
                        let (outputs, inputs) = controller_audio.devices();
                        let mut selections = Vec::new();
                        let mut input_selections = Vec::new();
                        for pad in &mut pads.pads {
                            if !pad.supports_audio() {
                                continue;
                            }
                            let current = pad.audio.as_ref().map(|a| a.device);
                            let mut selected = current;
                            let label = current
                                .and_then(|id| outputs.iter().find(|(device, _)| *device == id))
                                .map_or(tr("Off"), |(_, name)| name.as_str());
                            Combo::from_id_salt(("controller-audio", pad.index))
                                .selected_text(trf(
                                    "Controller {}: {}",
                                    &[&(pad.index + 1), &label],
                                ))
                                .show_ui(ui, |ui| {
                                    ui.selectable_value(&mut selected, None, tr("Off"));
                                    for (id, name) in outputs {
                                        ui.selectable_value(&mut selected, Some(*id), name);
                                    }
                                });
                            if selected != current {
                                selections.push((pad.index, selected));
                            }
                            if let Some(audio) = &mut pad.audio {
                                let mut input = audio.input;
                                let label = input
                                    .and_then(|id| inputs.iter().find(|(device, _)| *device == id))
                                    .map_or(tr("Off"), |(_, name)| name.as_str());
                                ui.add_enabled_ui(s.microphone_available(), |ui| {
                                    Combo::from_id_salt(("controller-microphone", pad.index))
                                        .selected_text(trf("Microphone: {}", &[&label]))
                                        .show_ui(ui, |ui| {
                                            ui.selectable_value(&mut input, None, tr("Off"));
                                            for (id, name) in inputs {
                                                ui.selectable_value(&mut input, Some(*id), name);
                                            }
                                        });
                                });
                                if input != audio.input {
                                    input_selections.push((pad.index, input));
                                }
                                Combo::from_id_salt(("controller-headphones", pad.index))
                                    .selected_text(match audio.headphone_override {
                                        None => tr("Automatic headset detection"),
                                        Some(true) => tr("Headset"),
                                        Some(false) => tr("Controller speaker"),
                                    })
                                    .show_ui(ui, |ui| {
                                        ui.selectable_value(
                                            &mut audio.headphone_override,
                                            None,
                                            tr("Automatic headset detection"),
                                        );
                                        ui.selectable_value(
                                            &mut audio.headphone_override,
                                            Some(true),
                                            tr("Headset"),
                                        );
                                        ui.selectable_value(
                                            &mut audio.headphone_override,
                                            Some(false),
                                            tr("Controller speaker"),
                                        );
                                    });
                                if audio.headphone_override.is_none()
                                    && audio.detected_headphones.is_none()
                                {
                                    ui.weak(tr("Headset detection unavailable. Select Headset when using the controller jack."));
                                }
                            }
                        }
                        for (index, device) in selections {
                            match pads.set_audio(index, device) {
                                Ok(()) => s.session.input(|q| pads.announce_new(q)),
                                Err(error) => {
                                    s.show_toast(trf("Controller audio unavailable: {}", &[&error]))
                                }
                            }
                        }
                        for (index, device) in input_selections {
                            if let Err(error) = pads.set_audio_input(index, device) {
                                s.show_toast(error);
                            }
                        }
                    },
                );
            }
            "usb_devices" => {
                if let Some(panel) = s.usb.as_mut() {
                    // Devices usbipd-win still lends since Nightjar closed show without opening the fold.
                    let (left, giving_back) = panel.usbipd_left();
                    if nightjar_desktop_ui::stream_overlay_widgets::usb_leftover_notice(
                        ui,
                        left,
                        giving_back,
                    ) {
                        panel.give_back_usbipd();
                    }
                    menu_style::fold(ui, "usb", Icon::Usb, tr("USB devices"), |ui| {
                        show_usb_section(ui, panel)
                    });
                } else if let Some(why) = s.usb_refused {
                    // Why there are no devices shows without opening anything.
                    nightjar_desktop_ui::stream_overlay_widgets::usb_show_refusal(ui, why);
                }
            }
            // The controller editor is Settings' Controller section, which the launcher shows: the first choice
            // says that the stream ends and the game keeps running, the second leaves for it.
            "controller_settings" => {
                if s.settings_asked {
                    menu_style::note(
                        ui,
                        tr(
                            "Opening controller settings leaves the stream; the game keeps running on the PC.",
                        ),
                    );
                    if menu_style::action(
                        ui,
                        Icon::Controller,
                        tr("Leave and open controller settings"),
                        None,
                    )
                    .clicked()
                    {
                        s.settings_after = Some(strings::en("Controller"));
                        s.exit = Some(Exit::User);
                    }
                } else if menu_style::action(ui, Icon::Controller, tr("Controller settings"), None)
                    .clicked()
                {
                    s.settings_asked = true;
                }
            }
            // The page is theirs alone: who waits to join and the guests show without a fold to open.
            "guests" => show_guests_section(ui, s),
            // Copies need a clipboard and exports a place the player can open the file from: an
            // Apple TV has neither (the file would sit in the app's own container), so it keeps
            // only the diagnostics to read on screen.
            "export_statistics" => {
                use nightjar_desktop_ui::device::{HAS_CLIPBOARD, HAS_FILES};
                if HAS_CLIPBOARD
                    && menu_style::action(ui, Icon::ClipboardDown, tr("Copy stats"), None).clicked()
                {
                    let report = s.overlay_copy_text();
                    if !report.is_empty() {
                        s.copy_report(&report);
                    }
                }
                let renderer_name = self.renderer_name;
                menu_style::fold(
                    ui,
                    "stream-diagnostics",
                    Icon::Pulse,
                    tr("Stream & device diagnostics"),
                    |ui| {
                        let diag = s.diagnostics_text(VERSION, renderer_name);
                        let mut view = diag.as_str();
                        egui::ScrollArea::vertical()
                            .id_salt("stream-diagnostics-scroll")
                            .max_height(210.0)
                            .show(ui, |ui| {
                                ui.add(
                                    egui::TextEdit::multiline(&mut view)
                                        .font(egui::TextStyle::Monospace)
                                        .desired_width(f32::INFINITY)
                                        .interactive(true)
                                        .lock_focus(false),
                                );
                            });
                        ui.add_space(theme::space::XS);
                        if HAS_CLIPBOARD && menu_style::button(ui, tr("Copy diagnostics")).clicked()
                        {
                            s.copy_report(&s.diagnostics_text(VERSION, renderer_name));
                        }
                    },
                );
                if HAS_FILES
                    && menu_style::action(
                        ui,
                        Icon::Download,
                        tr("Export statistics (last hour)"),
                        None,
                    )
                    .clicked()
                {
                    s.export_statistics = true;
                }
                if HAS_FILES
                    && menu_style::action(ui, Icon::File, tr("Report a problem"), None).clicked()
                {
                    s.export_problem_report = true;
                }
            }
            "help" => {
                if menu_style::action(
                    ui,
                    Icon::Help,
                    tr("Shortcuts & help"),
                    Some(shortcuts::Action::StreamShortcuts),
                )
                .clicked()
                {
                    s.shortcut_sheet = Some(stream::Sheet::FromMenu);
                    ctx.memory_mut(|m| m.surrender_focus(m.focused().unwrap_or(egui::Id::NULL)));
                }
            }
            "reconnect" => reconnect_row(ui, s),
            // On Power, not beside Disconnect: it reads too much like it. Asked first.
            "end_host_session" => {
                if menu_style::action(
                    ui,
                    Icon::Power,
                    tr(session_page::HostExit::End.label()),
                    None,
                )
                .clicked()
                {
                    self.next = Some(stream_menu::Page::Confirm(session_page::HostExit::End));
                }
            }
            other => eprintln!("nightjar: the Control Center has no row for {other}"),
        }
    }
}

/// The Stream Doctor card inside its fold: the stream's look for this frame, which reads the PC's
/// doctor while the fold is open (and only then), and what the player picked on it.
fn doctor(ui: &mut egui::Ui, s: &mut Streaming, window: *mut SDL_Window) {
    // Not `Action`: `every_bound_key_has_a_handler` looks for shortcut actions by that name.
    use nightjar_desktop_ui::ui::doctor_card::{self, Action as Asked};
    use stream::doctor_v2::Pick;
    let (mut width, mut height) = (0, 0);
    // SAFETY: the stream's own window, alive while its Control Center draws.
    unsafe { SDL_GetWindowSizeInPixels(window, &mut width, &mut height) };
    let look = s.doctor_look((width.max(0) as u32, height.max(0) as u32));
    let view = doctor_card::View {
        diagnosis: &look.diagnosis,
        host: look.host.as_ref(),
        owner: look.owner,
        upscaler: look.upscaler,
        busy: look.busy,
        undo_bitrate: look.undo_bitrate,
        undo_wifi_keepawake: look.undo_wifi_keepawake,
        undo_resolution: look.undo_resolution,
        replaced: look.replaced,
        technical: &look.technical,
        extra_advice: &look.extra_advice,
    };
    match doctor_card::show(ui, &view) {
        Some(Asked::Apply(remedy)) => s.doctor_pick(Pick::Apply(remedy)),
        Some(Asked::UndoBitrate) => s.doctor_pick(Pick::UndoBitrate),
        Some(Asked::UndoWifiKeepAwake) => s.doctor_pick(Pick::UndoWifiKeepAwake),
        Some(Asked::UndoResolution) => s.doctor_pick(Pick::UndoResolution),
        Some(Asked::Copy) => s.copy_report(&doctor_card::report(&view)),
        None => {}
    }
}

fn show_guests_section(ui: &mut egui::Ui, s: &mut Streaming) {
    use nightjar_desktop_ui::stream_overlay_widgets::{
        GuestUiAction, GuestsInviteView, show_guests,
    };
    let Some(read) = s.guests.read().cloned() else {
        ui.weak(tr("Waiting for the PC…"));
        return;
    };
    let invite_view = match s.guests.invite() {
        stream::guests::Invite::None => GuestsInviteView::None,
        stream::guests::Invite::Making => GuestsInviteView::Making,
        stream::guests::Invite::Made(made) => GuestsInviteView::Made(made),
    };
    for action in show_guests(ui, &read, s.guests.may_invite(), invite_view) {
        match action {
            GuestUiAction::Guest(action) => s.guest_action(action),
            GuestUiAction::CreateInvite => s.create_invite(),
            GuestUiAction::ResetInvite => s.reset_invite(),
            GuestUiAction::Toast(msg) => s.show_toast(tr(msg)),
        }
    }
}

fn show_usb_section(ui: &mut egui::Ui, panel: &mut usb::Panel) {
    use nightjar_desktop_ui::stream_overlay_widgets::{
        UsbDeviceView, UsbFailedAttachment, UsbPanelView, UsbUiAction, usb_show,
    };
    if let Some(failed) = panel.take_opening_failed() {
        panel.error = Some(failed);
    }
    let local = panel.local().to_vec();
    let attachments = panel.attachments();
    let devices = local
        .iter()
        .map(|d| UsbDeviceView {
            busid: d.busid.clone(),
            vid: d.vid,
            pid: d.pid,
            name: d.name.clone(),
            blocked_message: usb::blocked_message(d),
            usbipd: d.usbipd.available(),
            can_auto: d.can_auto(panel.is_auto(d)),
            auto_on: panel.is_auto(d),
            ignored: panel.is_ignored(d),
            opening: panel.is_opening(d),
            active: panel
                .active(d)
                .map(|a| (a.request_id, usb::phase_label(&a.phase))),
        })
        .collect();
    let mut shown = std::collections::HashSet::new();
    let mut failed_attachments = Vec::new();
    for attachment in attachments.iter().rev() {
        if attachment.is_active()
            || !usb::phase_failed(&attachment.phase)
            || !shown.insert(attachment.busid.clone())
            || panel.active_busid(&attachment.busid)
        {
            continue;
        }
        failed_attachments.push(UsbFailedAttachment {
            busid: attachment.busid.clone(),
            name: attachment.name.clone(),
            phase_label: usb::phase_label(&attachment.phase),
        });
    }
    let (helper_installed, helper_removing) = panel.helper_installed();
    let view = UsbPanelView {
        devices,
        failed_attachments,
        error: panel.error.clone(),
        // Above the fold, where it shows without opening it.
        usbipd_left: 0,
        usbipd_giving_back: false,
        helper_installed,
        helper_removing,
    };
    for action in usb_show(ui, &view) {
        match action {
            UsbUiAction::Refresh => {
                panel.error = None;
                panel.refresh();
            }
            UsbUiAction::Attach(busid) => panel.attach_busid(&busid),
            UsbUiAction::AttachUsbipd(busid) => panel.attach_usbipd_busid(&busid),
            UsbUiAction::Detach(id) => panel.detach(id),
            UsbUiAction::SetAuto(busid, on) => panel.set_auto_busid(&busid, on),
            UsbUiAction::SetIgnored(busid, on) => panel.set_ignored_busid(&busid, on),
            UsbUiAction::GiveBackUsbipd => panel.give_back_usbipd(),
            UsbUiAction::RemoveHelper => panel.remove_helper(),
        }
    }
}

/// Sculpted Obsidian Ruby Screenshot action tile on the Quick tab.
fn draw_screenshot_tile(ui: &mut egui::Ui) -> bool {
    cards::card(
        ui,
        egui::Id::unique("control-center-screenshot"),
        ui.available_width(),
        &cards::Card {
            icon: glyphs::Icon::Image,
            label: tr(strings::en("Screenshot")),
            state: None,
            on: None,
            cap: None,
        },
    )
    .clicked()
}

/// Sculpted Obsidian Ruby Stream volume slider + Mute toggle card on the Audio tab
/// (works on every host, mirroring `bitrate_card`).
fn draw_stream_volume_section(
    ui: &mut egui::Ui,
    volume: &mut f32,
    muted: &mut bool,
) -> (bool, bool) {
    let mut vol_changed = false;
    let mut mute_changed = false;
    let mut pct = (*volume * 100.0).round().clamp(0.0, 100.0) as u32;
    cards::wide(
        ui,
        glyphs::Icon::Speaker,
        tr(strings::en("Stream volume")),
        (*muted).then(|| tr(strings::en("Muted"))),
        |ui| {
            let before = pct;
            theme::slider(
                ui,
                &mut pct,
                0..=100,
                5.0,
                theme::percent,
                |rail| rail.step_by(5.0),
                |field| field.suffix("%"),
            );
            if pct != before {
                *volume = pct as f32 / 100.0;
                vol_changed = true;
                if *muted && pct > 0 {
                    *muted = false;
                    mute_changed = true;
                }
            }
        },
    );
    ui.add_space(cards::GAP);
    if cards::card(
        ui,
        egui::Id::unique("control-center-stream-mute"),
        ui.available_width(),
        &cards::Card {
            icon: glyphs::Icon::Speaker,
            label: tr(strings::en("Mute audio")),
            state: Some(if *muted {
                tr(strings::en("Muted"))
            } else {
                tr("Off")
            }),
            on: Some(*muted),
            cap: None,
        },
    )
    .clicked()
    {
        *muted = !*muted;
        mute_changed = true;
    }
    (vol_changed, mute_changed)
}

/// Sculpted Obsidian Ruby live Monitor Switcher selector card on the Picture tab.
/// Caller ensures `Feature::MonitorSwitch` and `snapshot.eligible && snapshot.displays.len() >= 2`.
fn draw_monitor_switcher_card(
    ui: &mut egui::Ui,
    snapshot: &nightjar_core::http::native_api::monitor_switch::StreamDisplaysResponse,
    switching_to: Option<&str>,
    error: Option<&str>,
) -> Option<(String, String)> {
    let busy = switching_to.is_some();
    let current_label = snapshot.displays.iter().find(|d| d.current).map(|d| {
        let name = d.friendly_name.trim();
        if name.is_empty() {
            trf("Display {}", &[&d.index.max(1)])
        } else {
            name.to_owned()
        }
    });
    let mut picked = None;
    cards::wide(
        ui,
        glyphs::Icon::Screen,
        tr(strings::en("Active monitor")),
        current_label.as_deref(),
        |ui| {
            ui.add_enabled_ui(!busy, |ui| {
                let (ink, quiet) = cards::inks();
                let accent = cards::ruby_ink();
                let high = theme::high_contrast();
                for (row_idx, display) in snapshot.displays.iter().enumerate() {
                    if row_idx > 0 {
                        ui.add_space(6.0);
                    }
                    let label = overlay::format_display_label(display);
                    let is_switching = switching_to == Some(display.name.as_str());
                    let width = ui.available_width().max(120.0);
                    let (rect, _) =
                        ui.allocate_exact_size(egui::vec2(width, 44.0), egui::Sense::hover());
                    let resp = ui.interact(
                        rect,
                        egui::Id::unique(("control-center-monitor-pill", &display.name)),
                        egui::Sense::click(),
                    );
                    cards::surface(ui, rect, display.current, &resp);

                    // Index pill badge
                    let idx_text = display.index.max(1).to_string();
                    let badge = egui::Rect::from_center_size(
                        egui::pos2(rect.left() + 24.0, rect.center().y),
                        egui::vec2(24.0, 22.0),
                    );
                    ui.painter().rect_stroke(
                        badge,
                        6,
                        egui::Stroke::new(
                            if high { 1.5 } else { 1.0 },
                            if display.current { accent } else { quiet },
                        ),
                        egui::StrokeKind::Inside,
                    );
                    let idx_g = cards::line(
                        ui,
                        &idx_text,
                        theme::semibold(theme::text::CAPTION),
                        if display.current { accent } else { quiet },
                        20.0,
                    );
                    ui.painter().galley(
                        badge.center() - idx_g.size() * 0.5,
                        idx_g,
                        if display.current { accent } else { quiet },
                    );

                    // Right status text ("Active" / "Switching…")
                    let status_text = if is_switching {
                        Some(tr(strings::en("Switching…")))
                    } else if display.current {
                        Some(tr(strings::en("Active")))
                    } else {
                        None
                    };
                    let status_g = status_text.map(|text| {
                        cards::line(
                            ui,
                            text,
                            theme::semibold(theme::text::CAPTION),
                            accent,
                            84.0,
                        )
                    });
                    let status_w = status_g.as_ref().map_or(0.0, |g| g.size().x + 10.0);

                    let text_left = badge.right() + 10.0;
                    let text_w = (rect.right() - 12.0 - status_w - text_left).max(40.0);
                    let title_g = cards::line(
                        ui,
                        &label,
                        if display.current {
                            theme::semibold(theme::text::LABEL)
                        } else {
                            theme::regular(theme::text::LABEL)
                        },
                        ink,
                        text_w,
                    );
                    ui.painter().galley(
                        egui::pos2(text_left, rect.center().y - title_g.size().y * 0.5),
                        title_g,
                        ink,
                    );
                    if let Some(g) = status_g {
                        ui.painter().galley(
                            egui::pos2(
                                rect.right() - 12.0 - g.size().x,
                                rect.center().y - g.size().y * 0.5,
                            ),
                            g,
                            accent,
                        );
                    }
                    let said = label.clone();
                    let active = display.current;
                    resp.widget_info(move || {
                        egui::WidgetInfo::selected(egui::Role::RadioButton, !busy, active, &said)
                    });
                    if resp.clicked() && !display.current {
                        picked = Some((display.name.clone(), label));
                    }
                }
            });
        },
    );
    if let Some(err) = error {
        menu_style::note(ui, err);
    }
    picked
}

/// Retryable error card shown on the Picture tab when the initial Monitor Switcher display-list
/// read fails. Returns `true` when the user clicks Retry.
fn draw_monitor_switcher_error_card(ui: &mut egui::Ui, loading: bool, error: &str) -> bool {
    let clicked = ui
        .add_enabled_ui(!loading, |ui| {
            cards::card(
                ui,
                egui::Id::unique("control-center-monitor-switch-retry"),
                ui.available_width(),
                &cards::Card {
                    icon: glyphs::Icon::Screen,
                    label: tr(strings::en("Active monitor")),
                    state: Some(if loading {
                        tr("Checking…")
                    } else {
                        tr("Retry")
                    }),
                    on: None,
                    cap: None,
                },
            )
        })
        .inner
        .clicked();
    menu_style::note(ui, error);
    clicked
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PrivacyCurtainCardAction {
    None,
    Cycle,
    Retry,
}

/// Sculpted Obsidian Ruby live Privacy Curtain card on Controls & PC (cycles Off / Blank / Poster).
/// Requires a successful current status read before enabling writes, and offers a retryable error
/// state when the status read fails. Caller ensures `Feature::PrivacyCurtain`.
fn draw_privacy_curtain_card(
    ui: &mut egui::Ui,
    status: Option<&nightjar_core::http::native_api::privacy_curtain::PrivacyCurtainStatus>,
    loading: bool,
    toggling: bool,
    error: Option<&str>,
) -> PrivacyCurtainCardAction {
    use nightjar_core::http::native_api::privacy_curtain::PrivacyCurtainMode;
    let needs_retry = status.is_none() && error.is_some();
    let active = status.is_some_and(|st| {
        st.active
            || matches!(
                st.mode,
                PrivacyCurtainMode::Blank | PrivacyCurtainMode::Poster
            )
    });
    let state_label = if toggling {
        tr(strings::en("Updating…"))
    } else if loading && status.is_none() {
        tr("Checking…")
    } else if needs_retry {
        tr("Retry")
    } else if let Some(st) = status {
        overlay::privacy_curtain_mode_label(st.mode)
    } else {
        tr("Checking…")
    };
    let can_interact = if needs_retry {
        !loading && !toggling
    } else {
        !toggling && status.is_some_and(|st| st.can_toggle)
    };
    let clicked = ui
        .add_enabled_ui(can_interact, |ui| {
            cards::card(
                ui,
                egui::Id::unique("control-center-privacy-curtain"),
                ui.available_width(),
                &cards::Card {
                    icon: glyphs::Icon::Screen,
                    label: tr(strings::en("Privacy curtain")),
                    state: Some(state_label),
                    on: status.map(|_| active),
                    cap: None,
                },
            )
        })
        .inner
        .clicked();
    if status.is_some_and(|st| st.emergency_dismissed) {
        menu_style::note(ui, tr(strings::en("Dismissed on the PC.")));
    }
    if let Some(err) = error {
        menu_style::note(ui, err);
    }
    if clicked {
        if needs_retry {
            PrivacyCurtainCardAction::Retry
        } else {
            PrivacyCurtainCardAction::Cycle
        }
    } else {
        PrivacyCurtainCardAction::None
    }
}

#[cfg(test)]
mod control_center_80_shots {
    use super::*;
    use nightjar_core::http::native_api::monitor_switch::{
        StreamDisplayInfo, StreamDisplaysResponse,
    };
    use nightjar_core::http::native_api::privacy_curtain::{
        PrivacyCurtainMode, PrivacyCurtainStatus,
    };
    use nightjar_policy::control_center::{Gates, Surface};
    use nightjar_policy::stream_menu::Offer;

    /// Visual review screenshots of Desktop Control Center 8.0 features:
    /// `NIGHTJAR_SHOTS=/tmp/desktop-features-review cargo test -p nightjar-desktop control_center_80_features_screenshots -- --ignored`.
    #[test]
    #[ignore = "writes screenshots to NIGHTJAR_SHOTS"]
    fn control_center_80_features_screenshots() {
        let dir =
            std::path::PathBuf::from(std::env::var("NIGHTJAR_SHOTS").expect("NIGHTJAR_SHOTS"));
        std::fs::create_dir_all(&dir).expect("create screenshot dir");

        let offers = vec![
            Offer::action("pc_keyboard"),
            Offer::switch("controller_mouse", false),
            Offer::switch("overlay", true),
            Offer::action("shortcuts"),
            Offer::action("save_clip"),
            Offer::switch("record", false),
            Offer::action("bitrate"),
            Offer::action("picture"),
            Offer::action("monitor_switch"),
            Offer::switch("microphone", true),
            Offer::action("stream_volume"),
            Offer::action("native_page"),
            Offer::action("privacy_curtain"),
            Offer::action("reconnect"),
            Offer::action("disconnect"),
            Offer::action("quit_game"),
        ];
        let dock = nightjar_policy::control_center::dock(
            &offers,
            Some(2),
            &Default::default(),
            &Gates {
                stream_dvr: true,
                ..Gates::default()
            },
        )
        .unwrap();
        let displays = StreamDisplaysResponse {
            eligible: true,
            current_display: Some(r"\\.\DISPLAY1".into()),
            prepared_display: Some(r"\\.\DISPLAY1".into()),
            displays: vec![
                StreamDisplayInfo {
                    index: 1,
                    name: r"\\.\DISPLAY1".into(),
                    friendly_name: "LG UltraGear OLED".into(),
                    width: 2560,
                    height: 1440,
                    x: 0,
                    y: 0,
                    primary: true,
                    current: true,
                },
                StreamDisplayInfo {
                    index: 2,
                    name: r"\\.\DISPLAY2".into(),
                    friendly_name: "Dell 4K Studio".into(),
                    width: 3840,
                    height: 2160,
                    x: 2560,
                    y: 0,
                    primary: false,
                    current: false,
                },
            ],
        };
        let curtain = PrivacyCurtainStatus {
            mode: PrivacyCurtainMode::Blank,
            active: true,
            emergency_dismissed: false,
            can_toggle: true,
            monitors_covered: 2,
        };
        let shortcuts = shortcuts::Shortcuts::default();

        let tabs = [
            (DrawerTab::Quick, "control-center-quick-screenshot.png"),
            (DrawerTab::Picture, "control-center-picture-monitors.png"),
            (DrawerTab::Audio, "control-center-audio-volume.png"),
            (DrawerTab::ControlsPc, "control-center-controls-privacy.png"),
        ];

        for (tab, file) in tabs {
            theme::own_look(theme::Look::Night);
            let ctx = egui::Context::default();
            theme::apply(&ctx);
            theme::set_over_video(&ctx, true);
            let mut state = center::State::default();
            state.tab = tab;
            let frame = center::Frame {
                title: "Cyber Drift 2099",
                line: "120 FPS · 4.2 ms · HEVC 10-bit HDR",
                telemetry_dot: Some([0x22, 0xC5, 0x5E]),
                surface: Surface::Baked,
                input: input_source::InputSource::Pad(glyphs::Style::Xbox),
                sub_page: false,
            };
            let mut volume = 0.75_f32;
            let mut muted = false;
            let size = egui::vec2(1280.0, 800.0);
            let mut textures = egui::TexturesDelta::default();
            let mut shapes = Vec::new();
            for _ in 0..4 {
                let raw = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                    ..Default::default()
                };
                let output = ctx.run_ui(raw, |ui| {
                    let rect = ui.ctx().content_rect();
                    ui.painter()
                        .rect_filled(rect, 0, egui::Color32::from_rgb(0x16, 0x1D, 0x2B));
                    let _ = center::show(
                        ui.ctx(),
                        &mut state,
                        &dock,
                        &frame,
                        |ui, active_tab| {
                            let _ = stream_menu::tab_cards(
                                ui, &dock, active_tab, &shortcuts, None, false,
                            );
                            ui.add_space(cards::GAP);
                            match active_tab {
                                DrawerTab::Quick => {
                                    let _ = draw_screenshot_tile(ui);
                                }
                                DrawerTab::Picture => {
                                    let _ = draw_monitor_switcher_card(ui, &displays, None, None);
                                }
                                DrawerTab::Audio => {
                                    let _ = draw_stream_volume_section(ui, &mut volume, &mut muted);
                                }
                                DrawerTab::ControlsPc => {
                                    let _ = draw_privacy_curtain_card(
                                        ui,
                                        Some(&curtain),
                                        false,
                                        false,
                                        None,
                                    );
                                }
                            }
                        },
                        |ui| {
                            let _ =
                                stream_menu::dock_footer_with_policy(ui, &dock, Some("B"), false);
                        },
                    );
                });
                textures.append(output.textures_delta);
                shapes = output.shapes;
            }
            let primitives = ctx.tessellate(shapes, 1.0);
            let mut canvas = nightjar_desktop_ui::shot::Canvas::new(1280, 800);
            canvas.update_textures(&textures);
            textures.clear();
            canvas.paint(&primitives, 1.0);
            canvas.save(&dir.join(file));
        }
        theme::own_palette();
    }
}
