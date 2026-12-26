//! Descriptor passing on tokio sockets. Enabled by the `tokio` feature.
//!
//! Each call runs the same code as the blocking traits inside tokio's
//! `async_io`, which retries on `WouldBlock`. A receive that would block has not
//! taken any descriptors, so a retry or a cancelled receive loses nothing.
#![allow(async_fn_in_trait)]

use std::io;
use std::os::unix::io::{AsFd, OwnedFd};

use tokio::io::Interest;
use tokio::net::{UnixDatagram, UnixStream};

use crate::ext::{check_stream_send, recv_array, recv_into, sealed, send, SendAll, SendAllError};

/// Descriptor passing on tokio's [`UnixStream`].
///
/// The async form of [`UnixStreamExt`](crate::UnixStreamExt). Cancelling a
/// receive or [`send_fds`](Self::send_fds) loses nothing.
pub trait AsyncUnixStreamExt: sealed::Sealed {
    /// Send all of `data`, with `fds` attached to the first bytes.
    ///
    /// This is the one to use on a stream. You keep your descriptors. With descriptors,
    /// `data` needs at least one byte.
    ///
    /// A full socket is not an error here: this waits for room, so you don't need the
    /// `WouldBlock` loop shown on [`SendAllError`]. On any other error, read that page
    /// before you retry, because the peer may already have the descriptors.
    ///
    /// If you cancel this, for example with `tokio::select!`, the descriptors and part of
    /// `data` may already be sent, with no way to tell. Drop the connection then.
    ///
    /// This can make several sends, so concurrent calls on one socket can mix their
    /// bytes. Hold a lock around the whole call if threads or tasks share it.
    async fn send_fds_all(&self, data: &[u8], fds: &[impl AsFd]) -> Result<(), SendAllError>;

    /// Make one `sendmsg` call and return how many bytes it accepted.
    ///
    /// It can accept only part of `data` and still deliver every descriptor, so send
    /// the rest without them. [`send_fds_all`](Self::send_fds_all) does that for you.
    async fn send_fds(&self, data: &[u8], fds: &[impl AsFd]) -> io::Result<usize>;

    /// Receive exactly `N` descriptors. Returns `(bytes_read, fds)`.
    ///
    /// ```no_run
    /// # use unix_ancillary::AsyncUnixStreamExt;
    /// # async fn f(rx: tokio::net::UnixStream) -> std::io::Result<()> {
    /// let mut buf = [0u8; 64];
    /// let (n, [file]) = rx.recv_fds_array(&mut buf).await?;
    /// let file = std::fs::File::from(file);
    /// # std::io::Result::Ok(()) }
    /// ```
    ///
    /// Any other number is `InvalidData`. A closed peer is `UnexpectedEof`, or first
    /// `ConnectionReset` if it left your data unread. An error closes every descriptor
    /// received.
    ///
    /// Drop the connection after `InvalidData`. Some bytes are gone, so you no longer
    /// know where the next message starts.
    ///
    /// If `N` is 0 or `data_buf` is empty, a closed peer is not detected.
    async fn recv_fds_array<const N: usize>(
        &self,
        data_buf: &mut [u8],
    ) -> io::Result<(usize, [OwnedFd; N])>;

    /// Receive up to `N` descriptors and close any others without an error, so ask
    /// for one more than you accept if you need to notice them. Returns
    /// `(bytes_read, fds)`.
    ///
    /// ```no_run
    /// # use unix_ancillary::AsyncUnixStreamExt;
    /// # async fn f(rx: tokio::net::UnixStream) -> std::io::Result<()> {
    /// let mut buf = [0u8; 64];
    /// // Accept at most two, and notice a third.
    /// let (n, fds) = rx.recv_fds_into::<3>(&mut buf).await?;
    /// if fds.len() > 2 {
    ///     return Err(std::io::ErrorKind::InvalidData.into());
    /// }
    /// # Ok(()) }
    /// ```
    ///
    /// A closed peer returns no bytes and no descriptors, or first `ConnectionReset` if it left your
    /// data unread.
    ///
    /// Drop the connection after `InvalidData`, which means descriptors were truncated.
    /// Some bytes are gone, so you no longer know where the next message starts.
    async fn recv_fds_into<const N: usize>(
        &self,
        data_buf: &mut [u8],
    ) -> io::Result<(usize, Vec<OwnedFd>)>;
}

