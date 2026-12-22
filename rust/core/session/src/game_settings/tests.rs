use super::*;
use serde_json::json;

/// A config folder and a game folder of their own, removed afterwards.
struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("rl-game-settings-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("game")).unwrap();
        Self(root)
    }
    fn store(&self) -> Store {
        Store::new(&self.0.join("config"), game_files::as_host)
    }
    fn file(&self, name: &str, text: &str) -> (String, PathBuf) {
        let path = self.0.join("game").join(name);
        std::fs::write(&path, text).unwrap();
        (format!("%GAME%\\{name}"), path)
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn text(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

const NONE: &BTreeSet<String> = &BTreeSet::new();

/// `begin` and `recover` with a fresh swap id and a fixed set of live swaps.
trait Fixed {
    fn start(
        &self,
        app: &str,
        app_name: &str,
        device: &str,
        device_name: &str,
        files: &[(String, PathBuf)],
        live: &BTreeSet<String>,
    ) -> Result<Begun>;
    fn recover_except(&self, live: &BTreeSet<String>) -> Result<Vec<(Swap, Result<Report>)>>;
}
impl Fixed for Store {
    fn start(
        &self,
        app: &str,
        app_name: &str,
        device: &str,
        device_name: &str,
        files: &[(String, PathBuf)],
        live: &BTreeSet<String>,
    ) -> Result<Begun> {
        let id = uuid::Uuid::new_v4().to_string();
        self.begin(&id, app, app_name, device, device_name, files, &|| {
            live.clone()
        })
    }
    fn recover_except(&self, live: &BTreeSet<String>) -> Result<Vec<(Swap, Result<Report>)>> {
        self.recover(&|| live.clone())
    }
}

#[test]
fn a_first_launch_keeps_the_file_and_the_end_saves_it_as_the_devices_copy() {
    let s = Scratch::new();
    let store = s.store();
    let (written, path) = s.file("Settings.ini", "res=4k");
    let files = [(written.clone(), path.clone())];
    let begun = store
        .start("app", "Game", "tv", "TV", &files, NONE)
        .unwrap();
    assert_eq!(begun.report.first, std::slice::from_ref(&written));
    assert_eq!(text(&path), "res=4k", "nothing to put in yet");
    std::fs::write(&path, "res=1080p").unwrap();
    let report = store.finish(&begun.id).unwrap();
    assert_eq!(report.saved, std::slice::from_ref(&written));
    assert_eq!(report.restored, std::slice::from_ref(&written));
    assert_eq!(text(&path), "res=4k", "the PC's own file is back");
    assert_eq!(
        text(&store.device_copy("app", "tv", &file_key(&written))),
        "res=1080p"
    );
    assert!(store.saved("app", "tv", &written));
    assert!(!store.saved("app", "deck", &written));
    assert!(store.journal().unwrap().swaps.is_empty());
}

#[test]
fn each_device_gets_its_own_copy_and_the_pc_keeps_its_file() {
    let s = Scratch::new();
    let store = s.store();
    let (written, path) = s.file("Settings.ini", "pc");
    let files = [(written.clone(), path.clone())];
    for (device, value) in [("tv", "tv-1"), ("deck", "deck-1")] {
        let begun = store
            .start("app", "Game", device, device, &files, NONE)
            .unwrap();
        std::fs::write(&path, value).unwrap();
        store.finish(&begun.id).unwrap();
    }
    std::fs::write(&path, "pc-2").unwrap();
    let begun = store
        .start("app", "Game", "tv", "TV", &files, NONE)
        .unwrap();
    assert_eq!(begun.report.placed, std::slice::from_ref(&written));
    assert_eq!(text(&path), "tv-1", "the TV's copy is in place");
    std::fs::write(&path, "tv-2").unwrap();
    store.finish(&begun.id).unwrap();
    assert_eq!(
        text(&path),
        "pc-2",
        "a change made at the PC meanwhile stays the PC's"
    );
    let copy = store.device_copy("app", "tv", &file_key(&written));
    assert_eq!(text(&copy), "tv-2");
    let mut previous = copy.into_os_string();
    previous.push(".previous");
    assert_eq!(
        text(Path::new(&previous)),
        "tv-1",
        "the copy before is kept"
    );
    assert_eq!(
        text(&store.device_copy("app", "deck", &file_key(&written))),
        "deck-1"
    );
    assert_eq!(text(&store.original("app", &file_key(&written))), "pc-2");
}

#[test]
fn a_crash_while_playing_is_finished_at_the_next_start() {
    let s = Scratch::new();
    let (written, path) = s.file("Settings.ini", "pc");
    let files = [(written.clone(), path.clone())];
    let id = s
        .store()
        .start("app", "Game", "tv", "TV", &files, NONE)
        .unwrap()
        .id;
    std::fs::write(&path, "tv").unwrap();
    // The host is gone; a new one starts with a store of its own.
    let store = s.store();
    let live = BTreeSet::from([id.clone()]);
    assert!(
        store.recover_except(&live).unwrap().is_empty(),
        "a running app's swap is left alone"
    );
    let results = store.recover_except(NONE).unwrap();
    assert_eq!(results.len(), 1);
    assert!(results[0].1.is_ok());
    assert_eq!(text(&path), "pc");
    assert_eq!(
        text(&store.device_copy("app", "tv", &file_key(&written))),
        "tv"
    );
    assert!(store.journal().unwrap().swaps.is_empty());
}

/// A crash between two steps: the journal says where each file was.
#[test]
fn a_crash_between_steps_never_saves_the_original_as_a_devices_copy() {
    let s = Scratch::new();
    let store = s.store();
    let (written, path) = s.file("Settings.ini", "pc");
    let files = [(written.clone(), path.clone())];
    let copy = store.device_copy("app", "tv", &file_key(&written));
    state::atomic_write(&copy, b"tv").unwrap();
    for step in [Step::Placing, Step::Saved] {
        let id = store
            .start("app", "Game", "tv", "TV", &files, NONE)
            .unwrap()
            .id;
        let mut journal = store.journal().unwrap();
        journal.swaps[0].files[0].step = step;
        store.save(&journal).unwrap();
        std::fs::write(&path, "half").unwrap();
        let results = store.recover_except(NONE).unwrap();
        assert_eq!(results[0].0.id, id);
        assert!(results[0].1.is_ok());
        assert_eq!(text(&path), "pc", "{step:?}: the original is back");
        assert_eq!(text(&copy), "tv", "{step:?}: the copy is not touched");
    }
}

#[test]
fn a_missing_file_fails_the_launch_and_changes_nothing() {
    let s = Scratch::new();
    let store = s.store();
    let (present, present_path) = s.file("Present.ini", "pc");
    let missing = "%GAME%\\Missing.ini".to_owned();
    let missing_path = s.0.join("game").join("Missing.ini");
    let error = store
        .start(
            "app",
            "Game",
            "tv",
            "TV",
            &[(present, present_path.clone()), (missing, missing_path)],
            NONE,
        )
        .unwrap_err();
    let message = format!("{error:#}");
    assert!(message.contains("does not exist"), "{message}");
    // A path written with a variable also names the file it expands to.
    assert!(
        message.contains(&format!(
            "%GAME%\\Missing.ini ({})",
            s.0.join("game").join("Missing.ini").display()
        )),
        "{message}"
    );
    assert!(store.journal().unwrap().swaps.is_empty());
    assert_eq!(text(&present_path), "pc");
}

#[test]
fn a_file_the_game_removed_is_put_back_and_said_loudly() {
    let s = Scratch::new();
    let store = s.store();
    let (written, path) = s.file("Settings.ini", "pc");
    let begun = store
        .start(
            "app",
            "Game",
            "tv",
            "TV",
            &[(written.clone(), path.clone())],
            NONE,
        )
        .unwrap();
    std::fs::remove_file(&path).unwrap();
    let report = store.finish(&begun.id).unwrap();
    assert_eq!(
        report
            .warnings
            .iter()
            .filter(|warning| warning.contains("was gone"))
            .count(),
        1,
        "{report:?}"
    );
    assert!(report.saved.is_empty());
    assert_eq!(text(&path), "pc");
    assert!(!store.saved("app", "tv", &written));
}

#[test]
fn a_copy_that_cannot_go_in_puts_back_the_files_already_swapped() {
    let s = Scratch::new();
    let store = s.store();
    let (first, first_path) = s.file("A.ini", "pc-a");
    let (second, second_path) = s.file("B.ini", "pc-b");
    state::atomic_write(&store.device_copy("app", "tv", &file_key(&first)), b"tv-a").unwrap();
    // A folder where the second copy should be: it cannot be read.
    std::fs::create_dir_all(store.device_copy("app", "tv", &file_key(&second))).unwrap();
    let error = store
        .start(
            "app",
            "Game",
            "tv",
            "TV",
            &[
                (first.clone(), first_path.clone()),
                (second, second_path.clone()),
            ],
            NONE,
        )
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("reading the copy"),
        "{error:#}"
    );
    assert_eq!(text(&first_path), "pc-a");
    assert_eq!(text(&second_path), "pc-b");
    assert_eq!(
        text(&store.device_copy("app", "tv", &file_key(&first))),
        "tv-a",
        "the copy is not overwritten by the original"
    );
    assert!(store.journal().unwrap().swaps.is_empty());
}

/// Two devices at once: one swap holds a file. A second launch of it fails while the first app
/// runs, and finishes the first swap when it no longer does.
#[test]
fn a_second_launch_waits_for_the_first_swap_of_the_same_file() {
    let s = Scratch::new();
    let store = s.store();
    let (written, path) = s.file("Settings.ini", "pc");
    let files = [(written.clone(), path.clone())];
    let tv = store
        .start("app", "Game", "tv", "TV", &files, NONE)
        .unwrap();
    std::fs::write(&path, "tv").unwrap();
    let live = BTreeSet::from([tv.id.clone()]);
    let error = store
        .start("other", "Game (HDR)", "deck", "Deck", &files, &live)
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("Game from TV, which is still running"),
        "{error:#}"
    );
    assert_eq!(text(&path), "tv", "the running game's file stays");
    // The TV's app stopped without its swap finishing (a host crash): the Deck's launch finishes it.
    let deck = store
        .start("other", "Game (HDR)", "deck", "Deck", &files, NONE)
        .unwrap();
    assert_eq!(
        text(&store.device_copy("app", "tv", &file_key(&written))),
        "tv"
    );
    assert_eq!(text(&path), "pc", "the Deck has no copy yet: the PC's file");
    store.finish(&deck.id).unwrap();
    assert!(store.journal().unwrap().swaps.is_empty());
}

