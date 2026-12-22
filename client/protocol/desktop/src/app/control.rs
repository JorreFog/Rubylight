//! Answers what `nightjar json` asks this window (`control_channel`): its stream, changed stream
//! settings, and leaving a stream.

use super::*;
use crate::control_channel::{Answer, Live, Question, SettingsChange, StreamState};

impl SettingsChange {
    /// Changes `settings` as the settings page does: a chosen size is taken whole.
    pub(crate) fn apply(&self, settings: &mut config::Settings) {
        if let Some((width, height)) = self.resolution {
            (settings.width, settings.height) = (width, height);
            settings.native_scale = 100;
        }
        if let Some(fps) = self.fps {
            settings.fps = fps;
        }
        if let Some(kbps) = self.bitrate_kbps {
            settings.bitrate_kbps = kbps;
        }
        if let Some(hdr) = self.hdr {
            settings.hdr = hdr;
        }
    }
}

fn size(value: i32) -> u32 {
    u32::try_from(value).unwrap_or(0)
}

impl App {
    /// Every pass of the main loop: nothing to do unless someone asked.
    pub(crate) fn answer_control(&mut self) {
        while let Some(asked) = self.control.next() {
            let answer = self.control_answer(&asked.question);
            asked.answer(answer);
        }
    }

    fn control_answer(&mut self, question: &Question) -> Answer {
        let pin = self.launcher.pin.as_ref();
        let locked = pin.is_some_and(|pin| pin.app_locked());
        match question {
            Question::State => Answer::State {
                starting: self.streaming.is_none() && self.start_under_way(),
                stream: self
                    .streaming
                    .as_ref()
                    .map(|(streaming, _)| Box::new(self.stream_state(streaming))),
            },
            Question::Settings(_) | Question::Quit { .. } if locked => Answer::Locked,
            Question::Settings(change) => {
                // Only what this window holds. The asker writes the file, which this thread must
                // not do while it shows frames, and a stream's controllers keep the settings the
                // stream has: Command::SaveSettings would do both.
                change.apply(&mut self.launcher.settings);
                // An open settings page shows the change.
                self.window_changed = true;
                Answer::Done
            }
            Question::Disconnect => {
                if let Some((streaming, _)) = self.streaming.as_mut() {
                    streaming.exit = Some(Exit::User);
                    Answer::Done
                } else if self.start_under_way() {
                    self.give_up_start();
                    Answer::Done
                } else {
                    Answer::NoStream
                }
            }
            Question::Quit { host, game } => {
                let Some((streaming, _)) = self.streaming.as_ref() else {
                    return Answer::NoStream;
                };
                let answer = self.stream_state(streaming).on_quit(host, game.as_deref());
                if answer == Answer::Done
                    && let Some((streaming, _)) = self.streaming.as_mut()
                {
                    streaming.quit_app_and_leave();
                }
                answer
            }
        }
    }

    /// Whether a stream is on its way, whatever it waits for: the PC, a PIN, a question, or another
    /// game to close.
    fn start_under_way(&self) -> bool {
        self.start_waits()
            || self.pending_replace.is_some()
            || self.cli.as_ref().is_some_and(cli::CliLaunch::waits)
    }

    /// Gives up what [`Self::start_under_way`] sees, as its own Cancel does.
    fn give_up_start(&mut self) {
        if self.launch_pending() {
            self.command(Command::CancelConnect);
        }
        // A game that already closes for it closes; nothing starts afterwards.
        self.pending_launch = None;
        if self.pin_pending.is_some() {
            if let Some(pin) = self.launcher.pin.as_mut() {
                pin.drop_stream_question();
            }
            self.command(Command::PinCancelled);
        }
        if self.pending_replace.is_some() {
            self.launcher.dialog = Dialog::None;
            self.replace_step();
        }
        if let Some(cli) = self.cli.as_mut().filter(|cli| cli.waits()) {
            cli.give_up();
            if self.waking.host() == Some(cli.host) {
                self.command(Command::CancelWake);
            }
        }
        self.window_changed = true;
    }

    fn stream_state(&self, streaming: &Streaming) -> StreamState {
        let facts = &streaming.facts;
        let app = streaming.app();
        let live = &streaming.last_measures;
        let two = |value: Option<f32>| value.map(|v| (f64::from(v) * 100.0).round() / 100.0);
        StreamState {
            host: self
                .hosts
                .get(self.hosts.canonical_id(streaming.host_id))
                .map(|host| host.record.unique_id.clone())
                .unwrap_or_default(),
            host_name: facts.host_name.clone(),
            game: app.uuid.clone(),
            game_id: app.id,
            game_name: facts.app_name.clone(),
            width: size(facts.width),
            height: size(facts.height),
            fps: size(facts.fps),
            hdr: stream::present::hdr_negotiated(streaming.settings.hdr, facts.format),
            codec: stream::codec_name(facts.format).to_owned(),
            bitrate_kbps: streaming.bitrate_kbps.max(size(facts.bitrate_kbps)),
            seconds: streaming.since_start().as_secs(),
            live: Live {
                shown_fps: two(live.rendered_fps),
                received_fps: two(live.received_fps),
                mbps: two(live.wire_mbps.or(live.video_mbps)),
                network_ms: two(live.network_ms),
                host_ms: two(live.host_ms),
                decode_ms: two(live.decode_ms),
                loss_percent: two(live.loss_percent),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_touches_only_what_it_names() {
        let mut settings = config::Settings {
            width: 1920,
            height: 1080,
            native_scale: 75,
            fps: 60,
            bitrate_kbps: 20_000,
            hdr: true,
            ..Default::default()
        };
        let before = settings.clone();
        SettingsChange::default().apply(&mut settings);
        assert_eq!(settings, before);

        SettingsChange {
            resolution: Some((0, 0)),
            bitrate_kbps: Some(0),
            ..Default::default()
        }
        .apply(&mut settings);
        assert_eq!(
            settings,
            config::Settings {
                width: 0,
                height: 0,
                native_scale: 100,
                bitrate_kbps: 0,
                ..before
            },
            "the display's own size, whole"
        );
    }
}
