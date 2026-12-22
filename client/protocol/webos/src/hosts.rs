//! The PCs the TV knows, on the engine's shared [`HostManager`] (the same `hosts.json`, polling
//! and pairing Android uses), with mDNS discovery and the slow requests (pairing, app lists,
//! quitting, waking) on worker threads that report back as [`Event`]s.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr};
use std::path::Path;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use nightjar_core::connect::launch::is_retryable_http_error;
use nightjar_core::hosts::manager::{HostManager, HostSnapshot, LinkAddOutcome};
use nightjar_core::hosts::pairing::{PairSecret, execute_pair_for_entry};
use nightjar_core::hosts::{EndpointSlot, HostEntry};
use nightjar_core::http::{Error as HttpError, HostClient};
use nightjar_desktop_config::config::HostRecord;
use nightjar_desktop_config::failure_text;
use nightjar_desktop_config::strings::{en, tr};
use nightjar_desktop_ui::hosts as words;
use nightjar_policy::hosts::DEFAULT_HTTP_PORT;
use nightjar_policy::hosts::pairing::PairFailureKind;
use nightjar_policy::http::{App, ServerInfo};

use crate::app::{AddedPc, Event, send_event};
use crate::logf;

/// Disk budget for cached box-art thumbnails under `<data_dir>/covers/` (40 MiB).
const COVER_DISK_BUDGET: u64 = 40 * 1024 * 1024;
/// High-water mark above [`COVER_DISK_BUDGET`] before scanning the disk cache to prune.
const COVER_DISK_HIGH_WATER: u64 = COVER_DISK_BUDGET + 4 * 1024 * 1024;

/// What the cache holds for a game whose PC has no cover. Never an empty file: a power cut leaves
/// those where a cover was being written.
const NO_COVER: &[u8] = b"no cover";
/// The most memory a decoded cover may take: a TV gives an app little, and draws the cover at
/// 360x480.
const COVER_DECODE_BYTES: u64 = 96 * 1024 * 1024;
/// The most pixels a cover may have on a side. A progressive JPEG's coefficients take about twice
/// the decoded picture's memory on top, which the limit above does not count.
const COVER_MOST_SIDE: u32 = 4096;

const MDNS_SERVICE: &str = "_nvstream._tcp.local.";

/// Build the request from the same snapshot used for identity and pairing checks.
fn request_client(manager: &HostManager, selected: &HostSnapshot) -> Result<HostClient, String> {
    let endpoint = selected.request_endpoint();
    manager
        .pool()
        .take(
            &endpoint.address,
            endpoint.port,
            selected.request_https_port(),
            selected.entry.server_certificate_der().as_deref(),
        )
        .map(|(client, _)| client)
        .map_err(|e| e.to_string())
}

/// Keep the expected server ID and TLS pin from one registry snapshot.
pub struct SelectedClient {
    client: HostClient,
    server_id: String,
}

impl SelectedClient {
    pub fn verify(&self) -> Result<(HostClient, ServerInfo), Refusal> {
        let info = self
            .client
            .server_info_https()
            .map_err(|e| Refusal::of(&e))?;
        verify_identity(&self.server_id, &info)?;
        Ok((self.client.detached(), info))
    }
}

/// Why a request to the PC failed, for the player, and whether asking again can help.
pub struct Refusal {
    pub text: String,
    /// The connection failed, not the PC's answer: a recovery tries again.
    pub retry: bool,
}

impl Refusal {
    pub fn of(error: &HttpError) -> Self {
        Self {
            text: request_text(error),
            retry: is_retryable_http_error(error),
        }
    }
}

impl From<String> for Refusal {
    fn from(text: String) -> Self {
        Self { text, retry: false }
    }
}

impl From<Refusal> for String {
    fn from(refusal: Refusal) -> Self {
        refusal.text
    }
}

const NOT_PAIRED: &str = en("This PC is not paired.");

/// A request to the PC that failed, for the player; the error itself goes to the log.
pub fn request_text(error: &HttpError) -> String {
    logf!("the request to the PC failed: {error}");
    match error {
        HttpError::CertificateMismatch => tr(failure_text::ANOTHER_PC_ANSWERS).into(),
        HttpError::NotPaired => tr(NOT_PAIRED).into(),
        HttpError::Status { code, message } => failure_text::refused_text(*code, message),
        _ => failure_text::unreachable_text().into(),
    }
}

fn verify_identity(server_id: &str, info: &ServerInfo) -> Result<(), String> {
    if server_id.is_empty() || info.unique_id != server_id {
        return Err(tr("A different PC answered at this address.").into());
    }
    if !info.paired {
        return Err(tr(NOT_PAIRED).into());
    }
    Ok(())
}

/// How often the network is asked again while no PC is known, as on the desktop
/// (`SEARCH_AGAIN_AFTER` in `desktop/src/hosts/poll.rs`): the search itself asks ever more rarely,
/// and a PC whose streaming app started a minute later would wait for nothing.
const SEARCH_AGAIN_AFTER: Duration = Duration::from_secs(20);

/// The search for PCs on the network.
#[derive(Default)]
struct Search {
    daemon: Option<mdns_sd::ServiceDaemon>,
    /// When the network was last asked; None while no search runs.
    asked: Option<Instant>,
    /// A PC was known since the player last searched: one the player then removes doesn't come
    /// back by itself.
    answered: bool,
}

impl Search {
    /// Whether to ask the network again at `now`, with the list of PCs `empty` or not.
    fn due(&mut self, empty: bool, now: Instant) -> bool {
        self.answered |= !empty;
        !self.answered
            && self
                .asked
                .is_some_and(|at| now.saturating_duration_since(at) >= SEARCH_AGAIN_AFTER)
    }

    /// The network was asked at `now`, or could not be (`started` false): no search runs then.
    fn asked(&mut self, started: bool, now: Instant) {
        self.asked = started.then_some(now);
    }
}

