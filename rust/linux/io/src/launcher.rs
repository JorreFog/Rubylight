//! `butterpollo-start`: starts the host, or opens the console of the one that runs.
use anyhow::{Context, Result};
use std::{
    net::{SocketAddr, TcpStream},
    time::{Duration, Instant},
};

pub fn show_error(error: &str) {
    if crate::tray::try_notify("Rubylight could not start", error).is_err() {
        use std::io::Write;
        let _ = writeln!(std::io::stderr(), "Rubylight could not start: {error}");
    }
}

fn answers(port: u16) -> bool {
    TcpStream::connect_timeout(
        &SocketAddr::from(([127, 0, 0, 1], port)),
        Duration::from_millis(300),
    )
    .is_ok()
}

pub fn run() -> Result<()> {
    let config = butterpollo_session::paths::portable_profile()?;
    let port = butterpollo_config::config::Config::load(&config.join("sunshine.conf"))
        .and_then(|c| c.port())
        .unwrap_or(47989);
    let console = port + 1;
    if !answers(console) {
        let unit = std::process::Command::new("systemctl")
            .args(["--user", "start", "rubylight.service"])
            .status()
            .is_ok_and(|s| s.success());
        if !unit {
            let program = std::env::current_exe()?.with_file_name("butterpollo");
            crate::process::Process::spawn_detached(
                &program,
                &[],
                crate::process::Target::User { elevated: false },
            )
            .context("start butterpollo")?;
        }
        let end = Instant::now() + Duration::from_secs(20);
        while !answers(console) {
            anyhow::ensure!(
                Instant::now() < end,
                "the host did not answer on port {console}; see its log in {}",
                config.display()
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    crate::tray::open_web(port)
}
