//! Plays a client's keyboard, mouse, touch and pen into the desktop, for `wev` or an evdev
//! monitor beside it to show what arrives. `input-check [output]`
#![cfg_attr(not(target_os = "linux"), allow(unused))]

#[cfg(not(target_os = "linux"))]
fn main() {}

#[cfg(target_os = "linux")]
fn main() -> anyhow::Result<()> {
    use butterpollo_input_policy::input::Input;
    use rubylight_linux_io::input::Injector;
    use std::time::{Duration, Instant};

    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();
    let output = std::env::args().nth(1).unwrap_or_default();
    let mut injector = Injector::new(&output, "disabled")?;
    let mut play = |name: &str, events: &[Input]| {
        let started = Instant::now();
        let errors = injector.apply_all(events);
        println!("{name}: {:.0?} {errors:?}", started.elapsed());
        // Deferred releases go out from here, as in the host's input loop.
        for _ in 0..12 {
            std::thread::sleep(Duration::from_millis(5));
            if let Err(error) = injector.refresh() {
                println!("  refresh: {error:#}");
            }
        }
        errors.is_empty()
    };
    let key = |key, down| Input::Keyboard {
        key,
        modifiers: 0,
        flags: 0,
        down,
    };
    let at = |x, y| Input::Absolute {
        x,
        y,
        width: 1000,
        height: 1000,
    };
    let button = |button, down| Input::MouseButton { button, down };
    let touch = |event, x| Input::Touch {
        event,
        id: 1,
        x,
        y: 0.5,
        pressure: 0.5,
        major: 0.,
        minor: 0.,
        rotation: u16::MAX,
    };
    let pen = |event, x| Input::Pen {
        event,
        tool: 1,
        buttons: 0,
        x,
        y: 0.5,
        pressure: 0.5,
        rotation: u16::MAX,
        tilt: u8::MAX,
        roll: u16::MAX,
    };
    // The devices are made on first use, and the desktop takes a moment to find them.
    play("wake", &[at(400, 400)]);
    std::thread::sleep(Duration::from_millis(1500));
    let mut good = true;
    good &= play("absolute", &[at(500, 500)]);
    good &= play("relative", &[Input::Relative { x: 10, y: -5 }]);
    for (name, number) in [
        ("left", 1),
        ("middle", 2),
        ("right", 3),
        ("back", 4),
        ("forward", 5),
    ] {
        good &= play(name, &[button(number, true)]);
        good &= play(name, &[button(number, false)]);
    }
    for (amount, horizontal) in [(120, false), (-30, false), (120, true)] {
        good &= play("scroll", &[Input::Scroll { amount, horizontal }]);
    }
    // A with Shift, Enter, an arrow, a numpad key and the right Ctrl.
    good &= play("shift", &[key(0xa0, true), key(0x41, true)]);
    good &= play("shift", &[key(0x41, false), key(0xa0, false)]);
    for number in [0x0d, 0x26, 0x67, 0xa3, 0x70] {
        good &= play("key", &[key(number, true)]);
        good &= play("key", &[key(number, false)]);
    }
    good &= play("text", &[Input::Text("hé✓".into())]);
    good &= play("touch", &[touch(1, 0.4)]);
    good &= play("touch", &[touch(3, 0.6)]);
    good &= play("touch", &[touch(2, 0.6)]);
    good &= play("pen", &[pen(1, 0.4)]);
    good &= play("pen", &[pen(3, 0.6)]);
    good &= play("pen", &[pen(2, 0.6)]);
    injector.release_all();
    anyhow::ensure!(good, "some input was refused");
    Ok(())
}