pub struct Hosts {
    manager: HostManager,
    events: Sender<Event>,
    search: Search,
    adding: Arc<Mutex<HashSet<EndpointSlot>>>,
    /// The PCs being read again on a worker, and whether another read was asked for meanwhile.
    refreshing: Arc<Mutex<HashMap<String, bool>>>,
    covers: Sender<CoverJob>,
}

/// What a host's native API said (Rubylight and hosts like it): read on a worker, put into the
/// interface's model as the desktop does (`desktop/src/hosts/native.rs`, `events.rs`).
pub struct NativeRead {
    pub capabilities: nightjar_core::http::NativeCapabilities,
    pub library: Option<nightjar_core::http::NativeLibrary>,
    pub session: Result<rubylight_native_api::session::Session, String>,
    pub update: Option<nightjar_core::http::HostUpdate>,
    pub pairing_requests: Vec<nightjar_core::http::PairingRequest>,
}

/// One cover the interface asked for.
struct CoverJob {
    uuid: String,
    app_id: i32,
    version: String,
    client: Result<HostClient, String>,
}

impl Hosts {
    pub fn open(events: Sender<Event>) -> Result<Self, String> {
        let dir = crate::paths::data_dir();
        let manager = HostManager::open(&dir, None).map_err(|e| e.to_string())?;
        manager.pool().set_device_name("LG TV (Nightjar)");
        let tx = events.clone();
        manager.set_listener(Some(Arc::new(move |_snapshot: &HostSnapshot| {
            send_event(&tx, Event::HostsChanged);
        })));
        // Each poll is a fresh TLS handshake on a weak TV CPU: stretch the steady-state
        // cadence, and pause polling entirely while streaming (see `App::sync_host_polling`).
        manager.set_poll_cadence(5_000, 12_000);
        manager.start_polling();
        let covers = start_cover_worker(events.clone());
        let mut hosts = Self {
            manager,
            events,
            search: Search::default(),
            adding: Arc::new(Mutex::new(HashSet::new())),
            refreshing: Arc::new(Mutex::new(HashMap::new())),
            covers,
        };
        hosts.search_again();
        Ok(hosts)
    }

    /// A client for one request to `uuid`, pinned to its certificate once paired.
    pub fn client(&self, uuid: &str) -> Result<HostClient, String> {
        self.selected_client(uuid).map(|selected| selected.client)
    }

    pub fn selected_client(&self, uuid: &str) -> Result<SelectedClient, String> {
        let reach = self
            .manager
            .get_snapshot(uuid)
            .ok_or(tr("This PC is no longer in your list."))?;
        Ok(SelectedClient {
            client: request_client(&self.manager, &reach)?,
            server_id: reach.entry.server_id().to_owned(),
        })
    }

    pub fn endpoint(&self, uuid: &str) -> Option<EndpointSlot> {
        self.manager
            .get_snapshot(uuid)
            .map(|s| s.request_endpoint())
    }

    /// Parks or resumes the background serverinfo polls. Paused while a stream is
    /// connecting or running; resuming forces one immediate pass per PC.
    pub fn set_polling_paused(&self, paused: bool) {
        self.manager.set_polling_paused(paused);
    }

    /// Reads a PC again on a worker: one that is off waits out its connection timeouts there,
    /// not on the interface, which reads every PC when the app comes back to the foreground. A
    /// read asked for while one runs follows it once.
    pub fn refresh(&self, uuid: &str) {
        {
            let mut busy = self.refreshing.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(again) = busy.get_mut(uuid) {
                *again = true;
                return;
            }
            busy.insert(uuid.to_owned(), false);
        }
        let manager = self.manager.clone();
        let refreshing = Arc::clone(&self.refreshing);
        let uuid = uuid.to_owned();
        std::thread::spawn(move || {
            loop {
                manager.poll_host(&uuid, true);
                let mut busy = refreshing.lock().unwrap_or_else(|e| e.into_inner());
                if busy.get(&uuid) == Some(&true) {
                    busy.insert(uuid.clone(), false);
                    continue;
                }
                busy.remove(&uuid);
                break;
            }
        });
    }

    /// Whether the network is being searched for PCs.
    pub fn searching(&self) -> bool {
        self.search.asked.is_some()
    }

    /// Looks for PCs on the network from the start: also when a search runs that found nothing, or
    /// none could start (the network was not up yet). True when it runs now.
    pub fn search_again(&mut self) -> bool {
        self.search.answered = false;
        self.ask_network()
    }

    /// While no PC is known (`empty`), asks the network again every [`SEARCH_AGAIN_AFTER`].
    pub fn keep_searching(&mut self, empty: bool, now: Instant) {
        if self.search.due(empty, now) {
            self.ask_network();
        }
    }

    fn ask_network(&mut self) -> bool {
        let started = self.browse().is_some();
        self.search.asked(started, Instant::now());
        started
    }

    /// Asks the network for its PCs now. A browse for the same service takes the place of the one
    /// before it in the daemon, whose thread then ends, and starts over at one query a second.
    fn browse(&mut self) -> Option<()> {
        let daemon = match self.search.daemon.take() {
            Some(daemon) => daemon,
            None => mdns_sd::ServiceDaemon::new()
                .map_err(|e| logf!("mdns: {e}"))
                .ok()?,
        };
        let receiver = match daemon.browse(MDNS_SERVICE) {
            Ok(receiver) => receiver,
            Err(e) => {
                logf!("mdns browse: {e}");
                // The next search starts with a daemon of its own.
                let _ = daemon.shutdown();
                return None;
            }
        };
        self.search.daemon = Some(daemon);
        let manager = self.manager.clone();
        let adding = self.adding.clone();
        let events = self.events.clone();
        std::thread::Builder::new()
            .name("mdns".into())
            .spawn(move || {
                while let Ok(event) = receiver.recv() {
                    let mdns_sd::ServiceEvent::ServiceResolved(service) = event else {
                        continue;
                    };
                    let mut addresses: Vec<IpAddr> = service
                        .addresses
                        .iter()
                        .map(|a| a.to_ip_addr())
                        .filter(|a| !a.is_loopback())
                        .collect();
                    addresses.sort_by_key(|a| !a.is_ipv4());
                    let Some(address) = addresses.first().map(ToString::to_string) else {
                        continue;
                    };
                    add_in_background(&manager, &adding, &events, address, service.port, false);
                }
            })
            .map(drop)
            .ok()
    }

