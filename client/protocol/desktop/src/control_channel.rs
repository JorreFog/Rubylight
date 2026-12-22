//! What `nightjar json` asks the Nightjar windows that are open: what they stream, to change the
//! stream settings they hold, and to leave a stream.
//!
//! The channel is the pairing links' (`link_channel`), under names of its own, so a window of an
//! older version never takes a question for a link. Each window has one of [`SLOTS`] places. It
//! greets whoever's turn it is, and then a question and its answer are one line of JSON each. An
//! asker that gave up in the line never asks: what is refused as busy must not happen later. The
//! window's main loop answers, which only wakes for a question: nobody asking costs a stream
//! nothing.

use std::io::{Read, Write};
use std::sync::mpsc::{Receiver, Sender, SyncSender, channel, sync_channel};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::hosts::Waker;
use crate::link_channel::{Missed, os, slot_address};

/// The windows that can be asked: the launcher, a stream a game launcher started beside it, and
/// room for more. A window past them works as ever and is not asked.
pub const SLOTS: usize = 4;

/// The longest question or answer.
const MAX_LINE: usize = 16 * 1024;

/// How long a question waits for the window's main loop, which leaves it alone afterwards.
const LOOP_PATIENCE: Duration = Duration::from_millis(1500);

/// How long the answer to a question taken at the last moment may still take. With
/// [`LOOP_PATIENCE`] less than the asker waits, which then hears that the window is busy.
const LAST_ANSWER: Duration = Duration::from_millis(300);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Question {
    State,
    /// Hold the settings with these changes. The asker writes the file: a window that did would
    /// write its older copy of everything else with them.
    Settings(SettingsChange),
    /// Leave the stream, or give up the one being started.
    Disconnect,
    /// Leave the stream from the PC with this id and quit its game there, if it is this one.
    Quit {
        host: String,
        /// As [`is_game`] reads it; None is whatever it streams.
        game: Option<String>,
    },
}

/// Whether a program that names a game `named` means this one: its UUID, or its id in digits.
pub fn is_game(named: &str, id: i32, uuid: &str) -> bool {
    named == id.to_string() || !uuid.is_empty() && uuid.eq_ignore_ascii_case(named)
}

/// Values to change; None leaves one as it is.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SettingsChange {
    /// 0 x 0 is the display's own.
    pub resolution: Option<(u32, u32)>,
    /// 0 is the display's own.
    pub fps: Option<u32>,
    /// 0 picks one for the resolution and frame rate.
    pub bitrate_kbps: Option<u32>,
    pub hdr: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Answer {
    State {
        /// A stream is being started.
        starting: bool,
        stream: Option<Box<StreamState>>,
    },
    Done,
    /// There is no stream to leave, or none from the PC the question names.
    NoStream,
    /// The stream shows another game than the question names.
    OtherGame,
    /// The app lock's PIN screen is up.
    Locked,
}

/// The stream a window shows, as `nightjar json state` prints it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StreamState {
    pub host: String,
    pub host_name: String,
    pub game: String,
    pub game_id: i32,
    pub game_name: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub hdr: bool,
    pub codec: String,
    /// The bitrate asked for.
    pub bitrate_kbps: u32,
    pub seconds: u64,
    pub live: Live,
}

impl StreamState {
    /// What a window with this stream says to [`Question::Quit`]; [`Answer::Done`] is to do it.
    pub fn on_quit(&self, host: &str, game: Option<&str>) -> Answer {
        if self.host != host {
            Answer::NoStream
        } else if game.is_some_and(|game| !is_game(game, self.game_id, &self.game)) {
            Answer::OtherGame
        } else {
            Answer::Done
        }
    }
}

/// The last second's measurements; null is not measured. Two decimals.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Live {
    pub shown_fps: Option<f64>,
    pub received_fps: Option<f64>,
    /// On the wire, everything included.
    pub mbps: Option<f64>,
    /// The round trip to the PC.
    pub network_ms: Option<f64>,
    pub host_ms: Option<f64>,
    pub decode_ms: Option<f64>,
    pub loss_percent: Option<f64>,
}

