//! Checks `csrc/early.c`, which finds the pictures a window sends again between two frames.

#[repr(C)]
#[derive(Default)]
struct Early {
    last: u64,
    gaps: [u64; 7],
    suspect: u64,
    count: u32,
    trust: u32,
    recent: u32,
    even: bool,
}
unsafe extern "C" {
    fn rl_early(early: *mut Early, at: u64, until: *mut u64) -> bool;
    fn rl_early_shown(early: *mut Early, at: u64);
}
/// Which of the pictures drawn at these milliseconds are kept from the stream, and which are
/// late, as `cast.c` handles them.
fn run(times: impl IntoIterator<Item = u64>) -> (Vec<u64>, Vec<u64>) {
    let (mut early, mut held) = (Early::default(), None::<(u64, u64)>);
    let (mut dropped, mut late) = (vec![], vec![]);
    for at in times {
        if let Some((held_at, until)) = held.take() {
            if until < at * 1_000_000 {
                // SAFETY: a live struct laid out as in C.
                unsafe { rl_early_shown(&mut early, held_at * 1_000_000) };
                late.push(held_at);
            } else {
                dropped.push(held_at);
            }
        }
        let mut until = 0;
        // SAFETY: as above, and a live output.
        if unsafe { rl_early(&mut early, at * 1_000_000, &mut until) } {
            held = Some((at, until));
        }
    }
    (dropped, late)
}
/// Frames of a steady game from `start`, in whole milliseconds as KWin gives them.
fn frames(start: u64, fps: u64, count: u64) -> impl Iterator<Item = u64> {
    (0..count).map(move |frame| start + frame * 1000 / fps)
}

#[test]
fn pictures_sent_again_wait_once_the_game_proved_even() {
    let mut times: Vec<u64> = frames(1000, 120, 400).collect();
    let again: Vec<u64> = (20..400).step_by(40).map(|n| times[n] + 3).collect();
    times.extend(&again);
    times.sort_unstable();
    assert_eq!(run(times), (again[2..].to_vec(), vec![]));
}
#[test]
fn a_game_that_draws_faster_or_unevenly_keeps_its_frames() {
    let faster = frames(1000, 60, 60).chain(frames(2000, 120, 200));
    let (dropped, late) = run(faster);
    assert!(dropped.len() + late.len() <= 6, "{dropped:?} {late:?}");
    // One late frame, the next one on time again.
    let late_ones = frames(1000, 120, 400)
        .enumerate()
        .map(|(n, at)| match n % 9 {
            8 => at + 5,
            _ => at,
        });
    assert_eq!(run(late_ones), (vec![], vec![]));
}
#[test]
fn a_last_picture_is_shown_when_none_follows() {
    let mut times: Vec<u64> = frames(1000, 120, 100).collect();
    times.extend([times[20] + 3, times[40] + 3, times[99] + 3, times[99] + 500]);
    times.sort_unstable();
    assert_eq!(run(times.clone()), (vec![], vec![times[102]]));
}