#[cfg(windows)]
#[test]
fn a_locked_file_fails_loudly_and_stays_journaled_until_it_can_go_back() {
    use std::os::windows::fs::OpenOptionsExt;
    let s = Scratch::new();
    let store = s.store();
    let (written, path) = s.file("Settings.ini", "pc");
    let files = [(written.clone(), path.clone())];
    let held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&path)
        .unwrap();
    let error = store
        .start("app", "Game", "tv", "TV", &files, NONE)
        .unwrap_err();
    let message = format!("{error:#}");
    assert!(message.contains("in use"), "{message}");
    // The path is named once when it is written as it is, and nothing trails the reason.
    assert_eq!(message.matches(&written).count(), 1, "{message}");
    assert!(
        message.ends_with("(is the game still running?)"),
        "{message}"
    );
    drop(held);
    let begun = store
        .start("app", "Game", "tv", "TV", &files, NONE)
        .unwrap();
    std::fs::write(&path, "tv").unwrap();
    let held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&path)
        .unwrap();
    let error = store.finish(&begun.id).unwrap_err();
    assert!(format!("{error:#}").contains("in use"), "{error:#}");
    let journal = store.journal().unwrap();
    assert_eq!(journal.swaps[0].files[0].step, Step::Playing);
    assert!(journal.swaps[0].error.is_some());
    drop(held);
    assert!(store.recover_except(NONE).unwrap()[0].1.is_ok());
    assert_eq!(text(&path), "pc");
    assert_eq!(
        text(&store.device_copy("app", "tv", &file_key(&written))),
        "tv"
    );
}

