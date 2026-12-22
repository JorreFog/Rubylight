//! What the shared PC details page asks of a PC on the TV: the remote access test and the Nucleus
//! Co-op sessions. Their state and words are the desktop's (`nightjar_desktop_ui::host_page`,
//! `coop_page`), as is the bridge to the PC (`desktop/src/page_hosts.rs`).

use std::sync::Arc;

use nightjar_core::http::{Coop, CoopJoined, Error, HostClient, RemoteCheck};
use nightjar_desktop_config::hosts_types::Waker;
use nightjar_desktop_ui::coop_page::{CoopSessions, CoopSource};
use nightjar_desktop_ui::host_page::{RemoteAccess, RemoteProbe};
use nightjar_desktop_ui::hosts_model::Host;

/// One page's own client: leaving the page cancels its requests and nothing else.
struct PageClient(HostClient);

impl RemoteProbe for PageClient {
    fn check(&self, unique_id: &str) -> Result<RemoteCheck, Error> {
        self.0.remote_check(unique_id)
    }
    fn cancel(&self) {
        self.0.cancel_pending_requests();
    }
}

impl CoopSource for PageClient {
    fn coop(&self) -> Result<Coop, Error> {
        self.0.coop()
    }
    fn join(&self, session: u32) -> Result<CoopJoined, Error> {
        self.0.join_coop(session)
    }
    fn cancel(&self) {
        self.0.cancel_pending_requests();
    }
}

/// Checks that `host` answers at its address, unless a check runs. One that cannot start says why
/// on the page.
pub fn start_check(
    remote: &mut RemoteAccess,
    host: &Host,
    client: Result<HostClient, String>,
    waker: Waker,
) {
    if remote.running() {
        return;
    }
    match client {
        Ok(client) => remote.start(
            host.id,
            Arc::new(PageClient(client.detached())),
            host.record.server_id().to_owned(),
            waker,
        ),
        Err(error) => remote.fail(host.id, error),
    }
}

/// Opens the co-op sessions of `host`; the launcher starts the slot a join got (`Command::Launch`).
pub fn open_coop(
    coop: &mut CoopSessions,
    host: &Host,
    client: Result<HostClient, String>,
    waker: Waker,
) {
    match client {
        Ok(client) => coop.open(host.id, Arc::new(PageClient(client.detached())), waker),
        Err(error) => coop.fail(host.id, error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nightjar_desktop_config::config::HostRecord;
    use nightjar_desktop_ui::host_page::CheckState;

    #[test]
    fn a_page_that_cannot_reach_its_pc_says_why_on_the_page() {
        let host = Host::new(7, HostRecord::default());
        let waker: Waker = Arc::new(|| {});
        let gone = || Err("This PC is no longer in your list.".to_owned());

        let mut remote = RemoteAccess::default();
        start_check(&mut remote, &host, gone(), waker.clone());
        assert!(matches!(remote.state_for(7), Some(CheckState::Done(_))));
        assert!(!remote.running());

        let mut coop = CoopSessions::default();
        open_coop(&mut coop, &host, gone(), waker);
        assert_eq!(
            coop.failure_for(7),
            Some("This PC is no longer in your list.")
        );
    }
}