    /// Adds a PC by the address the person typed.
    pub fn add_manual(&self, address: String) {
        let (address, port) = split_port(&address);
        add_in_background(
            &self.manager,
            &self.adding,
            &self.events,
            address,
            port,
            true,
        );
    }

    pub fn remove(&self, uuid: &str) {
        if let Err(e) = self.manager.remove_computer(uuid) {
            save_failed(&self.events, "the removed PC", e);
        }
        send_event(&self.events, Event::HostsChanged);
    }

    /// Pairs with a PIN the person types into the PC (Sunshine's PIN page), or with the one-time PIN
    /// and passphrase the PC's web page made.
    pub fn pair(&self, uuid: &str, secret: PairSecret) {
        let manager = self.manager.clone();
        let events = self.events.clone();
        let uuid = uuid.to_owned();
        let reach = manager.get_snapshot(&uuid);
        std::thread::spawn(move || {
            let result = (|| -> Result<(), String> {
                let reach = reach.ok_or(tr("This PC is no longer in your list."))?;
                let client = request_client(&manager, &reach)?;
                let der = execute_pair_for_entry(&client, &secret, &reach.entry, false)
                    .map_err(|kind| pair_failure(kind, client.take_pairing_refusal()))?;
                manager
                    .save_pairing(&reach, &der)
                    .map_err(|e| e.to_string())?;
                manager.poll_host(&uuid, true);
                Ok(())
            })();
            if let Err(e) = &result {
                logf!("pairing failed: {e}");
            }
            send_event(&events, Event::Paired { uuid, result });
        });
    }

    pub fn load_apps(&self, uuid: &str) {
        let events = self.events.clone();
        let uuid = uuid.to_owned();
        let client = self.selected_client(&uuid);
        std::thread::spawn(move || {
            let result = (|| -> Result<(Vec<App>, Box<ServerInfo>), String> {
                let (client, info) = client?.verify()?;
                let mut apps = client
                    .app_list(&info.capabilities)
                    .map_err(|e| request_text(&e))?;
                apps.retain(|a| a.id > 0 || !a.uuid.is_empty());
                Ok((apps, Box::new(info)))
            })();
            send_event(&events, Event::Apps { uuid, result });
        });
    }

    /// Asks for one game's cover; it arrives as `Event::Cover`, `Event::CoverMissing`, or
    /// `Event::CoverFailed`.
    pub fn load_cover(&self, uuid: &str, app_id: i32, version: &str) {
        let _ = self.covers.send(CoverJob {
            uuid: uuid.to_owned(),
            app_id,
            version: version.to_owned(),
            client: self.client(uuid),
        });
    }

    /// Reads `uuid`'s native API on a worker; the answer arrives as `Event::Native`.
    pub fn load_native(&self, uuid: &str) {
        let events = self.events.clone();
        let uuid = uuid.to_owned();
        let client = self.client(&uuid);
        std::thread::Builder::new()
            .name("native".into())
            .spawn(move || {
                let result = (|| -> Result<Box<NativeRead>, String> {
                    let client = client?;
                    let capabilities = client
                        .native_capabilities_with_files()
                        .map_err(|e| e.to_string())?;
                    let library = client
                        .library()
                        .map_err(|e| logf!("native library of {uuid} not read: {e}"))
                        .ok();
                    let update = capabilities
                        .capabilities
                        .features
                        .iter()
                        .any(|f| f == nightjar_core::http::FEATURE_UPDATE)
                        .then(|| client.host_update().ok())
                        .flatten();
                    let pairing_requests = if capabilities.may_approve_pairing() {
                        client
                            .pairing_requests()
                            .map(|r| r.requests)
                            .unwrap_or_default()
                    } else {
                        Vec::new()
                    };
                    let session = client.session().map_err(|e| e.to_string());
                    Ok(Box::new(NativeRead {
                        capabilities,
                        library,
                        session,
                        update,
                        pairing_requests,
                    }))
                })();
                if let Err(e) = &result {
                    logf!("native API of {uuid} not read: {e}");
                }
                send_event(&events, Event::Native { uuid, result });
            })
            .ok();
    }

    /// The engine's view of every PC, for the interface's model.
    pub fn snapshots(&self) -> Vec<HostSnapshot> {
        self.manager.snapshots()
    }

    /// Runs `save`, the interface's change to `hosts.json` (per-PC settings), and takes it in. No
    /// poll writes the file in between.
    pub fn save_and_reload(
        &self,
        save: impl FnOnce() -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        self.manager.save_and_reload(save)
    }

    /// Keeps the interface's change for this run when it could not be saved: the next poll would
    /// bring back what the engine knew before.
    pub fn keep_unsaved(&self, records: &[HostRecord]) {
        for pc in records {
            self.manager
                .keep_unsaved(&pc.unique_id, &pc.quit_on_leave, &pc.own_wake_macs);
        }
    }

    pub fn rename(&self, uuid: &str, alias: &str) {
        let alias = alias.trim();
        if let Err(e) = self
            .manager
            .rename_computer(uuid, (!alias.is_empty()).then_some(alias))
        {
            not_changed(&self.events, NAME_KEPT, &e);
        }
        send_event(&self.events, Event::HostsChanged);
    }