#[test]
fn an_unreadable_journal_swaps_nothing() {
    let s = Scratch::new();
    let store = s.store();
    let (written, path) = s.file("Settings.ini", "pc");
    state::atomic_write(
        &s.0.join("config").join(FOLDER).join(JOURNAL_FILE),
        b"{oops",
    )
    .unwrap();
    assert!(
        store
            .start("app", "Game", "tv", "TV", &[(written, path)], NONE)
            .is_err()
    );
    assert!(store.recover_except(NONE).is_err());
}

#[test]
fn paths_are_checked_and_expanded_from_the_users_environment() {
    let extra = |list: Value| BTreeMap::from([(SETTING.to_owned(), list)]);
    assert!(paths(&BTreeMap::new()).unwrap().is_empty());
    assert_eq!(
        paths(&extra(json!([
            "  %LOCALAPPDATA%\\Game\\Settings.ini ",
            "",
            "D:/Games/x.cfg"
        ])))
        .unwrap(),
        ["%LOCALAPPDATA%\\Game\\Settings.ini", "D:/Games/x.cfg"]
    );
    for bad in [
        json!("C:\\x.ini"),
        json!([1]),
        json!(["C:\\a.ini", "c:/A.INI"]),
    ] {
        assert!(paths(&extra(bad.clone())).is_err(), "{bad}");
    }
    for bad in [
        "\\\\server\\share\\x.ini",
        "relative\\x.ini",
        "C:\\Games\\..\\Windows\\x.ini",
        "C:\\a:b.ini",
        "%LOCALAPPDATA\\x.ini",
        "%%\\x.ini",
        "C:\\Games\\",
        "C:\\x\n.ini",
    ] {
        assert!(check_path(bad).is_err(), "{bad}");
    }
    let lookup = |name: &str| match name.to_ascii_uppercase().as_str() {
        "LOCALAPPDATA" => Some("C:\\Users\\me\\AppData\\Local\\".to_owned()),
        "BAD" => Some("..".to_owned()),
        _ => None,
    };
    assert_eq!(
        expand("%localappdata%/Game/Settings.ini", lookup).unwrap(),
        PathBuf::from("C:\\Users\\me\\AppData\\Local\\Game\\Settings.ini")
    );
    assert!(format!("{:#}", expand("%NOPE%\\x.ini", lookup).unwrap_err()).contains("not set"),);
    assert!(expand("%BAD%\\x.ini", lookup).is_err());
}

#[test]
fn store_names_stay_inside_the_store() {
    assert_eq!(store_name("0f3a-uuid"), "0f3a-uuid");
    for name in ["..", "a\\b", "", "C:x"] {
        let stored = store_name(name);
        assert!(
            !stored.contains(['\\', '/', ':']) && stored != ".." && !stored.starts_with('.'),
            "{stored}"
        );
    }
    assert_ne!(
        file_key("C:\\A\\Settings.ini"),
        file_key("C:\\B\\Settings.ini")
    );
    assert_eq!(
        file_key("C:\\A\\Settings.ini"),
        file_key("c:/a/settings.INI")
    );
}

