//! The host's virtual sink on a PipeWire of the test's own: no device, no desktop sound.
//! Skips, saying so, where PipeWire or WirePlumber is not installed.
#![cfg(target_os = "linux")]
use rubylight_linux_io::{audio::Loopback, audio_route::Route};
use std::{
    path::Path,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

struct Server(Vec<Child>);
impl Drop for Server {
    fn drop(&mut self) {
        for child in self.0.iter_mut().rev() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}
/// PipeWire and a session manager without hardware, reached only through `directory`.
fn serve(directory: &Path) -> Option<Server> {
    let profile = directory.join("wireplumber/wireplumber.conf.d");
    std::fs::create_dir_all(&profile).unwrap();
    std::fs::write(
        profile.join("80-no-hardware.conf"),
        "wireplumber.profiles = { main = { hardware.audio = disabled, hardware.bluetooth = disabled, \
         hardware.video-capture = disabled, support.logind = disabled, support.reserve-device = disabled } }\n",
    )
    .unwrap();
    let mut server = Server(Vec::new());
    for program in ["pipewire", "wireplumber"] {
        let child = Command::new(program)
            .env("XDG_RUNTIME_DIR", directory)
            .env("PIPEWIRE_RUNTIME_DIR", directory)
            .env("XDG_CONFIG_HOME", directory)
            .env("XDG_STATE_HOME", directory)
            .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent")
            .env_remove("PIPEWIRE_REMOTE")
            .env_remove("DISPLAY")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        match child {
            Ok(child) => server.0.push(child),
            Err(error) => {
                eprintln!("not run: {program}: {error}");
                return None;
            }
        }
        let until = Instant::now() + Duration::from_secs(5);
        while !directory.join("pipewire-0").exists() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    Some(server)
}

#[test]
fn the_hosts_sink_delivers_one_packet_per_cycle() {
    let directory = tempfile::tempdir().unwrap();
    // SAFETY: the only test of this process, before it makes a thread that reads them.
    unsafe {
        std::env::set_var("XDG_RUNTIME_DIR", directory.path());
        std::env::set_var("PIPEWIRE_RUNTIME_DIR", directory.path());
        std::env::remove_var("PIPEWIRE_REMOTE");
    }
    let Some(_server) = serve(directory.path()) else {
        return;
    };
    let config = butterpollo_config::config::Config::parse("").unwrap();
    let until = Instant::now() + Duration::from_secs(10);
    // The session manager publishes the default devices a moment after it starts.
    let (_route, mut capture) = loop {
        let opened = Route::acquire(&config, directory.path(), false, 2).and_then(|route| {
            Loopback::new_sink_traced(2, &route.sink, true).map(|capture| (route, capture))
        });
        match opened {
            Ok(opened) => break opened,
            Err(error) if Instant::now() > until => panic!("{error:#}"),
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    };
    let mut trace = butterpollo_media_policy::audio_cadence::Trace::new();
    let mut packet = Vec::new();
    let mut packets = 0;
    let until = Instant::now() + Duration::from_secs(10);
    while packets < 100 && Instant::now() < until {
        capture.wait(Duration::from_millis(50));
        while capture.read_into(240, &mut packet).unwrap() {
            packets += 1;
        }
        capture.drain_trace(&mut trace);
    }
    assert!(packets >= 100, "only {packets} packets of silence arrived");
    // The first cycles may still run at the pace the graph had before.
    let late: Vec<_> = trace.captured.iter().skip(10).map(|c| c.frames).collect();
    assert!(late.iter().all(|frames| *frames == 240), "{late:?}");
}
