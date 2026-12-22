//! The Winsock names Rubylight's UDP code uses, over Linux sockets.
//!
//! The batching, retry budgets and reply addressing in `rust/windows/io/src/net` are tuned and
//! tested upstream. The Linux build compiles those files unchanged against this crate (which it
//! names `windows`), so segmentation becomes `UDP_SEGMENT` and pinned replies `IP_PKTINFO`
//! without a second copy of that logic.
#![cfg(target_os = "linux")]
#![allow(non_camel_case_types, non_snake_case, non_upper_case_globals)]
#![warn(clippy::undocumented_unsafe_blocks)]

pub mod core {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    #[repr(transparent)]
    pub struct PSTR(pub *mut u8);
    impl PSTR {
        pub const fn null() -> Self {
            Self(std::ptr::null_mut())
        }
    }
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct GUID(pub u128);
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    #[repr(transparent)]
    pub struct HRESULT(pub i32);
    /// A failed call's error, or a virtual device's refusal with the code the Windows driver
    /// gives it.
    #[derive(Debug)]
    pub struct Error(std::io::Error, HRESULT);
    impl Error {
        pub fn new(code: HRESULT, message: impl Into<String>) -> Self {
            Self(std::io::Error::other(message.into()), code)
        }
        pub fn from_thread() -> Self {
            std::io::Error::last_os_error().into()
        }
        pub fn from_hresult(code: HRESULT) -> Self {
            code.into()
        }
        pub fn code(&self) -> HRESULT {
            self.1
        }
    }
    impl From<std::io::Error> for Error {
        /// The code is a general failure's: no caller tells Linux errors apart by it.
        fn from(error: std::io::Error) -> Self {
            Self(error, HRESULT(0x8000_4005_u32 as i32))
        }
    }
    impl From<HRESULT> for Error {
        fn from(code: HRESULT) -> Self {
            Self::new(code, format!("error {:#010x}", code.0))
        }
    }
    impl std::fmt::Display for Error {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            self.0.fmt(f)
        }
    }
    impl std::error::Error for Error {}
    impl From<Error> for std::io::Error {
        fn from(error: Error) -> Self {
            error.0
        }
    }
    pub type Result<T> = std::result::Result<T, Error>;
}