/// Processes (id, creation time) that run.
type Alive = std::sync::Arc<Mutex<BTreeSet<(u32, u64)>>>;

/// A store whose recorded processes run while `running` holds them, by id and creation time.
fn watching(s: &Scratch, running: &Alive) -> Store {
    let running = running.clone();
    s.store().running(Box::new(move |processes| {
        let running = running.lock().unwrap();
        processes
            .iter()
            .find(|process| running.contains(&(process.pid, process.started)))
            .map(|process| process.program.clone())
    }))
}

fn game_process(pid: u32, started: u64) -> Watched {
    Watched {
        pid,
        started,
        program: "C:\\Games\\Game\\Game.exe".into(),
    }
}

#[test]
fn nothing_goes_back_while_the_game_still_runs_and_its_original_survives_a_relaunch() {
    let s = Scratch::new();
    let running = std::sync::Arc::new(Mutex::new(BTreeSet::new()));
    let store = watching(&s, &running);
    let (written, path) = s.file("Settings.ini", "pc");
    let files = [(written.clone(), path.clone())];
    let begun = store
        .start("app", "Game", "tv", "TV", &files, NONE)
        .unwrap();
    store.watch(&begun.id, &[game_process(42, 7)]).unwrap();
    // The same program started again (or its id reused) is not the game.
    running.lock().unwrap().insert((42, 8));
    std::fs::write(&path, "x").unwrap();
    assert!(store.recover_except(NONE).unwrap()[0].1.is_ok());
    assert_eq!(text(&path), "pc");
    let begun = store
        .start("app", "Game", "tv", "TV", &files, NONE)
        .unwrap();
    store.watch(&begun.id, &[game_process(42, 7)]).unwrap();
    running.lock().unwrap().insert((42, 7));
    std::fs::write(&path, "tv").unwrap();
    // The host lost the game (a detached launcher, a crash): it still runs.
    let error = store.finish(&begun.id).unwrap_err();
    assert!(still_running(&error), "{error:#}");
    assert_eq!(
        text(&path),
        "tv",
        "the PC's file is not put back under the running game"
    );
    assert_eq!(
        text(&store.device_copy("app", "tv", &file_key(&written))),
        "x",
        "the copy is still the earlier session's: none is saved mid-session"
    );
    assert!(
        store.saved("app", "tv", &written),
        "the earlier session's copy is kept"
    );
    assert!(store.recover_except(NONE).unwrap()[0].1.is_err());
    // A second launch of the same file must not overwrite the kept original.
    assert!(
        store
            .start("app", "Game", "deck", "Deck", &files, NONE)
            .is_err()
    );
    assert_eq!(store.journal().unwrap().swaps.len(), 1);
    // The game writes its settings as it exits, then closes.
    std::fs::write(&path, "tv-exit").unwrap();
    running.lock().unwrap().clear();
    assert!(store.recover_except(NONE).unwrap()[0].1.is_ok());
    assert_eq!(text(&path), "pc");
    assert_eq!(
        text(&store.device_copy("app", "tv", &file_key(&written))),
        "tv-exit",
        "the device's copy has what the game wrote at exit"
    );
    assert_eq!(text(&store.original("app", &file_key(&written))), "pc");
}

#[test]
fn a_pending_swap_keeps_its_own_original_when_another_user_launches() {
    let s = Scratch::new();
    let store = s.store();
    // The same listed path, expanded for two Windows users.
    let written = "%LOCALAPPDATA%\\Game\\Settings.ini".to_owned();
    let a = s.0.join("game").join("a.ini");
    let b = s.0.join("game").join("b.ini");
    std::fs::write(&a, "pc-a").unwrap();
    std::fs::write(&b, "pc-b").unwrap();
    let first = store
        .start(
            "app",
            "Game",
            "tv",
            "TV",
            &[(written.clone(), a.clone())],
            NONE,
        )
        .unwrap();
    std::fs::write(&a, "tv").unwrap();
    let live = BTreeSet::from([first.id.clone()]);
    let second = store
        .start(
            "app",
            "Game",
            "deck",
            "Deck",
            &[(written.clone(), b.clone())],
            &live,
        )
        .unwrap();
    store.finish(&second.id).unwrap();
    assert_eq!(text(&b), "pc-b");
    store.finish(&first.id).unwrap();
    assert_eq!(text(&a), "pc-a", "user A gets A's file back, not B's");
}

#[test]
fn live_swaps_are_read_under_the_stores_lock() {
    let s = Scratch::new();
    let store = s.store();
    let (written, path) = s.file("Settings.ini", "pc");
    let held = || {
        assert!(LOCK.try_lock().is_err(), "read while the lock is held");
        BTreeSet::new()
    };
    let files = [(written, path)];
    let begun = store
        .begin("id-1", "app", "Game", "tv", "TV", &files, &held)
        .unwrap();
    assert_eq!(begun.id, "id-1");
    assert!(
        store
            .begin("id-1", "app", "Game", "tv", "TV", &[], &held)
            .is_err(),
        "an id is used once"
    );
    store.recover(&held).unwrap();
    assert!(store.journal().unwrap().swaps.is_empty());
}