    /// Keeps to one of the PC's addresses, or with `None` to whichever answers. The host manager
    /// keeps the choice: `hosts.json` alone would lose it at the next poll.
    pub fn pin_address(&self, uuid: &str, address: Option<&str>) {
        let Some(pc) = self.manager.get_snapshot(uuid) else {
            return;
        };
        let endpoint = address.and_then(|address| pinned_slot(&pc.entry, address));
        match self.manager.pin_address(uuid, endpoint) {
            Ok(true) => self.refresh(uuid),
            Ok(false) => {
                let text = tr("Another PC uses this address now, so it was not chosen.");
                send_event(&self.events, Event::Toast(text.into()));
            }
            Err(e) => not_changed(&self.events, ADDRESS_KEPT, &e),
        }
        send_event(&self.events, Event::HostsChanged);
    }

    /// Unpairs on the PC where it answers, and forgets its certificate here either way.
    pub fn unpair(&self, uuid: &str) {
        let manager = self.manager.clone();
        let events = self.events.clone();
        let uuid = uuid.to_owned();
        let client = self.client(&uuid);
        std::thread::spawn(move || {
            if let Ok(client) = client
                && let Err(e) = nightjar_core::hosts::pairing::execute_unpair_verified(&client)
            {
                logf!("unpair {uuid}: {e:?}");
            }
            if let Err(e) = manager.forget_certificate(&uuid) {
                save_failed(&events, "the unpaired PC", e);
            }
            manager.poll_host(&uuid, true);
            send_event(&events, Event::HostsChanged);
        });
    }

    /// Closing from the PC list must also finish before a reconnect starts.
    pub fn quit_app(&self, uuid: &str) {
        let events = self.events.clone();
        let uuid = uuid.to_owned();
        let client = self.client(&uuid);
        crate::stream::spawn_host_teardown(move || {
            let result = client.and_then(crate::quit::quit_app);
            send_event(&events, Event::Quit { uuid, result });
        });
    }

    /// Sends the PC's wake packets on a worker, for wake `run` of the interface's PC `host`.
    pub fn wake(&self, uuid: &str, host: u64, run: u64) {
        let Some(s) = self.manager.get_snapshot(uuid) else {
            return;
        };
        let shared = s.entry.shared.clone();
        let events = self.events.clone();
        std::thread::spawn(move || {
            let endpoints = vec![(shared.address.clone(), shared.http_port)];
            let target = nightjar_core::wol::WakeHost {
                mac: shared.mac.as_deref(),
                endpoints: &endpoints,
                wake_macs: &shared.wake_macs,
                wake_broadcasts: &shared.wake_broadcasts,
                own_wake_macs: &shared.own_wake_macs,
                fallback_http_port: DEFAULT_HTTP_PORT,
            };
            let links = nightjar_core::wol::Links {
                broadcasts: local_broadcasts(),
                ..Default::default()
            };
            let result = nightjar_core::wol::plan(&target, &links)
                .and_then(|plan| nightjar_core::wol::send_udp(&plan));
            send_event(&events, Event::Woke { host, run, result });
        });
    }

    pub fn shutdown(&self) {
        self.manager.shutdown();
    }
}

/// `address` with the port the PC answers on there.
fn pinned_slot(entry: &HostEntry, address: &str) -> Option<EndpointSlot> {
    let slots = entry.slots();
    [slots.local, slots.manual, slots.remote, slots.ipv6]
        .into_iter()
        .flatten()
        .find(|slot| slot.address == address)
        .or_else(|| {
            let port = match entry.shared.http_port {
                0 => DEFAULT_HTTP_PORT,
                port => port,
            };
            EndpointSlot::new(address, port)
        })
}

/// The host manager takes a new name or address only once it is saved, so the old one stays.
const NAME_KEPT: &str =
    en("The PC’s name was not changed: it could not be saved. The storage may be full.");
const ADDRESS_KEPT: &str =
    en("The PC’s address was not changed: it could not be saved. The storage may be full.");

/// Says every time that a change was not made; [`save_failed`] is for ones that apply unsaved.
fn not_changed(events: &Sender<Event>, text: &'static str, error: &std::io::Error) {
    logf!("{text} {error}");
    send_event(events, Event::Toast(tr(text).into()));
}

fn save_failed(events: &Sender<Event>, what: &'static str, error: std::io::Error) {
    send_event(events, Event::SaveFailed { what, error });
}

// A retained alternate can now belong to another service. Let the manager probe it.
fn reserve_add(
    adding: &Mutex<HashSet<EndpointSlot>>,
    address: String,
    port: u16,
    mut known: impl Iterator<Item = EndpointSlot>,
) -> Option<EndpointSlot> {
    let endpoint = EndpointSlot {
        address,
        port: if port == 0 { DEFAULT_HTTP_PORT } else { port },
    };
    if known.any(|current| current == endpoint) {
        return None;
    }
    adding
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert(endpoint.clone())
        .then_some(endpoint)
}

/// A typed address that a saved PC cannot be matched with still answered.
fn add_failure_text(why: LinkAddOutcome) -> String {
    match why {
        LinkAddOutcome::CertificateMismatch => tr(words::ANOTHER_PC_ANSWERS).to_owned(),
        LinkAddOutcome::Added | LinkAddOutcome::Unreachable => {
            failure_text::no_pc_there_text().to_owned()
        }
    }
}

