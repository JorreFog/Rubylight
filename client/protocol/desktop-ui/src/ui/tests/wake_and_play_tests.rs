//! Wake up on a game goes on into the game once the PC has answered.

use super::*;

const BOTH: &str = "Wake up the PC and play";

fn listed(name: &str, id: i32) -> Apps {
    Apps::Loaded(Arc::new(vec![nightjar_policy::http::App {
        name: name.into(),
        uuid: "install-0".into(),
        ..game(id)
    }]))
}

/// The game's page, or Home with the game on its stage, with the PC asleep.
fn asleep(home: bool) -> (Frames, u64) {
    let mut f = if home {
        home_with_games(1)
    } else {
        game_page_with_profiles(&[])
    };
    let pc = &mut f.hosts.list[0];
    pc.reach = Reach::Offline;
    pc.apps = Apps::Failed("The PC did not answer".into());
    let id = pc.id;
    f.settle();
    let button = Id::unique(if home { "hero-play" } else { "game-play" });
    f.ctx.memory_mut(|m| m.request_focus(button));
    f.settle();
    (f, id)
}

fn launches(commands: &[Command]) -> usize {
    commands
        .iter()
        .filter(|c| matches!(c, Command::Launch { .. }))
        .count()
}

/// Presses the button and lets the wake come on screen.
fn wake(f: &mut Frames, pc: u64) {
    let commands = f.press(Key::Enter);
    assert!(
        commands
            .iter()
            .any(|c| matches!(c, Command::Wake(h) if *h == pc))
    );
    assert_eq!(launches(&commands), 0);
    f.waking = Some(WakingView::new("Desk"));
    assert_eq!(launches(&f.settle()), 0);
}

#[test]
fn one_press_wakes_the_pc_and_starts_the_game_once() {
    for home in [false, true] {
        let (mut f, pc) = asleep(home);
        assert!(shows(&f, BOTH), "home {home}: {:?}", f.drawn);
        wake(&mut f, pc);
        // The PC answers. What failed before the wake is read again, not reported.
        f.hosts.list[0].reach = Reach::Online;
        f.hosts.list[0].info = Some(answer(true, 0));
        f.waking = None;
        let commands = f.frame(Vec::new());
        assert!(
            commands
                .iter()
                .any(|c| matches!(c, Command::ReadAppsAgain(h) if *h == pc)),
            "home {home}"
        );
        assert_eq!(launches(&commands), 0);
        f.hosts.list[0].apps = Apps::Loading;
        assert_eq!(launches(&f.settle()), 0);
        assert!(f.no_dialog(), "home {home}: {:?}", f.drawn);
        // The app list is newer than the library: the start uses its number for this game.
        f.hosts.list[0].apps = listed("Game 00", 42);
        let commands = f.frame(Vec::new());
        assert!(
            commands.iter().any(
                |c| matches!(c, Command::Launch { host, app: 42, resume: false } if *host == pc)
            ),
            "home {home}"
        );
        assert_eq!(launches(&f.settle()), 0, "home {home}: once");
    }
}

/// A PC that slept with the game open still runs it.
#[test]
fn a_game_that_slept_with_the_pc_is_resumed() {
    let (mut f, pc) = asleep(false);
    wake(&mut f, pc);
    f.hosts.list[0].reach = Reach::Online;
    f.hosts.list[0].info = Some(answer(true, 1000));
    f.hosts.list[0].apps = listed("Game 00", 1000);
    f.waking = None;
    let commands: Vec<Command> = (0..3).flat_map(|_| f.frame(Vec::new())).collect();
    assert_eq!(launches(&commands), 1);
    assert!(
        commands
            .iter()
            .any(|c| matches!(c, Command::Launch { resume: true, .. }))
    );
}

/// Cancel stops the start too, however long afterwards the PC comes on.
#[test]
fn a_cancelled_wake_starts_nothing_later() {
    let (mut f, pc) = asleep(false);
    wake(&mut f, pc);
    f.waking = None;
    f.settle();
    f.hosts.list[0].reach = Reach::Online;
    f.hosts.list[0].info = Some(answer(true, 0));
    f.hosts.list[0].apps = listed("Game 00", 1000);
    for _ in 0..3 {
        assert_eq!(launches(&f.settle()), 0);
    }
}

/// The PC comes on while the failure is still on screen: its button is OK, and OK starts nothing.
/// The same goes for a wake that failed before it was ever on screen.
#[test]
fn a_pc_that_comes_on_behind_the_failure_starts_nothing() {
    for shown in [true, false] {
        let (mut f, pc) = asleep(false);
        if shown {
            wake(&mut f, pc);
            f.waking = None;
        } else {
            f.press(Key::Enter);
        }
        f.l.ask(if shown {
            Dialog::WakeFailed {
                host: pc,
                title: "The PC did not wake up".into(),
                body: "Desk did not answer.".into(),
            }
        } else {
            Dialog::Message {
                title: "Could not wake the PC".into(),
                body: "Desk has no wake relay.".into(),
            }
        });
        f.settle();
        f.hosts.list[0].reach = Reach::Online;
        f.hosts.list[0].info = Some(answer(true, 0));
        f.hosts.list[0].apps = listed("Game 00", 1000);
        f.settle();
        assert!(!f.no_dialog(), "shown {shown}: it stays until it is read");
        let mut commands = f.press(Key::Escape);
        for _ in 0..4 {
            commands.extend(f.frame(Vec::new()));
        }
        assert!(f.no_dialog());
        assert_eq!(launches(&commands), 0, "shown {shown}");
    }
}

/// Retry after a wake that timed out, or that ended before it was on screen, still leads into the
/// game. OK does not.
#[test]
fn retry_after_a_failed_wake_still_starts_the_game() {
    for (retry, at_once) in [(true, false), (false, false), (true, true), (false, true)] {
        let (mut f, pc) = asleep(false);
        if at_once {
            f.press(Key::Enter);
        } else {
            wake(&mut f, pc);
            f.waking = None;
        }
        f.l.ask(Dialog::WakeFailed {
            host: pc,
            title: "The PC did not wake up".into(),
            body: "Desk did not answer.".into(),
        });
        f.settle();
        if retry {
            assert!(focus_shows(&f, "Retry"));
            f.press(Key::Enter);
            f.waking = Some(WakingView::new("Desk"));
            f.settle();
            f.waking = None;
        } else {
            f.press(Key::Escape);
            f.settle();
        }
        f.hosts.list[0].reach = Reach::Online;
        f.hosts.list[0].info = Some(answer(true, 0));
        f.hosts.list[0].apps = listed("Game 00", 1000);
        let started: usize = (0..4).map(|_| launches(&f.frame(Vec::new()))).sum();
        assert_eq!(started, usize::from(retry), "at once {at_once}");
    }
}

/// A game the PC does not have cannot start, so its button only wakes the PC.
#[test]
fn a_game_that_is_not_installed_only_wakes_the_pc() {
    let (mut f, _) = asleep(false);
    Arc::make_mut(f.hosts.list[0].native.library.as_mut().unwrap()).games[0].installed =
        Some(false);
    f.settle();
    assert!(shows(&f, "Wake up") && !shows(&f, BOTH), "{:?}", f.drawn);
}