#[test]
fn a_cancelled_launch_puts_back_the_originals_without_saving_a_copy() {
    let s = Scratch::new();
    let store = s.store();
    let (written, path) = s.file("Settings.ini", "pc");
    let copy = store.device_copy("app", "tv", &file_key(&written));
    state::atomic_write(&copy, b"tv").unwrap();
    let begun = store
        .start(
            "app",
            "Game",
            "tv",
            "TV",
            &[(written.clone(), path.clone())],
            NONE,
        )
        .unwrap();
    assert_eq!(text(&path), "tv");
    let (_, other) = s.file("Other.ini", "pc-other");
    let first = store
        .start(
            "other",
            "Other",
            "deck",
            "Deck",
            &[("%GAME%\\Other.ini".into(), other.clone())],
            NONE,
        )
        .unwrap();
    std::fs::write(&other, "deck-played").unwrap();
    store.cancel(&first.id).unwrap();
    assert_eq!(text(&other), "pc-other");
    assert!(
        !store.saved("other", "deck", "%GAME%\\Other.ini"),
        "a launch that failed saves no copy"
    );
    store.cancel(&begun.id).unwrap();
    assert_eq!(text(&path), "pc");
    assert_eq!(text(&copy), "tv");
}

#[test]
fn two_listed_paths_naming_one_file_are_refused() {
    let s = Scratch::new();
    let (_, path) = s.file("Settings.ini", "pc");
    let error = s
        .store()
        .start(
            "app",
            "Game",
            "tv",
            "TV",
            &[
                ("%A%\\Settings.ini".into(), path.clone()),
                ("%B%\\settings.INI".into(), path),
            ],
            NONE,
        )
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("are the same file"),
        "{error:#}"
    );
}

#[test]
fn a_swap_waiting_for_its_game_can_be_put_back_by_hand() {
    let s = Scratch::new();
    let running: Alive = Default::default();
    let store = watching(&s, &running);
    let (written, path) = s.file("Settings.ini", "pc");
    let begun = store
        .start(
            "app",
            "Game",
            "tv",
            "TV",
            &[(written.clone(), path.clone())],
            NONE,
        )
        .unwrap();
    store.watch(&begun.id, &[game_process(9, 1)]).unwrap();
    running.lock().unwrap().insert((9, 1));
    std::fs::write(&path, "tv").unwrap();
    assert!(store.finish(&begun.id).is_err());
    let report = store.release(&begun.id).unwrap();
    assert_eq!(report.restored, std::slice::from_ref(&written));
    assert_eq!(text(&path), "pc");
    assert!(store.journal().unwrap().swaps.is_empty());
}

#[test]
fn the_last_three_pc_files_put_back_stay_as_backups() {
    let s = Scratch::new();
    let store = s.store();
    let (written, path) = s.file("Settings.ini", "pc-0");
    let files = [(written.clone(), path.clone())];
    for n in 1..=4 {
        std::fs::write(&path, format!("pc-{n}")).unwrap();
        let begun = store
            .start("app", "Game", "tv", "TV", &files, NONE)
            .unwrap();
        let report = store.finish(&begun.id).unwrap();
        assert!(
            report
                .warnings
                .iter()
                .any(|warning| warning.contains("no process")),
            "a swap that never saw its game says so: {:?}",
            report.warnings
        );
    }
    let newest = store.original("app", &file_key(&written));
    let numbered = |n: usize| {
        let mut name = newest.clone().into_os_string();
        name.push(format!(".{n}"));
        PathBuf::from(name)
    };
    assert_eq!(text(&newest), "pc-4");
    assert_eq!(text(&numbered(1)), "pc-3");
    assert_eq!(text(&numbered(2)), "pc-2");
    assert!(!numbered(3).exists());
    // Sessions that put back the same file again do not push the older backups out.
    for _ in 0..3 {
        let begun = store
            .start("app", "Game", "tv", "TV", &files, NONE)
            .unwrap();
        store.cancel(&begun.id).unwrap();
    }
    assert_eq!(text(&newest), "pc-4");
    assert_eq!(text(&numbered(1)), "pc-3");
    assert_eq!(text(&numbered(2)), "pc-2");
}

#[test]
fn missing_kept_original_drops_swap_with_warning_and_recreates_atomically() {
    let s = Scratch::new();
    let store = s.store();
    let (written, path) = s.file("Settings.ini", "pc-data");
    let begun = store
        .start(
            "app",
            "Game",
            "tv",
            "TV",
            &[(written.clone(), path.clone())],
            NONE,
        )
        .unwrap();
    // Missing kept original during finish must clear the journal instead of bricking launches.
    let kept = store.swap_folder("app", &begun.id).join(file_key(&written));
    std::fs::remove_file(&kept).unwrap();
    let report = store.finish(&begun.id).unwrap();
    assert!(
        report
            .warnings
            .iter()
            .any(|w| w.contains("original") || w.contains("missing")),
        "{:?}",
        report.warnings
    );
    assert!(store.journal().unwrap().swaps.is_empty());

    // Recreate a file removed mid-session atomically and confirm original contents come back.
    let (recreate_key, recreate_path) = s.file("recreate.ini", "pc-recreate");
    let recreated = store
        .start(
            "app",
            "Game",
            "tv",
            "TV",
            &[(recreate_key, recreate_path.clone())],
            NONE,
        )
        .unwrap();
    std::fs::remove_file(&recreate_path).unwrap();
    store.cancel(&recreated.id).unwrap();
    assert_eq!(text(&recreate_path), "pc-recreate");
}