impl AsyncUnixStreamExt for UnixStream {
    async fn send_fds_all(&self, data: &[u8], fds: &[impl AsFd]) -> Result<(), SendAllError> {
        let mut progress = SendAll::new(data, fds)?;
        while !progress.is_done() {
            let result = self
                .async_io(Interest::WRITABLE, || progress.send(self.as_fd()))
                .await;
            progress.advance(result)?;
        }
        Ok(())
    }

    async fn send_fds(&self, data: &[u8], fds: &[impl AsFd]) -> io::Result<usize> {
        check_stream_send(data, fds)?;
        self.async_io(Interest::WRITABLE, || send(self.as_fd(), data, fds))
            .await
    }

    async fn recv_fds_array<const N: usize>(
        &self,
        data_buf: &mut [u8],
    ) -> io::Result<(usize, [OwnedFd; N])> {
        // With no room for bytes, reading none says nothing about the peer.
        let can_close = !data_buf.is_empty();
        self.async_io(Interest::READABLE, || {
            recv_array(self.as_fd(), &mut *data_buf, can_close)
        })
        .await
    }

    async fn recv_fds_into<const N: usize>(
        &self,
        data_buf: &mut [u8],
    ) -> io::Result<(usize, Vec<OwnedFd>)> {
        self.async_io(Interest::READABLE, || {
            recv_into::<N>(self.as_fd(), &mut *data_buf)
        })
        .await
    }
}

/// Descriptor passing on tokio's connected [`UnixDatagram`].
///
/// The async form of [`UnixDatagramExt`](crate::UnixDatagramExt). Cancelling any
/// of these loses nothing.
pub trait AsyncUnixDatagramExt: sealed::Sealed {
    /// Send `data` and `fds` as one datagram. You keep your descriptors.
    async fn send_fds(&self, data: &[u8], fds: &[impl AsFd]) -> io::Result<usize>;

    /// Receive exactly `N` descriptors. Returns `(bytes_read, fds)`.
    ///
    /// ```no_run
    /// # use unix_ancillary::AsyncUnixDatagramExt;
    /// # async fn f(rx: tokio::net::UnixDatagram) -> std::io::Result<()> {
    /// let mut buf = [0u8; 64];
    /// let (n, [file]) = rx.recv_fds_array(&mut buf).await?;
    /// let file = std::fs::File::from(file);
    /// # std::io::Result::Ok(()) }
    /// ```
    ///
    /// Any other number is `InvalidData`, and so is a payload that does not fit
    /// `data_buf`. An error closes every descriptor received.
    async fn recv_fds_array<const N: usize>(
        &self,
        data_buf: &mut [u8],
    ) -> io::Result<(usize, [OwnedFd; N])>;

    /// Receive up to `N` descriptors and close any others without an error, so ask
    /// for one more than you accept if you need to notice them. Returns
    /// `(bytes_read, fds)`.
    ///
    /// ```no_run
    /// # use unix_ancillary::AsyncUnixDatagramExt;
    /// # async fn f(rx: tokio::net::UnixDatagram) -> std::io::Result<()> {
    /// let mut buf = [0u8; 64];
    /// // Accept at most two, and notice a third.
    /// let (n, fds) = rx.recv_fds_into::<3>(&mut buf).await?;
    /// if fds.len() > 2 {
    ///     return Err(std::io::ErrorKind::InvalidData.into());
    /// }
    /// # Ok(()) }
    /// ```
    ///
    /// A payload that does not fit `data_buf` is `InvalidData`.
    async fn recv_fds_into<const N: usize>(
        &self,
        data_buf: &mut [u8],
    ) -> io::Result<(usize, Vec<OwnedFd>)>;
}

impl AsyncUnixDatagramExt for UnixDatagram {
    async fn send_fds(&self, data: &[u8], fds: &[impl AsFd]) -> io::Result<usize> {
        self.async_io(Interest::WRITABLE, || send(self.as_fd(), data, fds))
            .await
    }

    async fn recv_fds_array<const N: usize>(
        &self,
        data_buf: &mut [u8],
    ) -> io::Result<(usize, [OwnedFd; N])> {
        self.async_io(Interest::READABLE, || {
            recv_array(self.as_fd(), &mut *data_buf, false)
        })
        .await
    }

    async fn recv_fds_into<const N: usize>(
        &self,
        data_buf: &mut [u8],
    ) -> io::Result<(usize, Vec<OwnedFd>)> {
        self.async_io(Interest::READABLE, || {
            recv_into::<N>(self.as_fd(), &mut *data_buf)
        })
        .await
    }
}
