//! Descriptor passing on connected `SOCK_SEQPACKET` sockets.
//!
//! Neither std nor tokio has a seqpacket socket type, so these are functions
//! over anything that is [`AsFd`]. Each message keeps its boundary and its
//! descriptors, so unlike a stream there is no framing to do, and a message
//! with descriptors may have an empty payload.
//!
//! FreeBSD differs in three ways:
//!
//! - A payload longer than your buffer is not an error. The rest arrives in the
//!   next receive.
//! - A non-blocking [`send_fds`] can accept only part of a message when the socket is
//!   nearly full, where Linux returns `WouldBlock`. If it returns less than
//!   `data.len()`, call `send_fds(sock, &data[sent..], NO_FDS)` until all of it is
//!   sent, adding each count to `sent` and waiting on `WouldBlock`. Send nothing else
//!   first, or the next message joins this one. In rare cases `WouldBlock` follows a
//!   delivery of the descriptors, so a retry may send them twice.
//! - It keeps messages apart only if the sender marks them with `MSG_EOR`.
//!   [`send_fds`] does, but a peer that isn't using this crate, or
//!   [`cmsg_sendmsg`](crate::cmsg_sendmsg), may not.
//!
//! macOS has no `AF_UNIX` `SOCK_SEQPACKET`. These functions never create a
//! socket, so nothing here stops them working on one you already have.

use std::io;
use std::os::unix::io::{AsFd, OwnedFd};

use crate::ext::{recv_array, recv_into, send_with_flags};
use crate::platform::SEQPACKET_SEND_FLAGS;

/// Send `data` and `fds` as one message. You keep your descriptors.
///
/// Returns the bytes accepted, which is all of `data` except on FreeBSD, where a
/// non-blocking send can stop short. See the [module docs](self).
pub fn send_fds(sock: &impl AsFd, data: &[u8], fds: &[impl AsFd]) -> io::Result<usize> {
    send_with_flags(sock.as_fd(), data, fds, SEQPACKET_SEND_FLAGS)
}

/// Receive one message with exactly `N` descriptors. Returns `(bytes_read, fds)`.
///
/// Any other number is `InvalidData`, and so is a payload that does not fit
/// `data_buf`, except on FreeBSD. When `N > 0`, a closed peer is `UnexpectedEof`, or first
/// `ConnectionReset` if it left your data unread. Keep receiving after that reset,
/// because messages the peer sent before closing can still follow. An empty message without
/// descriptors looks the same as a close. An error closes every descriptor
/// received.
pub fn recv_fds_array<const N: usize>(
    sock: &impl AsFd,
    data_buf: &mut [u8],
) -> io::Result<(usize, [OwnedFd; N])> {
    recv_array(sock.as_fd(), data_buf, true)
}

/// Receive one message with up to `N` descriptors and close any others. Returns
/// `(bytes_read, fds)`.
///
/// To notice extra descriptors, ask for one more than you accept: use
/// `recv_fds_into::<3>(&socket, &mut buf)` to accept two. A payload that
/// does not fit `data_buf` is `InvalidData`, except on FreeBSD.
///
/// A closed peer returns no bytes and no descriptors, or first `ConnectionReset`
/// if it left your data unread. Keep receiving after that reset, because messages
/// the peer sent before closing can still follow. An empty message without descriptors looks the
/// same as a close, so don't send those if you need to tell them apart.
pub fn recv_fds_into<const N: usize>(
    sock: &impl AsFd,
    data_buf: &mut [u8],
) -> io::Result<(usize, Vec<OwnedFd>)> {
    recv_into::<N>(sock.as_fd(), data_buf)
}

/// Async forms over a nonblocking socket registered with tokio's
/// [`AsyncFd`](::tokio::io::unix::AsyncFd). Enabled by the `tokio` feature.
/// Cancelling any of these loses nothing.
///
/// ```
/// use std::os::fd::OwnedFd;
/// use tokio::io::unix::AsyncFd;
/// use unix_ancillary::seqpacket;
///
/// async fn receive(socket: &AsyncFd<OwnedFd>) -> std::io::Result<OwnedFd> {
///     let mut buf = [0u8; 64];
///     let (_n, [fd]) = seqpacket::tokio::recv_fds_array(socket, &mut buf).await?;
///     Ok(fd)
/// }
/// ```
///
/// Make the socket non-blocking first, then wrap it with `AsyncFd::register`, or
/// with `AsyncFd::new` on Tokio versions that don't have `register`. `register` is
/// `unsafe`, and an `OwnedFd` meets its requirements.
#[cfg(feature = "tokio")]
pub mod tokio {
    use super::*;
    use ::tokio::io::unix::AsyncFd;
    use ::tokio::io::Interest;
    use std::os::unix::io::AsRawFd;

    /// Async [`send_fds`](super::send_fds). On FreeBSD, check for a short count: this
    /// socket is always non-blocking.
    pub async fn send_fds(
        sock: &AsyncFd<impl AsFd + AsRawFd>,
        data: &[u8],
        fds: &[impl AsFd],
    ) -> io::Result<usize> {
        sock.async_io(Interest::WRITABLE, |s| {
            send_with_flags(s.as_fd(), data, fds, SEQPACKET_SEND_FLAGS)
        })
        .await
    }

    /// Async [`recv_fds_array`](super::recv_fds_array).
    pub async fn recv_fds_array<const N: usize>(
        sock: &AsyncFd<impl AsFd + AsRawFd>,
        data_buf: &mut [u8],
    ) -> io::Result<(usize, [OwnedFd; N])> {
        sock.async_io(Interest::READABLE, |s| {
            recv_array(s.as_fd(), &mut *data_buf, true)
        })
        .await
    }

    /// Async [`recv_fds_into`](super::recv_fds_into).
    pub async fn recv_fds_into<const N: usize>(
        sock: &AsyncFd<impl AsFd + AsRawFd>,
        data_buf: &mut [u8],
    ) -> io::Result<(usize, Vec<OwnedFd>)> {
        sock.async_io(Interest::READABLE, |s| {
            recv_into::<N>(s.as_fd(), &mut *data_buf)
        })
        .await
    }
}