/// In-memory Windows registry simulator keyed by lowercased canonical path.
#[derive(Clone, Default)]
struct FakeRegistry(std::sync::Arc<std::sync::Mutex<BTreeMap<String, RegistrySnapshot>>>);
impl FakeRegistry {
    fn set(&self, key: &str, snapshot: RegistrySnapshot) {
        self.0
            .lock()
            .unwrap()
            .insert(key.to_ascii_lowercase(), snapshot);
    }
    fn get(&self, key: &str) -> RegistrySnapshot {
        self.0
            .lock()
            .unwrap()
            .get(&key.to_ascii_lowercase())
            .cloned()
            .unwrap_or_else(RegistrySnapshot::missing)
    }
    fn attach(&self, store: Store) -> Store {
        let reader_map = self.clone();
        let writer_map = self.clone();
        store.with_registry(
            Box::new(move |key| Ok(reader_map.get(key))),
            Box::new(move |key, snapshot| {
                writer_map.set(key, snapshot.clone());
                Ok(())
            }),
        )
    }
}

fn reg_dword(name: &str, value: u32) -> RegistrySnapshot {
    let mut root = RegistryNode::default();
    root.values
        .insert(name.to_owned(), RegistryValue::Dword(value));
    RegistrySnapshot::existing(root)
}

#[test]
fn registry_key_validation_normalizes_valid_keys_and_blocks_sensitive_subtrees() {
    assert_eq!(
        check_registry_key(r"hkcu\software\Company\Game").unwrap(),
        r"HKCU\Software\Company\Game"
    );
    assert_eq!(
        check_registry_key(r"HKEY_CURRENT_USER/SOFTWARE/Studio/Title/Video").unwrap(),
        r"HKCU\Software\Studio\Title\Video"
    );
    assert_eq!(
        check_registry_key(r"HKCU\Software\WOW6432Node\Company\Game").unwrap(),
        r"HKCU\Software\WOW6432Node\Company\Game"
    );
    assert_eq!(
        registry_subkey(r"HKEY_CURRENT_USER\Software\Company\Game").unwrap(),
        r"Software\Company\Game"
    );

    for bad in [
        "",
        r"HKLM\Software\Company\Game",
        r"HKCU\Environment\Path",
        r"HKCU\Software",
        r"HKCU\Software\Company",
        r"HKCU\Software\WOW6432Node\Company",
        r"HKCU\Software\Company\Game\",
        r"HKCU\Software\Company\\Game",
        r"HKCU\Software\Company\..\Game",
        r"HKCU\Software\Company\.\Game",
        "HKCU\\Software\\Company\\Game\n",
        r"HKCU\Software\Policies\Microsoft",
        r"HKCU\Software\Classes\txtfile",
        r"HKCU\Software\RegisteredApplications\Something",
        r"HKCU\Software\Microsoft\Windows",
        r"HKCU\Software\Microsoft\Windows\CurrentVersion",
        r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
        r"HKCU\Software\Microsoft\Windows\CurrentVersion\RunOnce",
        r"HKCU\Software\Microsoft\Windows\CurrentVersion\RunServices\Sub",
        r"HKCU\Software\Microsoft\Windows\CurrentVersion\Policies\Explorer",
        r"HKCU\Software\Microsoft\Windows NT",
        r"HKCU\Software\Microsoft\Windows NT\CurrentVersion\Winlogon\Shell",
        r"HKCU\Software\Microsoft\Command Processor",
        r"HKCU\Software\Microsoft\Command Processor\AutoRun",
        r"HKCU\Software\Microsoft\Active Setup",
        r"HKCU\Software\Microsoft\Active Setup\Installed Components",
        r"HKCU\Software\WOW6432Node\Policies\Microsoft",
        r"HKCU\Software\WOW6432Node\Classes\txtfile",
        r"HKCU\Software\WOW6432Node\RegisteredApplications\App",
        r"HKCU\Software\WOW6432Node\Microsoft\Windows\CurrentVersion",
        r"HKCU\Software\WOW6432Node\Microsoft\Windows NT\CurrentVersion",
        r"HKCU\Software\WOW6432Node\Microsoft\Command Processor",
        r"HKCU\Software\WOW6432Node\Microsoft\Active Setup",
    ] {
        assert!(
            check_registry_key(bad).is_err(),
            "expected error for {bad:?}"
        );
    }

    // Duplicate and overlapping ancestor/descendant keys are refused.
    let dup = BTreeMap::from([(
        REGISTRY_SETTING.to_owned(),
        json!([
            r"HKCU\Software\Co\Game",
            r"hkey_current_user/software/co/game"
        ]),
    )]);
    assert!(registry_keys(&dup).is_err());
    let overlap = BTreeMap::from([(
        REGISTRY_SETTING.to_owned(),
        json!([r"HKCU\Software\Co\Game", r"HKCU\Software\Co\Game\Graphics"]),
    )]);
    assert!(registry_keys(&overlap).is_err());
}

