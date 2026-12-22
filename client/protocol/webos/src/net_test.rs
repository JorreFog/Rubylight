//! The network test a failed start offers on the TV: whether this network lets a stream's ports
//! out. The probes are the shared ones (`nightjar_core::connectivity`), against the test server
//! the desktop asks (`desktop/src/conn_test.rs`). It never touches the PC and runs only when asked.

use std::sync::mpsc::{Receiver, channel};

use nightjar_core::connectivity::{INCONCLUSIVE, VALID_FLAGS, test_client_connectivity};
use nightjar_desktop_config::hosts_types::Waker;
use nightjar_desktop_ui::conn_test::Outcome;

use crate::logf;

/// Moonlight's test server for desktop clients, and the port that shows whether it can be reached.
const SERVER: &str = "qt.conntest.moonlight-stream.org";
const REFERENCE_PORT: u16 = 443;

/// Runs the test on its own thread; `waker` runs once the answer is in.
pub fn start(waker: Waker) -> Receiver<Outcome> {
    let (tx, rx) = channel();
    let spawned = std::thread::Builder::new()
        .name("Network test".into())
        .spawn(move || {
            let failing = test_client_connectivity(SERVER, REFERENCE_PORT, VALID_FLAGS);
            logf!("network test: ports without an answer {failing:#x}");
            let _ = tx.send(outcome(failing));
            waker();
        });
    if let Err(e) = spawned {
        logf!("the network test could not start: {e}");
    }
    rx
}

/// `failing`: the flags of the ports that did not answer. Any closed one may block a stream.
fn outcome(failing: u32) -> Outcome {
    match failing {
        0 => Outcome::Clear,
        INCONCLUSIVE => Outcome::Unknown,
        _ => Outcome::Blocked,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_closed_port_blocks_and_an_unreachable_server_says_nothing() {
        assert_eq!(outcome(0), Outcome::Clear);
        assert_eq!(outcome(0x0800), Outcome::Blocked);
        assert_eq!(outcome(VALID_FLAGS), Outcome::Blocked);
        assert_eq!(outcome(INCONCLUSIVE), Outcome::Unknown);
    }
}
