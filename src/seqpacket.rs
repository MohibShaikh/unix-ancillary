//! Descriptor passing on connected `SOCK_SEQPACKET` sockets.
//!
//! Neither std nor tokio has a seqpacket socket type, so these are functions
//! over anything that is [`AsFd`]. Each message keeps its boundary and its
//! descriptors, so unlike a stream there is no framing to do, and a message
//! with descriptors may have an empty payload.
//!
//! macOS has no `AF_UNIX` `SOCK_SEQPACKET`. These functions never create a
//! socket, so nothing here stops them working on one you already have.

use std::io;
use std::os::unix::io::{AsFd, OwnedFd};

use crate::ext::{recv_array, recv_into, send};

/// Send `data` and `fds` as one message. You keep your descriptors.
pub fn send_fds(sock: &impl AsFd, data: &[u8], fds: &[impl AsFd]) -> io::Result<usize> {
    send(sock.as_fd(), data, fds)
}

/// Receive one message with exactly `N` descriptors. Returns `(bytes_read, fds)`.
///
/// Any other number is `InvalidData`, and so is a payload that does not fit
/// `data_buf`. When `N > 0`, a closed peer is `UnexpectedEof`, or first
/// `ConnectionReset` if it left your data unread. An empty message without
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
/// To notice extra descriptors, ask for one more than you accept. A payload that
/// does not fit `data_buf` is `InvalidData`.
///
/// A closed peer returns no bytes and no descriptors, or first `ConnectionReset`
/// if it left your data unread. An empty message without descriptors looks the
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
#[cfg(feature = "tokio")]
pub mod tokio {
    use super::*;
    use ::tokio::io::unix::AsyncFd;
    use ::tokio::io::Interest;
    use std::os::unix::io::AsRawFd;

    /// Async [`send_fds`](super::send_fds).
    pub async fn send_fds(
        sock: &AsyncFd<impl AsFd + AsRawFd>,
        data: &[u8],
        fds: &[impl AsFd],
    ) -> io::Result<usize> {
        sock.async_io(Interest::WRITABLE, |s| send(s.as_fd(), data, fds))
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
