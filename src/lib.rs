//! Pass open files and sockets between processes over Unix sockets.
//!
//! Send anything that is `AsFd`, or mix types with
//! `&[file.as_fd(), socket.as_fd()]`. Receive `OwnedFd`, which closes on drop.
//!
//! ```
//! use std::os::unix::net::UnixStream;
//! use unix_ancillary::UnixStreamExt;
//!
//! # fn main() -> std::io::Result<()> {
//! let (tx, rx) = UnixStream::pair()?;
//! let file = std::fs::File::open("/dev/null")?;
//! tx.send_fds_all(b"hello", &[&file])?;
//!
//! let mut buf = [0u8; 64];
//! let (n, [received]) = rx.recv_fds_array(&mut buf)?;
//! assert_eq!(&buf[..n], b"hello");
//! let received = std::fs::File::from(received);
//! # Ok(())
//! # }
//! ```
//!
//! # Where to start
//!
//! | Socket | Use |
//! |---|---|
//! | std stream or datagram | [`UnixStreamExt`], [`UnixDatagramExt`] |
//! | Tokio stream or datagram (`tokio` feature) | `AsyncUnixStreamExt`, `AsyncUnixDatagramExt` |
//! | `SOCK_SEQPACKET` | [`seqpacket`] |
//! | Any, with credentials (Linux and Android), several buffers or your own control buffer | [`cmsg_sendmsg`], [`cmsg_recvmsg`] |
//!
//! Every socket has the same three calls:
//!
//! - `send_fds` makes one `sendmsg`.
//! - `recv_fds_array` receives exactly the descriptors you ask for.
//! - `recv_fds_into` receives up to `N` and closes the rest.
//!
//! These take `&self`, so on Tokio's split halves call them through `half.as_ref()`.
//!
//! On a stream, send with `send_fds_all` instead. A single `send_fds` can deliver
//! the descriptors but only part of the bytes.
//!
//! # Streams have no message boundaries
//!
//! A receive can return part of one send, or data from several. Use framing, or
//! a datagram or seqpacket socket, when it matters which bytes a descriptor
//! came with. The `framed` example shows how to do it on a stream. A stream send with descriptors needs at least one payload byte.
//!
//! # Errors
//!
//! This is what Linux does. See [`platform_differences`] for
//! the others. Receive rows are for `recv_fds_array` with `N > 0` and a buffer that isn't
//! empty:
//!
//! | What happened | Stream | Seqpacket | Datagram |
//! |---|---|---|---|
//! | Receive: peer closed | `UnexpectedEof` | `UnexpectedEof` | No error, keeps waiting |
//! | Receive: peer closed with your data unread | `ConnectionReset` once, after any data still queued, then `UnexpectedEof` | `ConnectionReset` once, before any messages still queued | No error, keeps waiting |
//! | Receive: wrong number of descriptors | `InvalidData` | `InvalidData` | `InvalidData` |
//! | Receive: descriptors truncated | `InvalidData` | `InvalidData` | `InvalidData` |
//! | Receive: payload longer than the buffer | No error, the rest comes next | `InvalidData` | `InvalidData` |
//! | Either: would block, on a non-blocking socket or after a timeout | `WouldBlock` | `WouldBlock` | `WouldBlock` |
//! | Send: peer closed | `BrokenPipe` | `BrokenPipe` | `ConnectionRefused`, then `NotConnected` |
//! | Send: peer closed with your data unread | `BrokenPipe` or `ConnectionReset` | `ConnectionReset` once, then `BrokenPipe` | Same as above |
//! | Send: more than 253 descriptors | `InvalidInput` | `InvalidInput` | `InvalidInput` |
//! | Send: descriptors but no bytes | `InvalidInput` | Allowed | Allowed |
//!
//! `recv_fds_into` accepts any number of descriptors and closes those beyond `N`.
//! Where the table says `UnexpectedEof`, it returns no bytes and no descriptors.
//! On seqpacket, an empty message without descriptors looks the same as a close.
//!
//! On seqpacket, keep receiving after `ConnectionReset` until the peer shows as
//! closed, or you lose messages that were already delivered.
//!
//! On a datagram socket, receive what is queued before sending to a peer that may
//! have closed. On Linux, the `ConnectionRefused` send discards it.
//!
//! After `InvalidData` on a stream, drop the connection. Some bytes are gone, so
//! you no longer know where the next message starts.
//!
//! A failed receive closes every descriptor the kernel handed over. To inspect a
//! truncated message instead, use [`cmsg_recvmsg`]. `EINTR` is retried for you.
//!
//! # More
//!
//! - [`platform_differences`]: what changes outside Linux, including a fork race on
//!   macOS.
//! - [`performance`]: what a call costs, and how to go faster.