/// One question waiting for the main loop.
pub struct Asked {
    pub question: Question,
    reply: SyncSender<Answer>,
    /// The asker is told that the window is busy after this.
    until: Instant,
}

impl Asked {
    pub fn answer(self, answer: Answer) {
        // An asker that gave up needs no answer.
        let _ = self.reply.try_send(answer);
    }
}

/// The window's side: the questions its main loop answers.
#[derive(Default)]
pub struct Desk(Option<Receiver<Asked>>);

impl Desk {
    /// The next question somebody still waits for. One past its time is dropped: its asker was
    /// told that nothing happened.
    pub fn next(&self) -> Option<Asked> {
        let mut waiting = self.0.as_ref()?.try_iter();
        waiting.find(|asked| Instant::now() < asked.until)
    }
}

/// Starts taking questions for this window, in the first free place.
pub fn listen(wake: Waker) -> Result<Desk, String> {
    let mut why = "this system offers no private channel".to_owned();
    for slot in 0..SLOTS {
        let Some(address) = slot_address(slot) else {
            break;
        };
        match listen_at(address, wake.clone()) {
            Ok(desk) => return Ok(desk),
            Err(e) => why = e,
        }
    }
    Err(why)
}

fn listen_at(address: os::Address, wake: Waker) -> Result<Desk, String> {
    let (sender, receiver) = channel();
    os::serve_at(&address, move |conn| {
        serve(conn, &sender, &wake, LOOP_PATIENCE);
    })?;
    Ok(Desk(Some(receiver)))
}

/// The window's side of one connection. A question this version does not know gets no answer.
fn serve(conn: &mut (impl Read + Write), desk: &Sender<Asked>, wake: &Waker, patience: Duration) {
    if write_line(conn, &GREETING).is_err() {
        return;
    }
    let Some(question) = read_line(conn).and_then(|line| serde_json::from_slice(&line).ok()) else {
        return;
    };
    let (reply, answer) = sync_channel(1);
    let asked = Asked {
        question,
        reply,
        until: Instant::now() + patience,
    };
    if desk.send(asked).is_err() {
        return;
    }
    wake();
    if let Ok(answer) = answer.recv_timeout(patience + LAST_ANSWER) {
        let _ = write_line(conn, &answer);
    }
}

/// What a window says first: it is the asker's turn.
const GREETING: &str = "nightjar";

/// What asking one window came to.
#[derive(Debug, PartialEq)]
pub enum Heard {
    Answer(Answer),
    /// A window is there and did not answer in time, or not in words this version knows.
    Silent,
}

/// Asks every open window, in the order of their places. Empty when none is open; None when there
/// is no way to tell, without the private channel.
pub fn ask_all(question: &Question) -> Option<Vec<Heard>> {
    ask_each(slot_address, question)
}

fn ask_each(
    address: impl Fn(usize) -> Option<os::Address>,
    question: &Question,
) -> Option<Vec<Heard>> {
    let places: Option<Vec<os::Address>> = (0..SLOTS).map(address).collect();
    let heard = places?.into_iter();
    Some(heard.filter_map(|at| ask_at(&at, question)).collect())
}

/// None when no window is at `address`.
fn ask_at(address: &os::Address, question: &Question) -> Option<Heard> {
    match os::connect(address) {
        Ok(mut conn) => Some(exchange(&mut conn, question)),
        Err(Missed::Busy) => Some(Heard::Silent),
        Err(Missed::Nobody) => None,
    }
}

fn exchange(conn: &mut (impl Read + Write), question: &Question) -> Heard {
    read_line(conn)
        .and_then(|_greeting| write_line(conn, question).ok())
        .and_then(|()| read_line(conn))
        .and_then(|line| serde_json::from_slice(&line).ok())
        .map_or(Heard::Silent, Heard::Answer)
}

fn write_line(conn: &mut impl Write, value: &impl Serialize) -> std::io::Result<()> {
    let mut line = serde_json::to_vec(value)?;
    line.push(b'\n');
    conn.write_all(&line)?;
    conn.flush()
}

