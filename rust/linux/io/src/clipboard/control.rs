//! The connection to the compositor's clipboard. Both protocols are the same but for their
//! names, so one macro speaks each.
use super::*;
use client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, event_created_child,
    protocol::{
        wl_registry::{self, WlRegistry},
        wl_seat::WlSeat,
    },
};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

#[derive(Default)]
struct Shared {
    /// Every new selection, ours too.
    sequence: AtomicU32,
    ended: AtomicBool,
    selection: Mutex<Option<Selection>>,
}
/// What another program, or the host, has on the clipboard.
struct Selection {
    kinds: Vec<String>,
    /// Asks for the contents in one of the kinds.
    receive: Box<Receive>,
}
type Receive = dyn Fn(String, &OwnedFd) + Send;
type Offer = Box<dyn Fn(Contents) + Send + Sync>;
pub(super) struct Control {
    connection: Connection,
    shared: Arc<Shared>,
    offer: Offer,
}
impl Control {
    pub fn open() -> Result<Self> {
        let connection = desktop::connect()?;
        ext::open(&connection)
            .or_else(|_| wlr::open(&connection))
            .context("the compositor offers no data control protocol")
    }
    pub fn alive(&self) -> bool {
        !self.shared.ended.load(Ordering::Acquire)
    }
    /// Never 0, which stands for no clipboard at all.
    pub fn sequence(&self) -> u32 {
        self.shared.sequence.load(Ordering::Acquire).max(1)
    }
    pub fn offers(&self, test: impl FnOnce(&[String]) -> bool) -> bool {
        lock(&self.shared.selection)
            .as_ref()
            .is_some_and(|selection| test(&selection.kinds))
    }
    /// Asks for the contents in the kind `choose` picks. `None` when it picks none.
    pub fn receive(
        &self,
        choose: impl FnOnce(&[String]) -> Option<String>,
    ) -> Result<Option<PipeReader>> {
        let selection = lock(&self.shared.selection);
        let Some((selection, kind)) = selection
            .as_ref()
            .and_then(|selection| Some((selection, choose(&selection.kinds)?)))
        else {
            return Ok(None);
        };
        let (reader, writer) = std::io::pipe()?;
        (selection.receive)(kind, &writer.into());
        self.connection.flush()?;
        Ok(Some(reader))
    }
    pub fn offer(&self, contents: Contents) -> Result<()> {
        ensure!(self.alive(), "the connection to the desktop ended");
        (self.offer)(contents);
        self.connection.flush()?;
        Ok(())
    }
}
impl Drop for Control {
    fn drop(&mut self) {
        // Ends the thread: its next event is the last.
        self.shared.ended.store(true, Ordering::Release);
        let _ = self
            .connection
            .display()
            .sync(&self.connection.new_event_queue::<Ignore>().handle(), ());
        let _ = self.connection.flush();
    }
}
struct Ignore;
client::delegate_noop!(Ignore: ignore client::protocol::wl_callback::WlCallback);

/// Hands the contents over on a thread of its own: a program may read slowly or never.
fn serve(contents: &Contents, kind: &str, fd: OwnedFd) {
    let Some((_, bytes)) = contents.iter().find(|(own, _)| *own == kind) else {
        return;
    };
    let bytes = bytes.clone();
    let _ = std::thread::Builder::new()
        .name("clipboard-send".into())
        .spawn(move || {
            let _ = std::fs::File::from(fd).write_all(&bytes);
        });
}