#[test]
fn registry_snapshot_round_trips_all_types_and_enforces_safety_bounds() {
    let mut child = RegistryNode::default();
    child.values.insert(
        "Binary".into(),
        RegistryValue::binary(&[0xde, 0xad, 0xbe, 0xef]),
    );
    child
        .values
        .insert("EmptyNone".into(), RegistryValue::none(&[]));
    child
        .values
        .insert("BigEndian".into(), RegistryValue::raw(5, &[0, 0, 0, 42]));
    let mut root = RegistryNode::default();
    root.values
        .insert("Resolution".into(), RegistryValue::Sz("3840x2160".into()));
    root.values.insert(
        "ShaderCache".into(),
        RegistryValue::ExpandSz("%LOCALAPPDATA%\\Cache".into()),
    );
    root.values.insert(
        "Adapters".into(),
        RegistryValue::MultiSz(vec!["GPU0".into(), "GPU1".into()]),
    );
    root.values.insert("VSync".into(), RegistryValue::Dword(1));
    root.values.insert(
        "Timestamp".into(),
        RegistryValue::Qword(0x1122_3344_5566_7788),
    );
    root.subkeys.insert("Graphics".into(), child);

    let snapshot = RegistrySnapshot::existing(root);
    let bytes = snapshot.to_json_bytes().unwrap();
    let decoded = RegistrySnapshot::from_json_bytes(&bytes).unwrap();
    assert_eq!(decoded, snapshot);
    // Deterministic serialization.
    assert_eq!(decoded.to_json_bytes().unwrap(), bytes);

    // Nonexistent key round-trips cleanly.
    let missing = RegistrySnapshot::missing();
    assert_eq!(
        RegistrySnapshot::from_json_bytes(&missing.to_json_bytes().unwrap()).unwrap(),
        missing
    );

    // Bounds: too many values.
    let mut too_many = RegistryNode::default();
    for i in 0..=MAX_REGISTRY_VALUES {
        too_many
            .values
            .insert(format!("v{i:04}"), RegistryValue::Dword(i as u32));
    }
    assert!(
        RegistrySnapshot::existing(too_many)
            .to_json_bytes()
            .is_err()
    );

    // Bounds: excessive subkey count.
    let mut too_many_subkeys = RegistryNode::default();
    for i in 0..=MAX_REGISTRY_SUBKEYS {
        too_many_subkeys
            .subkeys
            .insert(format!("sub{i:04}"), RegistryNode::default());
    }
    assert!(
        RegistrySnapshot::existing(too_many_subkeys)
            .to_json_bytes()
            .is_err()
    );

    // Bounds: excessive depth.
    let mut deep = RegistryNode::default();
    for _ in 0..=MAX_REGISTRY_DEPTH {
        let mut parent = RegistryNode::default();
        parent.subkeys.insert("sub".into(), deep);
        deep = parent;
    }
    assert!(RegistrySnapshot::existing(deep).to_json_bytes().is_err());
}

#[test]
fn registry_first_launch_nonexistent_key_restores_to_missing_and_replays_per_device() {
    let s = Scratch::new();
    let reg = FakeRegistry::default();
    let store = reg.attach(s.store());
    let key = r"HKCU\Software\Studio\SpaceGame".to_owned();
    let keys = std::slice::from_ref(&key);

    // Key does not exist on PC yet.
    assert!(!reg.get(&key).existed);

    // First launch on TV: keeps missing state, game creates key with 4K settings.
    let id1 = uuid::Uuid::new_v4().to_string();
    let begun = store
        .begin_with_registry(&id1, "app", "SpaceGame", "tv", "TV", &[], keys, &|| {
            NONE.clone()
        })
        .unwrap();
    assert_eq!(begun.report.first, vec![key.clone()]);
    reg.set(&key, reg_dword("Width", 3840));
    let report = store.finish(&begun.id).unwrap();
    assert_eq!(report.saved, vec![key.clone()]);
    assert_eq!(report.restored, vec![key.clone()]);
    assert!(!reg.get(&key).existed, "PC returns to nonexistent key");
    assert!(store.saved_registry("app", "tv", &key));
    assert!(!store.saved_registry("app", "deck", &key));

    // Second launch on TV: TV's 3840 snapshot is placed back in the registry!
    let id2 = uuid::Uuid::new_v4().to_string();
    let begun2 = store
        .begin_with_registry(&id2, "app", "SpaceGame", "tv", "TV", &[], keys, &|| {
            NONE.clone()
        })
        .unwrap();
    assert_eq!(begun2.report.placed, vec![key.clone()]);
    assert_eq!(reg.get(&key), reg_dword("Width", 3840));
    store.finish(&begun2.id).unwrap();
    assert!(!reg.get(&key).existed);

    // Clear saved copies for TV: snapshot removed cleanly.
    let removed = store.clear_device("app", "tv", &|| NONE.clone()).unwrap();
    assert!(removed >= 1);
    assert!(!store.saved_registry("app", "tv", &key));
}