/// One line without its end; None when the connection ends first or the line is too long.
fn read_line(conn: &mut impl Read) -> Option<Vec<u8>> {
    let mut line = Vec::new();
    let mut chunk = [0; 1024];
    loop {
        let count = conn.read(&mut chunk).ok().filter(|count| *count > 0)?;
        line.extend_from_slice(&chunk[..count]);
        if let Some(end) = line.iter().position(|&b| b == b'\n') {
            line.truncate(end);
            return Some(line);
        }
        if line.len() > MAX_LINE {
            return None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::Arc;

    /// A connection whose other side wrote these pieces, one a read; what is written to it is kept.
    struct Fake {
        input: VecDeque<Vec<u8>>,
        output: Vec<u8>,
    }

    impl Fake {
        fn new(input: &[&[u8]]) -> Self {
            Self {
                input: input.iter().map(|piece| piece.to_vec()).collect(),
                output: Vec::new(),
            }
        }
    }

    impl Read for Fake {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            let Some(mut piece) = self.input.pop_front() else {
                return Ok(0);
            };
            let rest = piece.split_off(piece.len().min(buffer.len()));
            if !rest.is_empty() {
                self.input.push_front(rest);
            }
            buffer[..piece.len()].copy_from_slice(&piece);
            Ok(piece.len())
        }
    }

    impl Write for Fake {
        fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
            self.output.write(buffer)
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    const HELLO: &[u8] = b"\"nightjar\"\n";

    fn no_wake() -> Waker {
        Arc::new(|| {})
    }

    #[test]
    fn a_question_is_answered_by_the_loop_that_reads_the_desk() {
        let (sender, desk) = channel();
        let window = std::thread::spawn(move || {
            let asked: Asked = desk.recv().unwrap();
            assert_eq!(asked.question, Question::Disconnect);
            asked.answer(Answer::NoStream);
        });
        let mut conn = Fake::new(&[b"\"disconnect\"\n"]);
        serve(&mut conn, &sender, &no_wake(), Duration::from_secs(5));
        window.join().unwrap();
        assert_eq!(conn.output, [HELLO, b"\"no_stream\"\n"].concat());
    }

    #[test]
    fn a_question_answered_as_busy_or_unknown_is_never_carried_out() {
        let (sender, receiver) = channel();
        let desk = Desk(Some(receiver));
        for line in [&b"\"disconnect\"\n"[..], b"\"dance\"\n"] {
            let mut conn = Fake::new(&[line]);
            serve(&mut conn, &sender, &no_wake(), Duration::from_millis(10));
            assert_eq!(conn.output, HELLO, "no answer");
            assert!(desk.next().is_none());
        }
        // The one behind them, which somebody waits for, is not dropped with them.
        let (reply, _answer) = sync_channel(1);
        for (question, until) in [
            (Question::Disconnect, Instant::now()),
            (Question::State, Instant::now() + Duration::from_secs(60)),
        ] {
            let reply = reply.clone();
            sender
                .send(Asked {
                    question,
                    reply,
                    until,
                })
                .unwrap();
        }
        assert_eq!(desk.next().unwrap().question, Question::State);
    }

    #[test]
    fn an_answer_that_does_not_come_or_cannot_be_read_is_a_silent_window() {
        for input in [&b""[..], b"\"dance\"\n", b"\"done\""] {
            assert_eq!(
                exchange(&mut Fake::new(&[HELLO, input]), &Question::State),
                Heard::Silent
            );
        }
        assert_eq!(
            exchange(
                &mut Fake::new(&[HELLO, b"\"done\"\n"]),
                &Question::Disconnect
            ),
            Heard::Answer(Answer::Done)
        );
    }

    #[test]
    fn an_asker_whose_turn_never_comes_asks_nothing() {
        let mut conn = Fake::new(&[]);
        assert_eq!(exchange(&mut conn, &Question::Disconnect), Heard::Silent);
        assert!(conn.output.is_empty(), "nothing is left to be read later");
    }

    #[test]
    fn a_line_without_an_end_is_not_read_forever() {
        assert_eq!(read_line(&mut Fake::new(&[&vec![b'a'; 1 << 20]])), None);
    }

    fn stream(host: &str, game_id: i32, game: &str) -> StreamState {
        StreamState {
            host: host.into(),
            game_id,
            game: game.into(),
            ..StreamState::default()
        }
    }

    #[test]
    fn a_stream_state_survives_the_wire() {
        let answer = Answer::State {
            starting: false,
            stream: Some(Box::new(StreamState {
                game_name: "Tëst \"Game\"\nTwo".into(),
                live: Live {
                    shown_fps: Some(59.9),
                    ..Live::default()
                },
                ..stream("u1", 7, "app-7")
            })),
        };
        let mut conn = Fake::new(&[]);
        write_line(&mut conn, &answer).unwrap();
        let line = read_line(&mut Fake::new(&[&conn.output])).unwrap();
        assert_eq!(serde_json::from_slice::<Answer>(&line).unwrap(), answer);
    }

    #[test]
    fn a_quit_ends_only_the_stream_and_the_game_it_names() {
        let (one, two) = (stream("u1", 7, "app-7"), stream("u2", 7, "app-7"));
        assert_eq!(one.on_quit("u1", None), Answer::Done);
        assert_eq!(two.on_quit("u1", None), Answer::NoStream);
        for (game, answer) in [
            ("7", Answer::Done),
            ("APP-7", Answer::Done),
            ("8", Answer::OtherGame),
            ("app-8", Answer::OtherGame),
            ("", Answer::OtherGame),
        ] {
            assert_eq!(one.on_quit("u1", Some(game)), answer, "{game}");
            assert_eq!(two.on_quit("u1", Some(game)), Answer::NoStream, "{game}");
        }
        assert_eq!(
            stream("u1", 7, "").on_quit("u1", Some("")),
            Answer::OtherGame,
            "a PC without UUIDs has a game without a name, not every game"
        );
    }

    #[cfg(windows)]
    fn place(tag: &str) -> os::Address {
        format!(r"\\.\pipe\nightjar-ctl-test-{}-{tag}", std::process::id())
    }

    // Linux and macOS (unix): a socket in a directory of its own, open to this user alone. Its path
    // is short, as macOS allows 104 bytes.
    #[cfg(unix)]
    fn place(tag: &str) -> os::Address {
        use std::os::unix::fs::DirBuilderExt;
        let dir = std::path::Path::new("/tmp").join(format!("nj-ct-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut private = std::fs::DirBuilder::new();
        private.mode(0o700).create(&dir).unwrap();
        dir.join("s")
    }

    /// A window whose loop runs, until the test ends: every question in turn gets its answer.
    fn window(at: &os::Address, answer: impl Fn(&Question) -> Answer + Send + 'static) {
        let desk = listen_at(at.clone(), no_wake()).unwrap();
        std::thread::spawn(move || {
            loop {
                while let Some(asked) = desk.next() {
                    let answer = answer(&asked.question);
                    asked.answer(answer);
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        });
    }

    #[test]
    fn two_windows_are_asked_over_their_real_channels_and_one_quits() {
        let places = [place("a"), place("b"), place("c"), place("d")];
        let ask = |question: &Question| ask_each(|slot| Some(places[slot].clone()), question);
        assert_eq!(ask(&Question::State), Some(Vec::new()), "no window is open");
        for (at, host) in places.iter().zip(["u1", "u2"]) {
            let shown = stream(host, 7, "app-7");
            window(at, move |question| match question {
                Question::Quit { host, game } => shown.on_quit(host, game.as_deref()),
                _ => Answer::NoStream,
            });
        }
        let quit = Question::Quit {
            host: "u1".into(),
            game: Some("app-7".into()),
        };
        assert_eq!(
            ask(&quit),
            Some(vec![
                Heard::Answer(Answer::Done),
                Heard::Answer(Answer::NoStream)
            ])
        );
        assert_eq!(
            ask_each(|_| None, &quit),
            None,
            "without a channel nobody knows whether a window is open"
        );
    }

    #[test]
    fn a_window_whose_loop_stands_still_is_silent_and_does_nothing_later() {
        let at = place("still");
        let desk = listen_at(at.clone(), no_wake()).unwrap();
        assert_eq!(ask_at(&at, &Question::Disconnect), Some(Heard::Silent));
        assert!(desk.next().is_none());
    }
}
