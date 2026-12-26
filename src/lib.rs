//! Safe, ergonomic Unix socket ancillary data (SCM_RIGHTS fd passing).
//!
//! This crate provides a safe Rust API for sending and receiving file
//! descriptors over Unix domain sockets via `SCM_RIGHTS`.
//!
//! # Design
//!
//! - **No `RawFd` in the public API** — `OwnedFd` and `BorrowedFd` only.
//! - **Automatic cleanup** — received fds are `OwnedFd`, closed on drop.
//! - **Ownership on receive** — descriptors are owned before the receive
//!   function returns. Low-level buffers close unread descriptors on clear,
//!   reuse or drop; message iterators close unconsumed descriptors on drop.
//! - **CLOEXEC errors are surfaced** — on platforms without
//!   `MSG_CMSG_CLOEXEC` (notably macOS), a failed `fcntl` closes the whole batch.
//!
//! # Truncation policy
//!
//! Convenience receives reject ancillary truncation and datagram payload
//! truncation with `InvalidData`, closing every descriptor delivered in the
//! control buffer. Linux/Android reserve room for 253 descriptors plus sender
//! credentials. BSD uses a 253-descriptor floor; this is not a claim about
//! every BSD kernel's maximum. macOS reserves 254 descriptors (XNU's single-
//! message limit). Other targets reserve the requested count clamped to
//! `253..=1000`. Additional control messages or platform limits can still cause
//! truncation; callers must handle the error.
//!
//! Low-level [`cmsg_recvmsg`] exposes truncation flags and owns the delivered
//! descriptors even when truncated, including on Apple kernels, which report a
//! length longer than what they copied. Size [`SocketAncillary`] for the messages
//! your protocol accepts, then drain [`SocketAncillary::messages`] once.
//! Platform handling of descriptors omitted from the control buffer is a
//! kernel responsibility; this crate cannot close descriptors it cannot observe.
//!
//! # CLOEXEC race on macOS
//!
//! macOS lacks `MSG_CMSG_CLOEXEC` on `recvmsg`. This crate sets `FD_CLOEXEC`
//! via `fcntl` immediately after the syscall returns, but a concurrent
//! `fork`+`exec` between the two can leak the fd into the child. If your
//! workload forks concurrently with fd-receiving threads, hold a fork lock
//! around the receive.
//!
//! # Cost
//!
//! A send does not allocate. A receive allocates the returned `Vec` when
//! descriptors arrive, and `recv_fds` also allocates its data buffer. Control
//! storage up to 4 KiB stays on the stack. macOS adds one `setsockopt` per send
//! and one `fcntl` per received descriptor.
//!
//! # Going faster
//!
//! Nearly all the time in a handoff is spent in the kernel, so the way to go
//! faster is to ask the kernel for less.
//!
//! - **Batch.** If several descriptors are ready together, send them in one
//!   message. This is often faster per descriptor, so measure it. Linux allows
//!   253 per message, and an error loses the whole batch.
//! - **Pass long-lived descriptors once.** Let the receiver keep them, and send
//!   small ids over the same socket afterwards. Both sides then have to agree on
//!   when an id is retired and what happens on reconnect. Closing your copy does
//!   not close the receiver's.
//! - **Share large data instead of copying it.** On Linux, pass a sealed `memfd`
//!   and let the receiver read the parts it needs. This suits data that is read
//!   many times. The `sealed_snapshot` example shows the checks the receiver
//!   needs.
//! - **For a constant stream of messages**, use a shared-memory crate such as
//!   [`shmem-ipc`](https://docs.rs/shmem-ipc) or
//!   [`iceoryx2`](https://docs.rs/iceoryx2).
//!
//! # Quick start
//!
//! ```no_run
//! use std::os::unix::net::UnixStream;
//! use unix_ancillary::UnixStreamExt;
//!
//! let (tx, rx) = UnixStream::pair().unwrap();
//!
//! let file = std::fs::File::open("/dev/null").unwrap();
//! tx.send_fds(b"hello", &[&file]).unwrap();
//!
//! let recv = rx.recv_fds::<1>().unwrap();
//! assert_eq!(&recv.data[..], b"hello");
//! assert_eq!(recv.fds.len(), 1);
//! ```
//!
//! # Stream semantics
//!
//! Unix streams do not preserve send-call boundaries: a receive call may
//! return bytes or descriptors from multiple sends, or only part of one send.
//! Use a framed protocol (or a datagram / seqpacket socket) when
//! descriptor-to-message association matters. Sending one or more descriptors
//! over a stream requires at least one payload byte.
//!
//! # Choosing a send / receive method
//!
//! - [`UnixStreamExt::send_fds`] is one `sendmsg` — a single atomic call,
//!   not a message transaction. A partial accept leaves descriptors
//!   delivered and bytes pending.
//! - [`UnixStreamExt::send_fds_all`] sends descriptors exactly once, then
//!   completes the remaining ordinary bytes with signal-safe sends.
//! - [`UnixStreamExt::recv_fds`] is permissive: up to `N` descriptors, and
//!   surplus descriptors are closed automatically.
//! - [`UnixStreamExt::recv_fds_exact`] validates the descriptor count,
//!   returning `InvalidData` unless the peer sent exactly `N`.
//! - Datagram methods reject payload truncation with `InvalidData`; use
//!   [`cmsg_recvmsg`] to inspect a truncated datagram via
//!   [`RecvResult::data_truncated`].
//! - Sends are `SIGPIPE`-safe (`MSG_NOSIGNAL` on Linux, Android, BSD, and
//!   illumos/Solaris; `SO_NOSIGPIPE` on Apple; illumos/Solaris are
//!   compile-checked only) and retry internally on `EINTR`.