macro_rules! speak {
    ($name:ident, $($path:ident)::+, $manager:ident :: $Manager:ident, $device:ident :: $Device:ident,
     $offer:ident :: $Offer:ident, $source:ident :: $Source:ident) => {
        mod $name {
            use super::*;
            use desktop::$($path)::+::{
                $device::{self, $Device},
                $manager::$Manager,
                $offer::{self, $Offer},
                $source::{self, $Source},
            };

            struct State {
                shared: Arc<Shared>,
                manager: Option<$Manager>,
                seat: Option<WlSeat>,
                /// Announced, and not yet the selection.
                offered: Vec<($Offer, Vec<String>)>,
                current: Option<$Offer>,
            }
            impl Dispatch<WlRegistry, ()> for State {
                fn event(state: &mut Self, registry: &WlRegistry, event: wl_registry::Event, (): &(), _: &Connection, queue: &QueueHandle<Self>) {
                    let wl_registry::Event::Global { name, interface, .. } = event else {
                        return;
                    };
                    if interface == $Manager::interface().name {
                        state.manager = Some(registry.bind(name, 1, queue, ()));
                    } else if interface == WlSeat::interface().name && state.seat.is_none() {
                        state.seat = Some(registry.bind(name, 1, queue, ()));
                    }
                }
            }
            impl Dispatch<$Device, ()> for State {
                fn event(state: &mut Self, _: &$Device, event: $device::Event, (): &(), _: &Connection, _: &QueueHandle<Self>) {
                    match event {
                        $device::Event::DataOffer { id } => state.offered.push((id, vec![])),
                        $device::Event::Selection { id } => {
                            let mut kinds = vec![];
                            state.offered.retain_mut(|(offer, own)| {
                                if Some(&*offer) == id.as_ref() {
                                    kinds = std::mem::take(own);
                                    return false;
                                }
                                true
                            });
                            *lock(&state.shared.selection) = id.clone().map(|offer| Selection {
                                kinds,
                                receive: Box::new(move |kind, fd| offer.receive(kind, fd.as_fd())),
                            });
                            if let Some(old) = std::mem::replace(&mut state.current, id) {
                                old.destroy();
                            }
                            state.shared.sequence.fetch_add(1, Ordering::AcqRel);
                        }
                        $device::Event::Finished => state.shared.ended.store(true, Ordering::Release),
                        // The selection of the middle mouse button.
                        _ => {
                            let current = state.current.clone();
                            state.offered.retain(|(offer, _)| {
                                if Some(offer) != current.as_ref() {
                                    offer.destroy();
                                }
                                false
                            });
                        }
                    }
                }
                event_created_child!(State, $Device, [
                    $device::EVT_DATA_OFFER_OPCODE => ($Offer, ()),
                ]);
            }
            impl Dispatch<$Offer, ()> for State {
                fn event(state: &mut Self, proxy: &$Offer, event: $offer::Event, (): &(), _: &Connection, _: &QueueHandle<Self>) {
                    if let $offer::Event::Offer { mime_type } = event
                        && let Some((_, kinds)) = state.offered.iter_mut().find(|(offer, _)| offer == proxy)
                        && kinds.len() < 256
                    {
                        kinds.push(mime_type);
                    }
                }
            }
            impl Dispatch<$Source, Contents> for State {
                fn event(_: &mut Self, source: &$Source, event: $source::Event, contents: &Contents, _: &Connection, _: &QueueHandle<Self>) {
                    match event {
                        $source::Event::Send { mime_type, fd } => serve(contents, &mime_type, fd),
                        $source::Event::Cancelled => source.destroy(),
                        _ => {}
                    }
                }
            }
            client::delegate_noop!(State: $Manager);
            client::delegate_noop!(State: ignore WlSeat);

            pub(super) fn open(connection: &Connection) -> Result<Control> {
                let mut events: EventQueue<State> = connection.new_event_queue();
                let queue = events.handle();
                connection.display().get_registry(&queue, ());
                let shared = Arc::new(Shared::default());
                let mut state = State { shared: shared.clone(), manager: None, seat: None, offered: vec![], current: None };
                events.roundtrip(&mut state)?;
                let manager = state.manager.clone().context("not offered")?;
                let seat = state.seat.clone().context("no seat")?;
                let device = manager.get_data_device(&seat, &queue, ());
                // The present selection comes at once.
                events.roundtrip(&mut state)?;
                std::thread::Builder::new().name("clipboard".into()).spawn(move || {
                    while !state.shared.ended.load(Ordering::Acquire) {
                        if events.blocking_dispatch(&mut state).is_err() {
                            break;
                        }
                    }
                    state.shared.ended.store(true, Ordering::Release);
                    *lock(&state.shared.selection) = None;
                })?;
                Ok(Control {
                    connection: connection.clone(),
                    shared,
                    offer: Box::new(move |contents| {
                        let kinds: Vec<_> = contents.iter().map(|(kind, _)| *kind).collect();
                        let source = manager.create_data_source(&queue, contents);
                        for kind in kinds {
                            source.offer(kind.into());
                        }
                        device.set_selection(Some(&source));
                    }),
                })
            }
        }
    };
}
speak!(
    ext,
    wayland_protocols::ext::data_control::v1::client,
    ext_data_control_manager_v1::ExtDataControlManagerV1,
    ext_data_control_device_v1::ExtDataControlDeviceV1,
    ext_data_control_offer_v1::ExtDataControlOfferV1,
    ext_data_control_source_v1::ExtDataControlSourceV1
);
speak!(
    wlr,
    wayland_protocols_wlr::data_control::v1::client,
    zwlr_data_control_manager_v1::ZwlrDataControlManagerV1,
    zwlr_data_control_device_v1::ZwlrDataControlDeviceV1,
    zwlr_data_control_offer_v1::ZwlrDataControlOfferV1,
    zwlr_data_control_source_v1::ZwlrDataControlSourceV1
);