pub mod Win32 {
    pub mod Foundation {
        /// A descriptor a thread waits on: an event's, or `!fd` for one whose data the waiter
        /// must leave alone.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub struct HANDLE(pub i32);
        impl HANDLE {
            /// Waits for `fd` to have something to read, without reading it.
            pub const fn readable(fd: i32) -> Self {
                Self(!fd)
            }
        }
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub struct WIN32_ERROR(pub u32);
        impl WIN32_ERROR {
            pub const fn to_hresult(self) -> crate::core::HRESULT {
                crate::core::HRESULT((self.0 & 0xffff | 0x8007_0000) as i32)
            }
        }
        impl From<WIN32_ERROR> for crate::core::Error {
            fn from(code: WIN32_ERROR) -> Self {
                code.to_hresult().into()
            }
        }
        pub const E_HANDLE: crate::core::HRESULT = WIN32_ERROR(6).to_hresult();
        pub const ERROR_INVALID_FUNCTION: WIN32_ERROR = WIN32_ERROR(1);
        pub const ERROR_ACCESS_DENIED: WIN32_ERROR = WIN32_ERROR(5);
        pub const ERROR_NOT_READY: WIN32_ERROR = WIN32_ERROR(21);
        pub const ERROR_INVALID_PARAMETER: WIN32_ERROR = WIN32_ERROR(87);
        pub const ERROR_INSUFFICIENT_BUFFER: WIN32_ERROR = WIN32_ERROR(122);
        pub const ERROR_DEVICE_NOT_CONNECTED: WIN32_ERROR = WIN32_ERROR(1167);
        pub const ERROR_NOT_SUPPORTED: WIN32_ERROR = WIN32_ERROR(50);
        pub const ERROR_NO_MORE_ITEMS: WIN32_ERROR = WIN32_ERROR(259);
        pub const ERROR_NOT_FOUND: WIN32_ERROR = WIN32_ERROR(1168);
        pub const ERROR_DRIVER_PROCESS_TERMINATED: WIN32_ERROR = WIN32_ERROR(1291);
        pub const ERROR_DEVICE_REMOVED: WIN32_ERROR = WIN32_ERROR(1617);
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub struct WAIT_EVENT(pub u32);
        pub const WAIT_OBJECT_0: WAIT_EVENT = WAIT_EVENT(0);
        pub const WAIT_TIMEOUT: WAIT_EVENT = WAIT_EVENT(258);
        pub const WAIT_FAILED: WAIT_EVENT = WAIT_EVENT(u32::MAX);
    }
    pub mod System {
        pub mod Threading {
            use crate::{
                Win32::Foundation::{HANDLE, WAIT_EVENT, WAIT_FAILED, WAIT_TIMEOUT},
                core::{Error, Result},
            };
            pub const INFINITE: u32 = u32::MAX;
            /// An event, as an `eventfd`. Every wait resets it: a manual one's owner resets it
            /// again, which does nothing.
            ///
            /// # Safety
            /// The caller owns the descriptor returned.
            pub unsafe fn CreateEventW(
                _security: Option<()>,
                _manual: bool,
                set: bool,
                _name: Option<()>,
            ) -> Result<HANDLE> {
                // SAFETY: eventfd takes no pointers.
                let fd = unsafe {
                    libc::eventfd(u32::from(set), libc::EFD_CLOEXEC | libc::EFD_NONBLOCK)
                };
                if fd < 0 {
                    Err(Error::from_thread())
                } else {
                    Ok(HANDLE(fd))
                }
            }
            /// # Safety
            /// `event` is a live event.
            pub unsafe fn SetEvent(event: HANDLE) -> Result<()> {
                let one = 1u64;
                // SAFETY: eight live bytes are written.
                let written = unsafe { libc::write(event.0, (&raw const one).cast(), 8) };
                // A full counter is a set event.
                if written == 8
                    || std::io::Error::last_os_error().raw_os_error() == Some(libc::EAGAIN)
                {
                    Ok(())
                } else {
                    Err(Error::from_thread())
                }
            }
            /// # Safety
            /// `event` is a live event.
            pub unsafe fn ResetEvent(event: HANDLE) -> Result<()> {
                let mut count = 0u64;
                // SAFETY: eight live bytes are read into; an unset event has none to read.
                unsafe { libc::read(event.0, (&raw mut count).cast(), 8) };
                Ok(())
            }
            /// Waits for one of `handles` and resets it if it is an event.
            ///
            /// # Safety
            /// Every handle is live.
            pub unsafe fn WaitForMultipleObjects(
                handles: &[HANDLE],
                all: bool,
                milliseconds: u32,
            ) -> WAIT_EVENT {
                debug_assert!(!all);
                let mut fds: Vec<libc::pollfd> = handles
                    .iter()
                    .map(|handle| libc::pollfd {
                        fd: if handle.0 < 0 { !handle.0 } else { handle.0 },
                        events: libc::POLLIN,
                        revents: 0,
                    })
                    .collect();
                let timeout = libc::timespec {
                    tv_sec: (milliseconds / 1000).into(),
                    tv_nsec: i64::from(milliseconds % 1000) * 1_000_000,
                };
                let limit = if milliseconds == INFINITE {
                    std::ptr::null()
                } else {
                    &raw const timeout
                };
                // SAFETY: the array and the timeout are live for the call.
                let ready = unsafe {
                    libc::ppoll(fds.as_mut_ptr(), fds.len() as _, limit, std::ptr::null())
                };
                if ready < 0 {
                    // An interrupted wait ends early, which every caller's loop allows for.
                    return if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                        WAIT_TIMEOUT
                    } else {
                        WAIT_FAILED
                    };
                }
                let Some(index) = fds.iter().position(|fd| fd.revents != 0) else {
                    return WAIT_TIMEOUT;
                };
                if handles[index].0 >= 0 {
                    let mut count = 0u64;
                    // SAFETY: eight live bytes are read into.
                    unsafe { libc::read(handles[index].0, (&raw mut count).cast(), 8) };
                }
                WAIT_EVENT(index as u32)
            }
        }
        pub mod IO {
            pub struct OVERLAPPED;
        }
    }
    pub mod Networking {
        pub mod WinSock {
            use crate::{Win32::System::IO::OVERLAPPED, core::GUID, core::PSTR};
            use std::ffi::c_void;

            #[derive(Clone, Copy, Debug, PartialEq, Eq)]
            #[repr(transparent)]
            pub struct SOCKET(pub usize);
            #[derive(Clone, Copy, Debug, PartialEq, Eq)]
            pub struct WSA_ERROR(pub i32);
            #[derive(Clone, Copy, Debug, PartialEq, Eq)]
            pub struct IPPROTO(pub i32);
            #[derive(Clone, Copy, Debug, PartialEq, Eq)]
            pub struct WSAPOLL_EVENT_FLAGS(pub i16);
            #[derive(Clone, Copy, Debug)]
            pub struct WSABUF {
                pub len: u32,
                pub buf: PSTR,
            }
            pub struct SOCKADDR;
            pub struct WSAMSG {
                pub name: *mut SOCKADDR,
                pub namelen: u32,
                pub lpBuffers: *mut WSABUF,
                pub dwBufferCount: u32,
                pub Control: WSABUF,
                pub dwFlags: u32,
            }
            #[derive(Clone, Copy, Debug)]
            pub struct WSAPOLLFD {
                pub fd: SOCKET,
                pub events: WSAPOLL_EVENT_FLAGS,
                pub revents: WSAPOLL_EVENT_FLAGS,
            }
            /// The same layout as Linux' `cmsghdr`.
            #[derive(Clone, Copy)]
            #[repr(C)]
            pub struct CMSGHDR {
                pub cmsg_len: usize,
                pub cmsg_level: i32,
                pub cmsg_type: i32,
            }
            #[derive(Clone, Copy)]
            #[repr(C)]
            pub union IN_ADDR_0 {
                pub S_addr: u32,
            }
            #[derive(Clone, Copy)]
            #[repr(C)]
            pub struct IN_ADDR {
                pub S_un: IN_ADDR_0,
            }
            #[derive(Clone, Copy)]
            #[repr(C)]
            pub struct IN_PKTINFO {
                pub ipi_addr: IN_ADDR,
                pub ipi_ifindex: u32,
            }
            #[derive(Clone, Copy)]
            #[repr(C)]
            pub union IN6_ADDR_0 {
                pub Byte: [u8; 16],
            }
            #[derive(Clone, Copy)]
            #[repr(C)]
            pub struct IN6_ADDR {
                pub u: IN6_ADDR_0,
            }
            /// The same layout as Linux' `in6_pktinfo`.
            #[derive(Clone, Copy)]
            #[repr(C)]
            pub struct IN6_PKTINFO {
                pub ipi6_addr: IN6_ADDR,
                pub ipi6_ifindex: u32,
            }

            pub type LPWSAOVERLAPPED_COMPLETION_ROUTINE = Option<unsafe extern "system" fn()>;
            pub type LPFN_WSARECVMSG = Option<
                unsafe extern "system" fn(
                    SOCKET,
                    *mut WSAMSG,
                    *mut u32,
                    *mut OVERLAPPED,
                    LPWSAOVERLAPPED_COMPLETION_ROUTINE,
                ) -> i32,
            >;

            pub const SOCKET_ERROR: i32 = -1;
            pub const IPPROTO_IP: IPPROTO = IPPROTO(libc::IPPROTO_IP);
            pub const IPPROTO_IPV6: IPPROTO = IPPROTO(libc::IPPROTO_IPV6);
            pub const IPPROTO_UDP: IPPROTO = IPPROTO(libc::IPPROTO_UDP);
            pub const SOL_SOCKET: i32 = libc::SOL_SOCKET;
            pub const SO_RCVBUF: i32 = libc::SO_RCVBUF;
            pub const IP_PKTINFO: i32 = libc::IP_PKTINFO;
            pub const IPV6_PKTINFO: i32 = libc::IPV6_PKTINFO;
            pub const IP_DONTFRAGMENT: i32 = libc::IP_MTU_DISCOVER;
            pub const IPV6_DONTFRAG: i32 = libc::IPV6_MTU_DISCOVER;
            pub const UDP_SEND_MSG_SIZE: i32 = libc::UDP_SEGMENT;
            pub const MSG_PARTIAL: u32 = libc::MSG_TRUNC as u32;
            pub const POLLRDNORM: WSAPOLL_EVENT_FLAGS = WSAPOLL_EVENT_FLAGS(libc::POLLIN);
            pub const POLLWRNORM: WSAPOLL_EVENT_FLAGS = WSAPOLL_EVENT_FLAGS(libc::POLLOUT);
            pub const SIO_UDP_CONNRESET: u32 = 1;
            pub const SIO_GET_EXTENSION_FUNCTION_POINTER: u32 = 2;
            pub const SIO_ROUTING_INTERFACE_QUERY: u32 = 3;
            pub const WSAID_WSARECVMSG: GUID = GUID(1);

            pub const WSAEACCES: WSA_ERROR = WSA_ERROR(libc::EACCES);
            pub const WSAEFAULT: WSA_ERROR = WSA_ERROR(libc::EFAULT);
            pub const WSAEINVAL: WSA_ERROR = WSA_ERROR(libc::EINVAL);
            pub const WSAEWOULDBLOCK: WSA_ERROR = WSA_ERROR(libc::EAGAIN);
            pub const WSAENOTSOCK: WSA_ERROR = WSA_ERROR(libc::ENOTSOCK);
            pub const WSAEMSGSIZE: WSA_ERROR = WSA_ERROR(libc::EMSGSIZE);
            pub const WSAENOPROTOOPT: WSA_ERROR = WSA_ERROR(libc::ENOPROTOOPT);
            pub const WSAEPROTONOSUPPORT: WSA_ERROR = WSA_ERROR(libc::EPROTONOSUPPORT);
            pub const WSAEOPNOTSUPP: WSA_ERROR = WSA_ERROR(libc::EOPNOTSUPP);
            pub const WSAEADDRNOTAVAIL: WSA_ERROR = WSA_ERROR(libc::EADDRNOTAVAIL);
            pub const WSAENETDOWN: WSA_ERROR = WSA_ERROR(libc::ENETDOWN);
            pub const WSAENETUNREACH: WSA_ERROR = WSA_ERROR(libc::ENETUNREACH);
            pub const WSAENETRESET: WSA_ERROR = WSA_ERROR(libc::ENETRESET);
            /// Linux reports an earlier datagram's "port unreachable" as a refused connection.
            pub const WSAECONNRESET: WSA_ERROR = WSA_ERROR(libc::ECONNREFUSED);
            pub const WSAENOBUFS: WSA_ERROR = WSA_ERROR(libc::ENOBUFS);
            pub const WSAEHOSTDOWN: WSA_ERROR = WSA_ERROR(libc::EHOSTDOWN);
            pub const WSAEHOSTUNREACH: WSA_ERROR = WSA_ERROR(libc::EHOSTUNREACH);

            fn set_errno(value: i32) -> i32 {
                // SAFETY: errno is this thread's own.
                unsafe { *libc::__errno_location() = value };
                SOCKET_ERROR
            }
            /// # Safety
            /// Always sound; unsafe only as Winsock's is.
            pub unsafe fn WSAGetLastError() -> WSA_ERROR {
                WSA_ERROR(match std::io::Error::last_os_error().raw_os_error() {
                    // The network device cannot checksum segmented datagrams.
                    Some(libc::EIO) => libc::EOPNOTSUPP,
                    // A firewall rule drops what this socket sends to the peer: like a missing
                    // route, it can clear while the stream runs.
                    Some(libc::EPERM) => libc::EHOSTUNREACH,
                    Some(error) => error,
                    None => libc::EINVAL,
                })
            }

            fn cmsg_align(len: usize) -> usize {
                len.next_multiple_of(size_of::<usize>())
            }

            /// Translates the Windows control data to Linux': the segment size is 16 bits wide,
            /// and `in_pktinfo` orders its fields differently and names the source in the middle.
            fn control_for_linux(control: &[u8], out: &mut [u8; 128]) -> usize {
                let header = size_of::<CMSGHDR>();
                let (mut at, mut end) = (0, 0);
                let mut push = |level: i32, kind: i32, data: &[u8]| {
                    let len = header + data.len();
                    let next = end + cmsg_align(len);
                    if next <= out.len() {
                        out[end..end + 8].copy_from_slice(&len.to_ne_bytes());
                        out[end + 8..end + 12].copy_from_slice(&level.to_ne_bytes());
                        out[end + 12..end + 16].copy_from_slice(&kind.to_ne_bytes());
                        out[end + 16..end + 16 + data.len()].copy_from_slice(data);
                        end = next;
                    }
                };
                while at + header <= control.len() {
                    let word = |o: usize| {
                        i32::from_ne_bytes(control[at + o..at + o + 4].try_into().unwrap())
                    };
                    let len = usize::from_ne_bytes(control[at..at + 8].try_into().unwrap());
                    if len < header || at + len > control.len() {
                        break;
                    }
                    let data = &control[at + header..at + len];
                    match (word(8), word(12)) {
                        (libc::IPPROTO_UDP, libc::UDP_SEGMENT) if data.len() >= 4 => {
                            let size = u32::from_ne_bytes(data[..4].try_into().unwrap()) as u16;
                            push(libc::IPPROTO_UDP, libc::UDP_SEGMENT, &size.to_ne_bytes());
                        }
                        (libc::IPPROTO_IP, libc::IP_PKTINFO) if data.len() >= 8 => {
                            let mut info = [0u8; 12];
                            info[..4].copy_from_slice(&data[4..8]);
                            info[4..8].copy_from_slice(&data[..4]);
                            push(libc::IPPROTO_IP, libc::IP_PKTINFO, &info);
                        }
                        (level, kind) => push(level, kind, data),
                    }
                    at += cmsg_align(len);
                }
                end
            }

            #[repr(align(8))]
            struct Control([u8; 128]);

            /// # Safety
            /// The message and all it points to must be live for the call.
            pub unsafe fn WSASendMsg(
                socket: SOCKET,
                message: *const WSAMSG,
                _flags: u32,
                sent: Option<*mut u32>,
                _overlapped: Option<*mut OVERLAPPED>,
                _completion: LPWSAOVERLAPPED_COMPLETION_ROUTINE,
            ) -> i32 {
                let empty = libc::iovec {
                    iov_base: std::ptr::null_mut(),
                    iov_len: 0,
                };
                let mut vectors = [empty; 64];
                let mut control = Control([0; 128]);
                // SAFETY: the caller keeps the message, its buffers and its control data alive;
                // at most 64 buffers are read, and the kernel only reads through the copies.
                unsafe {
                    let message = &*message;
                    let count = message.dwBufferCount as usize;
                    if count > vectors.len() {
                        return set_errno(libc::EMSGSIZE);
                    }
                    let buffers: &[WSABUF] = if count == 0 {
                        &[]
                    } else {
                        std::slice::from_raw_parts(message.lpBuffers, count)
                    };
                    for (vector, buffer) in vectors.iter_mut().zip(buffers) {
                        vector.iov_base = buffer.buf.0.cast();
                        vector.iov_len = buffer.len as usize;
                    }
                    let length = if message.Control.len == 0 {
                        0
                    } else {
                        let given = std::slice::from_raw_parts(
                            message.Control.buf.0,
                            message.Control.len as usize,
                        );
                        control_for_linux(given, &mut control.0)
                    };
                    let mut header: libc::msghdr = std::mem::zeroed();
                    header.msg_name = message.name.cast();
                    header.msg_namelen = message.namelen;
                    header.msg_iov = vectors.as_mut_ptr();
                    header.msg_iovlen = count as _;
                    if length > 0 {
                        header.msg_control = control.0.as_mut_ptr().cast();
                        header.msg_controllen = length as _;
                    }
                    let result = libc::sendmsg(socket.0 as i32, &header, libc::MSG_NOSIGNAL);
                    if result < 0 {
                        return SOCKET_ERROR;
                    }
                    if let Some(sent) = sent {
                        *sent = result as u32;
                    }
                    0
                }
            }

            unsafe extern "system" fn receive_message(
                socket: SOCKET,
                message: *mut WSAMSG,
                size: *mut u32,
                _overlapped: *mut OVERLAPPED,
                _completion: LPWSAOVERLAPPED_COMPLETION_ROUTINE,
            ) -> i32 {
                // SAFETY: the caller keeps the message, its single buffer, its address storage
                // and its control buffer alive and sized as it says.
                unsafe {
                    let message = &mut *message;
                    let buffer = &*message.lpBuffers;
                    let mut vector = libc::iovec {
                        iov_base: buffer.buf.0.cast(),
                        iov_len: buffer.len as usize,
                    };
                    let mut header: libc::msghdr = std::mem::zeroed();
                    header.msg_name = message.name.cast();
                    header.msg_namelen = message.namelen;
                    header.msg_iov = &mut vector;
                    header.msg_iovlen = 1;
                    header.msg_control = message.Control.buf.0.cast();
                    header.msg_controllen = message.Control.len as _;
                    let result = libc::recvmsg(socket.0 as i32, &mut header, 0);
                    if result < 0 {
                        return SOCKET_ERROR;
                    }
                    message.namelen = header.msg_namelen;
                    message.dwFlags = header.msg_flags as u32;
                    message.Control.len = header.msg_controllen as u32;
                    // `in_pktinfo` holds the interface, the local address and the header's
                    // destination; the reader expects the address and then the interface.
                    let mut at = libc::CMSG_FIRSTHDR(&header);
                    while !at.is_null() {
                        if (*at).cmsg_level == libc::IPPROTO_IP
                            && (*at).cmsg_type == libc::IP_PKTINFO
                        {
                            let data = libc::CMSG_DATA(at);
                            let info = data.cast::<libc::in_pktinfo>().read_unaligned();
                            data.cast::<IN_PKTINFO>().write_unaligned(IN_PKTINFO {
                                ipi_addr: IN_ADDR {
                                    S_un: IN_ADDR_0 {
                                        S_addr: info.ipi_spec_dst.s_addr,
                                    },
                                },
                                ipi_ifindex: info.ipi_ifindex as u32,
                            });
                        }
                        at = libc::CMSG_NXTHDR(&header, at);
                    }
                    *size = result as u32;
                    0
                }
            }

            /// The address the kernel routes `peer` from: a connected datagram socket has it,
            /// and connecting one sends nothing.
            unsafe fn routing_query(
                peer: *const c_void,
                peer_len: u32,
                out: *mut c_void,
                out_len: u32,
                returned: *mut u32,
            ) -> i32 {
                // SAFETY: the caller's address and storage are live and sized as passed, and the
                // probe socket is closed once.
                unsafe {
                    let family = i32::from(*peer.cast::<libc::sa_family_t>());
                    let probe = libc::socket(family, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0);
                    if probe < 0 {
                        return SOCKET_ERROR;
                    }
                    let mut length = out_len;
                    let failed = libc::connect(probe, peer.cast(), peer_len) != 0
                        || libc::getsockname(probe, out.cast(), &mut length) != 0;
                    let error = std::io::Error::last_os_error().raw_os_error();
                    libc::close(probe);
                    if failed {
                        return set_errno(error.unwrap_or(libc::EINVAL));
                    }
                    *returned = length;
                    0
                }
            }

            /// # Safety
            /// Every pointer must be live for its stated length during the call.
            #[allow(clippy::too_many_arguments)]
            pub unsafe fn WSAIoctl(
                _socket: SOCKET,
                code: u32,
                input: Option<*const c_void>,
                input_len: u32,
                output: Option<*mut c_void>,
                output_len: u32,
                returned: *mut u32,
                _overlapped: Option<*mut OVERLAPPED>,
                _completion: LPWSAOVERLAPPED_COMPLETION_ROUTINE,
            ) -> i32 {
                match (code, input, output) {
                    // An unconnected Linux socket never reports another peer's ICMP errors.
                    (SIO_UDP_CONNRESET, ..) => 0,
                    (SIO_GET_EXTENSION_FUNCTION_POINTER, _, Some(output))
                        if output_len as usize >= size_of::<LPFN_WSARECVMSG>() =>
                    {
                        // SAFETY: the output has room for the function pointer (checked above).
                        unsafe {
                            output
                                .cast::<LPFN_WSARECVMSG>()
                                .write_unaligned(Some(receive_message));
                            *returned = size_of::<LPFN_WSARECVMSG>() as u32;
                        }
                        0
                    }
                    (SIO_ROUTING_INTERFACE_QUERY, Some(input), Some(output)) => {
                        // SAFETY: passed on from the caller unchanged.
                        unsafe { routing_query(input, input_len, output, output_len, returned) }
                    }
                    _ => set_errno(libc::EOPNOTSUPP),
                }
            }

            /// # Safety
            /// Always sound for a borrowed open socket; unsafe only as Winsock's is.
            pub unsafe fn setsockopt(
                socket: SOCKET,
                level: i32,
                option: i32,
                value: Option<&[u8]>,
            ) -> i32 {
                let Some(value) = value.and_then(|v| v.first_chunk::<4>()) else {
                    return set_errno(libc::EINVAL);
                };
                let mut value = i32::from_ne_bytes(*value);
                let mut option = option;
                match (level, option) {
                    (libc::IPPROTO_IPV6, libc::IPV6_PKTINFO) => option = libc::IPV6_RECVPKTINFO,
                    (libc::IPPROTO_IP, IP_DONTFRAGMENT) => {
                        value = if value != 0 {
                            libc::IP_PMTUDISC_DO
                        } else {
                            libc::IP_PMTUDISC_WANT
                        };
                    }
                    (libc::IPPROTO_IPV6, IPV6_DONTFRAG) => {
                        value = if value != 0 {
                            libc::IPV6_PMTUDISC_DO
                        } else {
                            libc::IPV6_PMTUDISC_WANT
                        };
                    }
                    _ => {}
                }
                // SAFETY: the option value is a live 4-byte integer of the length passed.
                unsafe {
                    libc::setsockopt(
                        socket.0 as i32,
                        level,
                        option,
                        (&raw const value).cast(),
                        size_of::<i32>() as u32,
                    )
                }
            }

            /// # Safety
            /// `polls` must point to `count` live entries.
            pub unsafe fn WSAPoll(polls: *mut WSAPOLLFD, count: u32, timeout_ms: i32) -> i32 {
                const MOST: usize = 16;
                let count = count as usize;
                if count > MOST {
                    return set_errno(libc::EINVAL);
                }
                // SAFETY: the caller passes `count` live entries, at most MOST of them.
                let entries = unsafe { std::slice::from_raw_parts_mut(polls, count) };
                let mut native = [libc::pollfd {
                    fd: -1,
                    events: 0,
                    revents: 0,
                }; MOST];
                for (to, from) in native.iter_mut().zip(entries.iter()) {
                    to.fd = from.fd.0 as i32;
                    to.events = from.events.0;
                }
                let end = (timeout_ms > 0).then(|| {
                    std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms as u64)
                });
                let mut left = timeout_ms;
                let ready = loop {
                    // SAFETY: `native` holds `count` initialized entries.
                    let ready = unsafe { libc::poll(native.as_mut_ptr(), count as _, left) };
                    if ready >= 0
                        || std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR)
                    {
                        break ready;
                    }
                    // A signal only shortens what is left of the wait.
                    if let Some(end) = end {
                        left = end
                            .saturating_duration_since(std::time::Instant::now())
                            .as_millis() as i32;
                    }
                };
                if ready > 0
                    && native[..count]
                        .iter()
                        .any(|p| p.revents & libc::POLLNVAL != 0)
                {
                    return set_errno(libc::ENOTSOCK);
                }
                for (to, from) in entries.iter_mut().zip(native.iter()) {
                    to.revents = WSAPOLL_EVENT_FLAGS(from.revents);
                }
                ready
            }
        }
    }
}