#![deny(unsafe_op_in_unsafe_fn)]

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

// Documentation pages, not part of the API.
#[cfg(doc)]
#[path = "guide/performance.rs"]
pub mod performance;
#[cfg(doc)]
#[path = "guide/platform_differences.rs"]
pub mod platform_differences;

pub use ancillary::{AncillaryData, AncillaryError, Messages, ScmRights, SocketAncillary};
#[cfg(any(target_os = "linux", target_os = "android"))]
pub use credentials::{passcred, set_passcred, ScmCredentials};
pub use ext::{SendAllError, UnixDatagramExt, UnixStreamExt, NO_FDS};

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
    /// `true` if `MSG_TRUNC` was set: the datagram or seqpacket payload did not
    /// fit the iov buffers. The rest is lost, unless you were only peeking. Stream
    /// sockets never set this, and neither does a FreeBSD seqpacket socket, see
    /// [`seqpacket`].
    pub data_truncated: bool,
}

/// Send data with ancillary control messages over a Unix socket.
///
/// Low-level API. Prefer [`UnixStreamExt::send_fds_all`] on streams. On a FreeBSD
/// seqpacket socket this doesn't mark the end of a message, so messages can join,
/// see [`seqpacket`].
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
    cmsg::sendmsg_vectored(fd, iov, ancillary.buffer, ancillary.length, 0)
}

/// Receive data with ancillary control messages from a Unix socket.
///
/// Low-level API. Prefer [`UnixStreamExt::recv_fds_array`] for convenience.
/// Previously unread descriptors are closed before attempting this receive,
/// including when it returns an error. On success, use
/// [`SocketAncillary::messages`] to drain the newly owned descriptors.
///
/// On non-`MSG_CMSG_CLOEXEC` platforms, all received fds have `FD_CLOEXEC`
/// set before this function returns. If that fails for any fd, every
/// received fd is closed and the error is propagated.
///
/// Truncation is reported in [`RecvResult`], not as an error, so check it. This
/// receives a header and a body into separate buffers:
///
/// ```
/// use std::io::{ErrorKind, IoSlice, IoSliceMut};
/// use std::os::fd::AsFd;
/// use std::os::unix::net::UnixDatagram;
/// use unix_ancillary::{cmsg_recvmsg, cmsg_sendmsg, AncillaryData, SocketAncillary};
///
/// # fn main() -> std::io::Result<()> {
/// let (tx, rx) = UnixDatagram::pair()?;
/// let mut storage = [0u8; 128];
/// let mut ancillary = SocketAncillary::new(&mut storage);
/// ancillary.add_fds(&[tx.as_fd()])?;
/// let parts = [IoSlice::new(b"HDR:"), IoSlice::new(b"body")];
/// cmsg_sendmsg(tx.as_fd(), &parts, &ancillary)?;
///
/// let (mut head, mut body) = ([0u8; 4], [0u8; 64]);
/// let mut storage = [0u8; 128];
/// let mut ancillary = SocketAncillary::new(&mut storage);
/// let mut parts = [IoSliceMut::new(&mut head), IoSliceMut::new(&mut body)];
/// let result = cmsg_recvmsg(rx.as_fd(), &mut parts, &mut ancillary)?;
/// if result.truncated || result.data_truncated {
///     return Err(ErrorKind::InvalidData.into());
/// }
/// for message in ancillary.messages() {
///     if let AncillaryData::ScmRights(fds) = message {
///         assert_eq!(fds.count(), 1);
///     }
/// }
/// # Ok(())
/// # }
/// ```
///
/// On a Tokio socket, call this and [`cmsg_sendmsg`] inside the socket's
/// `async_io`, for example
/// `stream.async_io(Interest::READABLE, || cmsg_recvmsg(stream.as_fd(), ..))`.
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
    // Linux attaches blank credentials to the end of a stream. Nobody sent them,
    // and their uid is whatever host root maps to here, so it can pass for root or
    // another real user. An empty message on another socket type is a real one, and
    // so is one with descriptors, which a receive with no room for bytes can return.
    if result.bytes_read == 0
        && received.iter().any(|m| m.is_credentials_without_pid())
        && received.iter().all(|m| m.fds().is_empty())
        && cmsg::is_stream(fd)
    {
        received.retain(|m| !m.is_credentials_without_pid());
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

// Compile the examples in the Markdown files as doctests.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
mod readme {}
#[cfg(doctest)]
#[doc = include_str!("../MIGRATION.md")]
mod migration {}