#![deny(unsafe_op_in_unsafe_fn)]
#![doc = include_str!("../MIGRATION.md")]

#[cfg(not(unix))]
compile_error!("unix-ancillary only supports Unix platforms");

mod ancillary;
#[cfg(feature = "tokio")]
mod asyncio;
mod cmsg;
#[cfg(any(target_os = "linux", target_os = "android"))]
mod credentials;
mod ext;
mod platform;
pub mod seqpacket;

pub use ancillary::{AncillaryData, AncillaryError, Messages, ScmRights, SocketAncillary};
#[cfg(any(target_os = "linux", target_os = "android"))]
pub use credentials::{passcred, set_passcred, ScmCredentials};
pub use ext::{ReceivedFds, UnixDatagramExt, UnixStreamExt};

#[cfg(feature = "tokio")]
pub use asyncio::{AsyncUnixDatagramExt, AsyncUnixStreamExt};

#[doc(hidden)]
pub use ancillary::__fuzz_parse;

use std::io;
use std::os::unix::io::BorrowedFd;

/// Result returned by [`cmsg_recvmsg`].
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub struct RecvResult {
    /// Bytes written into the iov buffers.
    pub bytes_read: usize,
    /// `true` if `MSG_CTRUNC` was set on the underlying `recvmsg`.
    pub truncated: bool,
    /// `true` if `MSG_TRUNC` was set: the datagram payload did not fit the
    /// iov buffers and was truncated. Stream sockets never set this.
    pub data_truncated: bool,
}

/// Send data with ancillary control messages over a Unix socket.
///
/// Low-level API. Prefer [`UnixStreamExt::send_fds`] for convenience.
///
/// Unlike the convenience methods, this does not check the stream payload rule.
/// On a stream, an empty payload returns `Ok(0)` and delivers no descriptors.
pub fn cmsg_sendmsg(
    fd: BorrowedFd<'_>,
    iov: &[io::IoSlice<'_>],
    ancillary: &SocketAncillary<'_>,
) -> io::Result<usize> {
    if ancillary.receive_mode {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "clear the receive buffer before building a send",
        ));
    }
    cmsg::sendmsg_vectored(fd, iov, ancillary.buffer, ancillary.length)
}

/// Receive data with ancillary control messages from a Unix socket.
///
/// Low-level API. Prefer [`UnixStreamExt::recv_fds`] for convenience.
/// Previously unread descriptors are closed before attempting this receive,
/// including when it returns an error. On success, use
/// [`SocketAncillary::messages`] to drain the newly owned descriptors.
///
/// On non-`MSG_CMSG_CLOEXEC` platforms, all received fds have `FD_CLOEXEC`
/// set before this function returns. If that fails for any fd, every
/// received fd is closed and the error is propagated.
pub fn cmsg_recvmsg(
    fd: BorrowedFd<'_>,
    iov: &mut [io::IoSliceMut<'_>],
    ancillary: &mut SocketAncillary<'_>,
) -> io::Result<RecvResult> {
    recv_into_ancillary(fd, iov, ancillary, 0)
}

/// Like [`cmsg_recvmsg`], but leave the message queued (`MSG_PEEK`).
///
/// Linux and Android only: their kernels install a fresh duplicate of each
/// descriptor on every peek, so what this returns is safely owned. The final
/// real receive delivers its own copies, and every copy must be closed. XNU does
/// not install descriptors on peek, and no BSD kernel has been tested.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub fn cmsg_recvmsg_peek(
    fd: BorrowedFd<'_>,
    iov: &mut [io::IoSliceMut<'_>],
    ancillary: &mut SocketAncillary<'_>,
) -> io::Result<RecvResult> {
    recv_into_ancillary(fd, iov, ancillary, libc::MSG_PEEK)
}

fn recv_into_ancillary(
    fd: BorrowedFd<'_>,
    iov: &mut [io::IoSliceMut<'_>],
    ancillary: &mut SocketAncillary<'_>,
    extra_flags: libc::c_int,
) -> io::Result<RecvResult> {
    ancillary.clear();
    ancillary.receive_mode = true;
    let result = cmsg::recvmsg_raw(fd, iov, ancillary.buffer, extra_flags)?;
    let received = &mut ancillary.received;
    // SAFETY: this is fresh, kernel-produced recvmsg output, consumed once.
    // Establish ownership before fallible CLOEXEC processing so an error drops
    // every delivered descriptor, including those not yet processed.
    unsafe {
        ancillary::take_received(&ancillary.buffer[..result.ancillary_len], |message| {
            received.push(message)
        });
    }
    if let Err(err) = platform::cloexec_received(received.iter().flat_map(|m| m.fds())) {
        received.clear();
        return Err(err);
    }
    ancillary.length = result.ancillary_len;
    ancillary.truncated = result.ancillary_truncated;
    Ok(RecvResult {
        bytes_read: result.bytes_read,
        truncated: result.ancillary_truncated,
        data_truncated: result.data_truncated,
    })
}