#[test]
fn registry_swap_recovers_after_crash_and_supports_hand_over() {
    let s = Scratch::new();
    let reg = FakeRegistry::default();
    let store = reg.attach(s.store());
    let key = r"HKCU\Software\Studio\Racer".to_owned();
    let keys = std::slice::from_ref(&key);
    let (written_file, file_path) = s.file("video.ini", "pc-ini");
    let files = [(written_file.clone(), file_path.clone())];

    reg.set(&key, reg_dword("FPS", 120));

    // Mixed file + registry swap on TV, then hand over to Deck, then crash (recover).
    let id = uuid::Uuid::new_v4().to_string();
    let begun = store
        .begin_with_registry(&id, "app", "Racer", "tv", "TV", &files, keys, &|| {
            NONE.clone()
        })
        .unwrap();
    std::fs::write(&file_path, "tv-ini").unwrap();
    reg.set(&key, reg_dword("FPS", 60));

    // Hand over mid-session from TV to Deck: TV gets 60 FPS, Deck gets what changes next.
    let moved = store.hand_over(&begun.id, "deck", "Deck").unwrap();
    assert_eq!(moved.saved, vec![written_file.clone(), key.clone()]);
    assert!(store.saved_registry("app", "tv", &key));

    std::fs::write(&file_path, "deck-ini").unwrap();
    reg.set(&key, reg_dword("FPS", 40));

    // Crash recovery finishes both file and registry swap and puts PC's originals back.
    let recovered = store.recover(&|| NONE.clone()).unwrap();
    assert_eq!(recovered.len(), 1);
    assert!(recovered[0].1.is_ok());
    assert_eq!(text(&file_path), "pc-ini");
    assert_eq!(reg.get(&key), reg_dword("FPS", 120));
    assert!(store.saved_registry("app", "deck", &key));
    assert!(store.journal().unwrap().swaps.is_empty());
}

#[test]
fn manual_release_restores_pc_registry_original_even_when_reading_device_key_fails() {
    let s = Scratch::new();
    let reg = FakeRegistry::default();
    let key = r"HKCU\Software\Studio\WedgedGame".to_owned();
    let keys = std::slice::from_ref(&key);
    reg.set(&key, reg_dword("Quality", 4));

    let fail_reads = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let reader_map = reg.clone();
    let reader_fail = fail_reads.clone();
    let writer_map = reg.clone();
    let store = s.store().with_registry(
        Box::new(move |k| {
            if reader_fail.load(std::sync::atomic::Ordering::Acquire) {
                anyhow::bail!("simulated oversized or unreadable registry subtree");
            }
            Ok(reader_map.get(k))
        }),
        Box::new(move |k, snapshot| {
            writer_map.set(k, snapshot.clone());
            Ok(())
        }),
    );

    let id = uuid::Uuid::new_v4().to_string();
    let begun = store
        .begin_with_registry(&id, "app", "WedgedGame", "tv", "TV", &[], keys, &|| {
            NONE.clone()
        })
        .unwrap();
    reg.set(&key, reg_dword("Quality", 1));
    fail_reads.store(true, std::sync::atomic::Ordering::Release);

    // Normal finish refuses to lose the device's modified key.
    assert!(store.finish(&begun.id).is_err());
    assert_eq!(reg.get(&key), reg_dword("Quality", 1));

    // Manual "Put back now" (Mode::Release) warns and still restores the PC's original snapshot.
    let report = store.release(&begun.id).unwrap();
    assert_eq!(report.restored, vec![key.clone()]);
    assert!(
        report
            .warnings
            .iter()
            .any(|w| w.contains("could not be read")),
        "{:?}",
        report.warnings
    );
    assert_eq!(reg.get(&key), reg_dword("Quality", 4));
    assert!(store.journal().unwrap().swaps.is_empty());
}

mod write_game_tests {
    use super::super::*;

    #[test]
    fn write_game_creates_missing_file_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(&dir.path().join("store"), game_files::as_host);
        let target = dir.path().join("game.ini");
        store.write_game(&target, b"fps=120\n").unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"fps=120\n");
    }
}

#[cfg(unix)]
#[test]
fn a_linux_file_is_taken_and_keeps_its_slashes() {
    let home = |name: &str| (name == "HOME").then(|| "/home/player/".to_owned());
    for (path, expected) in [
        ("/srv/game/Settings.ini", "/srv/game/Settings.ini"),
        ("%HOME%/.config/game.ini", "/home/player/.config/game.ini"),
        ("%HOME%\\game.ini", "/home/player/game.ini"),
    ] {
        assert_eq!(paths::expand(path, home).unwrap().to_str(), Some(expected));
    }
    for refused in [
        "//server/share/a.ini",
        "/srv/../etc/passwd",
        "/srv/game/",
        "game.ini",
    ] {
        assert!(paths::expand(refused, home).is_err(), "{refused}");
    }
}