fn add_in_background(
    manager: &HostManager,
    adding: &Arc<Mutex<HashSet<EndpointSlot>>>,
    events: &Sender<Event>,
    address: String,
    port: u16,
    manual: bool,
) {
    let known = if manual {
        Vec::new()
    } else {
        manager.snapshots()
    };
    let current = known.iter().map(HostSnapshot::request_endpoint);
    let Some(endpoint) = reserve_add(adding, address, port, current) else {
        return;
    };
    let manager = manager.clone();
    let adding = adding.clone();
    let events = events.clone();
    std::thread::spawn(move || {
        let mut entry = HostEntry::default();
        let address = &endpoint.address;
        entry.shared.address = address.clone();
        entry.shared.http_port = endpoint.port;
        entry.shared.manual = manual;
        let added = if manual {
            manager.add_typed_computer(entry)
        } else {
            manager
                .discover_computer(entry)
                .ok_or(LinkAddOutcome::Unreachable)
        };
        adding
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&endpoint);
        logf!(
            "add {address}: {}",
            match &added {
                Ok(_) => "found",
                Err(LinkAddOutcome::CertificateMismatch) => "answers as another PC",
                Err(_) => "no answer",
            }
        );
        if manual {
            let result = added
                .map(|s| AddedPc {
                    uuid: s.entry.shared.unique_id,
                    name: s.entry.shared.name,
                })
                .map_err(add_failure_text);
            let address = typed_address(&endpoint);
            send_event(&events, Event::Added { address, result });
        }
        send_event(&events, Event::HostsChanged);
    });
}

/// One thread fetches covers in the order asked, from the cache in the data folder or the PC. A
/// cover is cached shrunk under its art version, and a PC's placeholder as an empty file.
fn start_cover_worker(events: Sender<Event>) -> Sender<CoverJob> {
    let (tx, rx) = std::sync::mpsc::channel::<CoverJob>();
    let root = crate::paths::data_dir().join("covers");
    let _ = std::thread::Builder::new()
        .name("covers".into())
        .spawn(move || {
            let mut cache_bytes = prune_cover_disk_cache(&root, COVER_DISK_BUDGET);
            while let Ok(job) = rx.recv() {
                let dir = root.join(safe_name(&job.uuid));
                let _ = std::fs::create_dir_all(&dir);
                let file = dir.join(format!("{}-{}.png", job.app_id, safe_name(&job.version)));
                enum CoverOutcome {
                    Ready(image::RgbaImage),
                    Missing,
                    Transient,
                }
                let mut wrote_cache = false;
                let cover = match std::fs::read(&file) {
                    Ok(cached) if cached == NO_COVER => CoverOutcome::Missing,
                    Ok(cached) => match image::load_from_memory(&cached) {
                        Ok(img) => CoverOutcome::Ready(img.to_rgba8()),
                        Err(_) => {
                            let _ = std::fs::remove_file(&file);
                            CoverOutcome::Transient
                        }
                    },
                    Err(_) => match job.client.as_ref().map(|c| c.box_art(job.app_id)) {
                        Ok(Ok(bytes)) if nightjar_core::http::is_placeholder_box_art(&bytes) => {
                            if std::fs::write(&file, NO_COVER).is_ok() {
                                let freed = remove_stale_cover_versions(&dir, job.app_id, &file);
                                cache_bytes = cache_bytes.saturating_sub(freed);
                                wrote_cache = true;
                            }
                            CoverOutcome::Missing
                        }
                        Ok(Ok(bytes)) => match thumbnail(&bytes) {
                            Some(thumb) => {
                                let part = file.with_extension("part");
                                match thumb.save_with_format(&part, image::ImageFormat::Png) {
                                    Ok(()) => {
                                        let added = std::fs::metadata(&part).map_or(0, |m| m.len());
                                        if std::fs::rename(&part, &file).is_ok() {
                                            let freed = remove_stale_cover_versions(
                                                &dir, job.app_id, &file,
                                            );
                                            cache_bytes = cache_bytes
                                                .saturating_sub(freed)
                                                .saturating_add(added);
                                            wrote_cache = true;
                                        } else {
                                            let _ = std::fs::remove_file(&part);
                                        }
                                    }
                                    Err(e) => {
                                        let _ = std::fs::remove_file(&part);
                                        logf!("cover {} not cached: {e}", job.app_id);
                                    }
                                }
                                CoverOutcome::Ready(thumb)
                            }
                            None => CoverOutcome::Missing,
                        },
                        Ok(Err(e)) => {
                            logf!("cover {}: {e}", job.app_id);
                            CoverOutcome::Transient
                        }
                        Err(e) => {
                            logf!("cover {}: {e}", job.app_id);
                            CoverOutcome::Transient
                        }
                    },
                };
                if wrote_cache && cache_bytes > COVER_DISK_HIGH_WATER {
                    cache_bytes = prune_cover_disk_cache(&root, COVER_DISK_BUDGET);
                }
                let event = match cover {
                    CoverOutcome::Ready(cover) => {
                        let size = [cover.width() as usize, cover.height() as usize];
                        let image = egui::ColorImage::from_rgba_unmultiplied(size, cover.as_raw());
                        // Both the ambient backdrop and the 97-tap Gaussian hero wash are baked here
                        // off the ARM UI thread.
                        let ambient = nightjar_desktop_ui::ambient::bake(&image);
                        let prepared =
                            nightjar_desktop_ui::ambient::PreparedCover::from_cover(&image);
                        Event::Cover {
                            uuid: job.uuid,
                            app_id: job.app_id,
                            version: job.version,
                            image,
                            ambient,
                            prepared,
                        }
                    }
                    CoverOutcome::Missing => Event::CoverMissing {
                        uuid: job.uuid,
                        app_id: job.app_id,
                        version: job.version,
                    },
                    CoverOutcome::Transient => Event::CoverFailed {
                        uuid: job.uuid,
                        app_id: job.app_id,
                        version: job.version,
                    },
                };
                if !send_event(&events, event) {
                    return;
                }
            }
        });
    tx
}

