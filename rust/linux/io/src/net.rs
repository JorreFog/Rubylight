//! UDP sends, reply addressing, interface lookups and change notifications.
//!
//! Batching, retry budgets and reply pinning are upstream's own files, compiled against the
//! Winsock names of `rubylight-linux-winsock`: a batch is one `sendmsg` with `UDP_SEGMENT`.

#[path = "../../../windows/io/src/net/batch.rs"]
mod batch;
mod changes;
#[path = "../../../windows/io/src/net/datagram.rs"]
#[allow(clippy::drop_non_drop)]
mod datagram;
mod interfaces;
mod netlink;
mod qos;
#[path = "../../../windows/io/src/net/reply.rs"]
#[allow(clippy::unnecessary_cast)]
mod reply;

pub use batch::{Batch, BatchDropDelta, BatchDrops, Segments, Sent};
pub use changes::InterfaceChanges;
pub use datagram::{
    AUDIO_ENOBUFS_WAIT, DatagramPass, DatagramSend, DatagramWait, SEND_BUFFER_DEFAULT,
    WRITABLE_WAIT, WritableWaits, configure_udp, datagram_lost, send_datagram, send_datagram_pass,
    send_datagram_pass_outcome, send_datagram_with_wait, set_dont_fragment, wait_readable,
    wait_readable_many, wait_readable_or_wake,
};
pub use interfaces::{
    LanInterface, Link, advertise_addresses, default_gateways, host_name, hyper_v_adapter,
    lan_addresses, lan_interfaces, local_mac, routed_link, routed_link_bps, routed_mtu,
    routed_same_link, tcp_owner, unicast_addresses,
};
pub(crate) use interfaces::{
    adapter_addresses, default_metric, hardware, physical_names, sysfs, wireless,
};
pub use qos::{QosFlow, warm_up_qos};
pub use reply::ReplySocket;

#[cfg(test)]
#[path = "../../../windows/io/src/net/tests.rs"]
mod tests;
