//! The compositor's GPU and the layouts it draws, as it tells clients that send it buffers.
use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle,
    protocol::wl_registry::{self, WlRegistry},
};
use wayland_protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_dmabuf_feedback_v1::{self as feedback, ZwpLinuxDmabufFeedbackV1},
    zwp_linux_dmabuf_v1::{self as dmabuf, ZwpLinuxDmabufV1},
};

const XRGB8888: u32 = 0x3432_5258;
const INVALID: u64 = 0x00ff_ffff_ffff_ffff;

#[derive(Default)]
struct Offered {
    factories: Vec<ZwpLinuxDmabufV1>,
    gpu: Gpu,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Gpu {
    /// Its device number, when the compositor says.
    pub device: Option<u64>,
    /// Empty when the compositor shares no GPU buffers or does not say in which layouts.
    pub layouts: Vec<u64>,
}
impl Dispatch<WlRegistry, ()> for Offered {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        (): &(),
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version: version @ 3..,
        } = event
            && interface == ZwpLinuxDmabufV1::interface().name
        {
            // The last version that lists them one by one, and the first one that names the GPU.
            state.factories.push(registry.bind(name, 3, queue, ()));
            if version >= 4 {
                let factory: ZwpLinuxDmabufV1 = registry.bind(name, 4, queue, ());
                factory.get_default_feedback(queue, ());
                state.factories.push(factory);
            }
        }
    }
}
impl Dispatch<ZwpLinuxDmabufV1, ()> for Offered {
    fn event(
        state: &mut Self,
        _: &ZwpLinuxDmabufV1,
        event: dmabuf::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let dmabuf::Event::Modifier {
            format: XRGB8888,
            modifier_hi,
            modifier_lo,
        } = event
        {
            let modifier = u64::from(modifier_hi) << 32 | u64::from(modifier_lo);
            if modifier != INVALID && !state.gpu.layouts.contains(&modifier) {
                state.gpu.layouts.push(modifier);
            }
        }
    }
}
impl Dispatch<ZwpLinuxDmabufFeedbackV1, ()> for Offered {
    fn event(
        state: &mut Self,
        _: &ZwpLinuxDmabufFeedbackV1,
        event: feedback::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let feedback::Event::MainDevice { device } = event {
            state.gpu.device = device.as_slice().try_into().ok().map(u64::from_ne_bytes);
        }
    }
}

pub fn gpu(connection: &Connection) -> Gpu {
    let mut events = connection.new_event_queue();
    let mut offered = Offered::default();
    connection.display().get_registry(&events.handle(), ());
    for _ in 0..3 {
        if events.roundtrip(&mut offered).is_err() {
            return Gpu::default();
        }
    }
    for factory in offered.factories {
        factory.destroy();
    }
    let _ = connection.flush();
    offered.gpu
}