/// Removes stale cached `{app_id}-*.png` files for `app_id` in `dir` other than `keep`,
/// returning the total bytes removed.
fn remove_stale_cover_versions(dir: &Path, app_id: i32, keep: &Path) -> u64 {
    let prefix = format!("{app_id}-");
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut freed = 0u64;
    for entry in entries.flatten() {
        let path = entry.path();
        if path == keep {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.starts_with(&prefix) && name.ends_with(".png") {
            let size = entry.metadata().map_or(0, |m| m.len());
            if std::fs::remove_file(&path).is_ok() {
                freed = freed.saturating_add(size);
            }
        }
    }
    freed
}

/// Prunes cached cover files under `root` oldest-mtime-first until total disk usage fits within
/// `budget` bytes, returning the remaining bytes on disk.
fn prune_cover_disk_cache(root: &Path, budget: u64) -> u64 {
    let Ok(hosts) = std::fs::read_dir(root) else {
        return 0;
    };
    let mut files: Vec<(SystemTime, u64, std::path::PathBuf)> = Vec::new();
    let mut total: u64 = 0;
    let mut collect_file = |path: std::path::PathBuf, meta: std::fs::Metadata| {
        if meta.is_file() {
            let size = meta.len();
            let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            total = total.saturating_add(size);
            files.push((modified, size, path));
        }
    };
    for entry in hosts.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.is_dir() {
            if let Ok(inner) = std::fs::read_dir(&path) {
                for item in inner.flatten() {
                    if let Ok(m) = item.metadata() {
                        collect_file(item.path(), m);
                    }
                }
            }
        } else {
            collect_file(path, meta);
        }
    }
    if total <= budget {
        return total;
    }
    files.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| a.2.cmp(&b.2)));
    for (_, size, path) in files {
        if total <= budget {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(size);
        }
    }
    total
}

/// A cover from the PC (PNG or JPEG) at a little over the size a tile draws it.
fn thumbnail(bytes: &[u8]) -> Option<image::RgbaImage> {
    thumbnail_within(bytes, COVER_DECODE_BYTES)
}

fn thumbnail_within(bytes: &[u8], most: u64) -> Option<image::RgbaImage> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(most);
    limits.max_image_width = Some(COVER_MOST_SIDE);
    limits.max_image_height = Some(COVER_MOST_SIDE);
    reader.limits(limits);
    let cover = reader
        .decode()
        .map_err(|e| logf!("a cover could not be decoded: {e}"))
        .ok()?;
    Some(cover.thumbnail(360, 480).to_rgba8())
}

/// A file name from a PC's id or an art version.
fn safe_name(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// "192.168.1.5:48989" → (address, port); IPv6 literals keep their colons.
fn split_port(text: &str) -> (String, u16) {
    let text = text.trim();
    if text.matches(':').count() == 1
        && let Some((host, port)) = text.rsplit_once(':')
        && let Ok(port) = port.parse()
    {
        return (host.to_owned(), port);
    }
    (text.to_owned(), DEFAULT_HTTP_PORT)
}

/// The address as it was typed, for the field it goes back to.
fn typed_address(endpoint: &EndpointSlot) -> String {
    if endpoint.port == DEFAULT_HTTP_PORT {
        endpoint.address.clone()
    } else {
        format!("{}:{}", endpoint.address, endpoint.port)
    }
}

/// Why the pairing failed, with the PC's own `said` reason where it gives a better one.
fn pair_failure(kind: PairFailureKind, said: Option<String>) -> String {
    words::pair_failure_text(pair_failure_advice(kind), kind, said)
}

/// The desktop's words for a failed pairing. The TV shows a PIN and never reads a link, so a PC
/// with another certificate is one that failed its identity check.
fn pair_failure_advice(kind: PairFailureKind) -> &'static str {
    tr(match kind {
        PairFailureKind::PinWrong | PairFailureKind::LinkPinWrong => words::PAIR_PIN_WRONG,
        PairFailureKind::OneTimePinWrong => words::PAIR_OTP_PIN_WRONG,
        PairFailureKind::AlreadyInProgress => words::PAIR_IN_PROGRESS,
        PairFailureKind::InGame => words::PAIR_IN_GAME,
        PairFailureKind::Network => words::PAIR_NETWORK,
        PairFailureKind::ServerUnverified | PairFailureKind::LinkCertMismatch => {
            words::PAIR_UNVERIFIED
        }
        PairFailureKind::Declined | PairFailureKind::Refused | PairFailureKind::Failed => {
            words::PAIR_DECLINED
        }
    })
}

/// Each IPv4 adapter's broadcast address, for Wake-on-LAN.
fn local_broadcasts() -> std::collections::BTreeSet<Ipv4Addr> {
    let mut out = std::collections::BTreeSet::new();
    // SAFETY: getifaddrs fills a list freed with freeifaddrs; each entry is read before that.
    unsafe {
        let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
        if libc::getifaddrs(&mut list) != 0 {
            return out;
        }
        let mut at = list;
        while !at.is_null() {
            let ifa = &*at;
            if !ifa.ifa_addr.is_null()
                && i32::from((*ifa.ifa_addr).sa_family) == libc::AF_INET
                && ifa.ifa_flags & libc::IFF_BROADCAST as u32 != 0
                && ifa.ifa_flags & libc::IFF_LOOPBACK as u32 == 0
            {
                let broad = ifa.ifa_ifu;
                if !broad.is_null() && i32::from((*broad).sa_family) == libc::AF_INET {
                    let sin = &*(broad as *const libc::sockaddr_in);
                    out.insert(Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr)));
                }
            }
            at = ifa.ifa_next;
        }
        libc::freeifaddrs(list);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_typed_address_of_a_pc_that_no_longer_matches_does_not_read_as_no_answer() {
        assert_eq!(
            add_failure_text(LinkAddOutcome::CertificateMismatch),
            tr(words::ANOTHER_PC_ANSWERS)
        );
        assert_eq!(
            add_failure_text(LinkAddOutcome::Unreachable),
            failure_text::no_pc_there_text()
        );
    }

    #[test]
    fn a_pc_that_refuses_to_pair_says_why() {
        let quote = |reason: &str| format!("The PC says: “{reason}”");
        let refused = PairFailureKind::Refused;
        // What happened and what to do: the PC's reason stands alone.
        let whole = "Pairing is turned off on this PC. Turn it on under Devices, then try again.";
        assert_eq!(pair_failure(refused, Some(whole.into())), quote(whole));
        // Only what happened: Nightjar's advice comes first.
        let short = "Pairing is disabled";
        assert_eq!(
            pair_failure(refused, Some(short.into())),
            format!("{}\n\n{}", words::PAIR_DECLINED, quote(short))
        );
        // No reason, or one for something Nightjar knows better.
        assert_eq!(pair_failure(refused, None), words::PAIR_DECLINED);
        assert_eq!(
            pair_failure(PairFailureKind::PinWrong, Some(whole.into())),
            words::PAIR_PIN_WRONG
        );
        assert_eq!(
            pair_failure(PairFailureKind::OneTimePinWrong, None),
            words::PAIR_OTP_PIN_WRONG
        );
        // The TV reads no link: another certificate is a PC that failed its identity check.
        assert_eq!(
            pair_failure(PairFailureKind::LinkCertMismatch, Some(whole.into())),
            words::PAIR_UNVERIFIED
        );
    }

    #[test]
    fn apps_and_launch_require_the_exact_server_id_and_pair_status() {
        let mut info = ServerInfo::parse(
            r#"<root status_code="200"><uniqueid>pc</uniqueid><PairStatus>1</PairStatus><state>SUNSHINE_SERVER_FREE</state></root>"#,
            DEFAULT_HTTP_PORT,
        ).unwrap();
        assert!(verify_identity("pc", &info).is_ok());
        assert!(verify_identity("pc#48989", &info).is_err());
        assert!(verify_identity("PC", &info).is_err());
        info.paired = false;
        // The failure card reads these words and offers Pair.
        assert_eq!(
            verify_identity("pc", &info).unwrap_err(),
            "This PC is not paired."
        );
    }

    #[test]
    fn the_network_is_asked_again_only_until_a_first_pc_is_known() {
        let start = Instant::now();
        let due = start + SEARCH_AGAIN_AFTER;
        let early = due - Duration::from_millis(1);
        let mut search = Search::default();
        assert!(!search.due(true, due), "no search runs");
        search.asked(true, start);
        assert!(!search.due(true, early));
        assert!(search.due(true, due));
        // Asked again: the next one waits as long.
        search.asked(true, due);
        assert!(!search.due(true, due));
        // One that cannot start is not running: the pages offer Search again.
        search.asked(false, due);
        assert!(search.asked.is_none());
        // A PC came, and the player removed it: it stays removed.
        search.asked(true, start);
        assert!(!search.due(false, early));
        assert!(!search.due(true, due));
    }

    #[test]
    fn a_name_or_address_that_was_not_saved_is_said_every_time() {
        let dir = std::env::temp_dir().join(format!("nightjar-webos-kept-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create dir");
        let (events, said) = std::sync::mpsc::channel();
        let hosts = Hosts {
            manager: HostManager::open(&dir, None).expect("open"),
            events,
            search: Search::default(),
            adding: Arc::default(),
            refreshing: Arc::default(),
            covers: std::sync::mpsc::channel().0,
        };
        let mut entry = HostEntry::default();
        entry.shared.unique_id = "pc".into();
        entry.shared.name = "Gaming PC".into();
        entry.local_endpoint = EndpointSlot::new("192.0.2.5", 47989);
        entry.sync_shared_from_slots();
        hosts.manager.upsert_tuple(entry);
        // A folder in the file's place: writing it fails.
        std::fs::create_dir(dir.join("host_meta.json")).expect("block the file");
        for _ in 0..2 {
            hosts.rename("pc", "Den");
            hosts.pin_address("pc", Some("192.0.2.5"));
        }
        let toasts: Vec<String> = said
            .try_iter()
            .filter_map(|event| match event {
                Event::Toast(text) => Some(text),
                _ => None,
            })
            .collect();
        assert_eq!(toasts, [NAME_KEPT, ADDRESS_KEPT, NAME_KEPT, ADDRESS_KEPT]);
        let pc = hosts.manager.get_snapshot("pc").expect("known");
        assert_eq!((pc.alias, pc.pinned_endpoint), (None, None));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_choice_that_could_not_be_saved_outlives_the_next_poll() {
        let dir =
            std::env::temp_dir().join(format!("nightjar-webos-unsaved-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create dir");
        let hosts = Hosts {
            manager: HostManager::open(&dir, None).expect("open"),
            events: std::sync::mpsc::channel().0,
            search: Search::default(),
            adding: Arc::default(),
            refreshing: Arc::default(),
            covers: std::sync::mpsc::channel().0,
        };
        let mut entry = HostEntry::default();
        entry.shared.unique_id = "pc".into();
        entry.local_endpoint = EndpointSlot::new("192.0.2.5", 47989);
        entry.sync_shared_from_slots();
        hosts.manager.upsert_tuple(entry.clone());

        // The interface takes the PC from the engine after each poll (`App::sync_model`).
        let shown = |mut pc: HostRecord| {
            pc.apply_shared_fields(&hosts.snapshots()[0].entry.shared);
            pc
        };
        let mut pc = shown(HostRecord::default());
        for on in [true, false] {
            pc.set_quit_on_leave("game", 7, on);
            pc.own_wake_macs = if on {
                vec!["aa:bb:cc:dd:ee:ff".into()]
            } else {
                Vec::new()
            };
            let full = || Err(std::io::Error::from_raw_os_error(libc::ENOSPC));
            assert!(hosts.save_and_reload(full).is_err());
            hosts.keep_unsaved(std::slice::from_ref(&pc));
            // Finding the PC again changes neither.
            hosts.manager.upsert_tuple(entry.clone());
            let later = shown(pc.clone());
            assert_eq!(later.quits_on_leave("game", 7), on);
            assert_eq!(later.own_wake_macs, pc.own_wake_macs);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_cover_is_decoded_only_within_its_memory_limit() {
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbaImage::new(600, 800)
            .write_to(&mut png, image::ImageFormat::Png)
            .expect("encode");
        let png = png.into_inner();
        let size = thumbnail(&png).expect("a usual cover").dimensions();
        assert_eq!(size, (360, 480));
        assert!(thumbnail_within(&png, 600 * 800 * 4 - 1).is_none());
        let wide = |width| {
            let mut png = std::io::Cursor::new(Vec::new());
            image::RgbaImage::new(width, 16)
                .write_to(&mut png, image::ImageFormat::Png)
                .expect("encode");
            png.into_inner()
        };
        assert!(thumbnail(&wide(COVER_MOST_SIDE)).is_some());
        assert!(thumbnail(&wide(COVER_MOST_SIDE + 1)).is_none());
        // What a power cut leaves is no cover, and not the mark for a game without one either.
        assert!(thumbnail(b"").is_none());
        assert!(!NO_COVER.is_empty() && thumbnail(NO_COVER).is_none());
    }

    #[test]
    fn a_chosen_address_keeps_the_port_the_pc_answers_on_there() {
        let mut entry = HostEntry {
            local_endpoint: EndpointSlot::new("192.0.2.5", 47989),
            remote_endpoint: EndpointSlot::new("198.51.100.7", 48989),
            ..Default::default()
        };
        entry.sync_shared_from_slots();
        for (address, port) in [
            ("192.0.2.5", 47989),
            ("198.51.100.7", 48989),
            // Only listed as another address: the PC's usual port.
            ("192.0.2.9", 47989),
        ] {
            assert_eq!(
                pinned_slot(&entry, address),
                EndpointSlot::new(address, port)
            );
        }
    }

    #[test]
    fn an_address_that_nobody_answered_goes_back_as_it_was_typed() {
        for typed in ["192.168.1.5", "192.168.1.5:48989", "gaming-pc", "fe80::1"] {
            let (address, port) = split_port(typed);
            assert_eq!(typed_address(&EndpointSlot { address, port }), typed);
        }
    }

    #[test]
    fn discovery_rechecks_stale_manual_ports_but_deduplicates_current_and_pending() {
        let address = "192.0.2.1";
        let local = EndpointSlot::new(address, DEFAULT_HTTP_PORT).unwrap();
        let manual = EndpointSlot::new(address, 48989).unwrap();
        let pending = Mutex::new(HashSet::new());
        let discover = |port, active: &EndpointSlot| {
            reserve_add(
                &pending,
                address.into(),
                port,
                std::iter::once(active.clone()),
            )
        };
        assert!(discover(0, &local).is_none());
        assert!(discover(48989, &manual).is_none());
        let first = discover(48989, &local).unwrap();
        assert!(discover(48989, &local).is_none());
        assert!(discover(49989, &local).is_some());
        pending.lock().unwrap().remove(&first);
        assert!(discover(49989, &local).is_none());
        assert!(discover(48989, &local).is_some());
    }

    #[test]
    fn remove_stale_cover_versions_keeps_current_and_other_apps() {
        let dir = std::env::temp_dir().join(format!(
            "nightjar-webos-stale-covers-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create dir");

        let old_v1 = dir.join("42-v1.png");
        let old_v2 = dir.join("42-v2.png");
        let current = dir.join("42-v3.png");
        let other_app = dir.join("420-v1.png");
        for p in [&old_v1, &old_v2, &current, &other_app] {
            std::fs::write(p, b"png").expect("write cover");
        }

        remove_stale_cover_versions(&dir, 42, &current);

        assert!(!old_v1.exists(), "stale v1 should be removed");
        assert!(!old_v2.exists(), "stale v2 should be removed");
        assert!(current.exists(), "current version must remain");
        assert!(
            other_app.exists(),
            "other app_id with shared prefix must remain"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prune_cover_disk_cache_evicts_oldest_until_within_budget() {
        let root = std::env::temp_dir().join(format!(
            "nightjar-webos-prune-covers-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let host_a = root.join("host-a");
        let host_b = root.join("host-b");
        std::fs::create_dir_all(&host_a).expect("host a");
        std::fs::create_dir_all(&host_b).expect("host b");

        let f1 = host_a.join("1-v1.png");
        let f2 = host_b.join("2-v1.png");
        let f3 = host_a.join("3-v1.png");
        std::fs::write(&f1, vec![1u8; 40]).expect("write f1");
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&f2, vec![2u8; 40]).expect("write f2");
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&f3, vec![3u8; 40]).expect("write f3");

        // Total is 120 bytes; budget 80 bytes must evict the oldest file (f1).
        let remaining = prune_cover_disk_cache(&root, 80);
        assert_eq!(remaining, 80);

        assert!(!f1.exists(), "oldest cover should be evicted");
        assert!(f2.exists(), "newer cover f2 should stay");
        assert!(f3.exists(), "newest cover f3 should stay");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn remove_stale_cover_versions_reports_freed_bytes() {
        let dir = std::env::temp_dir().join(format!(
            "nightjar-webos-freed-covers-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create dir");
        let old = dir.join("7-v1.png");
        let keep = dir.join("7-v2.png");
        std::fs::write(&old, vec![0u8; 32]).expect("write old");
        std::fs::write(&keep, vec![0u8; 48]).expect("write keep");
        assert_eq!(remove_stale_cover_versions(&dir, 7, &keep), 32);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
