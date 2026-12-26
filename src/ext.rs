use std::fmt;
use std::io;
use std::os::unix::io::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::os::unix::net::{UnixDatagram, UnixStream};

use crate::ancillary::{with_control, AncillaryError, SocketAncillary};
use crate::cmsg;
use crate::platform;

/// Keeps the extension traits closed, so adding a method doesn't break
/// implementors.
pub(crate) mod sealed {
    pub trait Sealed {}
    impl Sealed for std::os::unix::net::UnixStream {}
    impl Sealed for std::os::unix::net::UnixDatagram {}
    #[cfg(feature = "tokio")]
    impl Sealed for tokio::net::UnixStream {}
    #[cfg(feature = "tokio")]
    impl Sealed for tokio::net::UnixDatagram {}
}

/// An empty descriptor list, for sending bytes alone.
///
/// A plain `&[]` doesn't compile there, because its type is unknown.
pub const NO_FDS: &[BorrowedFd<'static>] = &[];

/// `send_fds_all` failed, possibly after sending something.
///
/// The descriptors go out with the first bytes. What to do depends on the error:
///
/// - **`WouldBlock`**, from a non-blocking socket or a write timeout. The tokio
///   methods wait instead, so they never return it. If
///   [`bytes_sent`] is 0, nothing was sent, so retry the same call. Otherwise the
///   descriptors went too, so finish without them:
///   `send_fds_all(&data[sent..], NO_FDS)`. That can fail partway as well, so keep
///   adding its `bytes_sent` to `sent`. Don't finish with `write_all`, which
///   doesn't say how far it got. On FreeBSD, 0 bytes can in rare cases follow a
///   delivery of the descriptors, so a retry may send them twice.
/// - **`BrokenPipe` or `ConnectionReset`.** The peer closed, so the connection is
///   finished. It may have received the descriptors first. macOS and the BSDs can
///   report 0 bytes even then, so don't rely on the count to decide whether to send
///   them to someone else.
/// - **Anything else.** If `bytes_sent` is 0, nothing was sent.
///
/// ```
/// use std::io::{ErrorKind, Result};
/// use std::os::fd::AsFd;
/// use std::os::unix::net::UnixStream;
/// use unix_ancillary::{UnixStreamExt, NO_FDS};
///
/// /// Send everything on a non-blocking socket, calling `wait` when it is full.
/// fn send(tx: &UnixStream, data: &[u8], fds: &[impl AsFd], wait: impl Fn()) -> Result<()> {
///     let mut sent = 0;
///     loop {
///         let result = match sent {
///             0 => tx.send_fds_all(data, fds),
///             _ => tx.send_fds_all(&data[sent..], NO_FDS),
///         };
///         match result {
///             Err(err) if err.kind() == ErrorKind::WouldBlock => sent += err.bytes_sent(),
///             other => return Ok(other?),
///         }
///         wait();
///     }
/// }
/// # let (tx, rx) = UnixStream::pair()?;
/// # tx.set_nonblocking(true)?;
/// # let data = vec![7u8; 1 << 20];
/// # let reader = std::thread::spawn(move || {
/// #     let (mut total, mut fds, mut buf) = (0, 0, [0u8; 4096]);
/// #     while total < 1 << 20 {
/// #         let (n, more) = rx.recv_fds_into::<2>(&mut buf).unwrap();
/// #         total += n;
/// #         fds += more.len();
/// #     }
/// #     fds
/// # });
/// # send(&tx, &data, &[&tx], std::thread::yield_now)?;
/// # assert_eq!(reader.join().unwrap(), 1);
/// # Ok::<(), std::io::Error>(())
/// ```
///
/// `?` converts this into the underlying [`io::Error`] in functions that return
/// [`io::Result`].
///
/// [`bytes_sent`]: Self::bytes_sent
#[derive(Debug)]
pub struct SendAllError {
    error: io::Error,
    bytes_sent: usize,
}

impl SendAllError {
    /// How many payload bytes the kernel said it accepted before the error. This
    /// can be too low if the peer closed, see [`SendAllError`].
    pub fn bytes_sent(&self) -> usize {
        self.bytes_sent
    }

    /// The underlying error.
    pub fn io_error(&self) -> &io::Error {
        &self.error
    }

    /// The kind of the underlying error.
    pub fn kind(&self) -> io::ErrorKind {
        self.error.kind()
    }
}

impl fmt::Display for SendAllError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "send failed after {} bytes: {}",
            self.bytes_sent, self.error
        )
    }
}

impl std::error::Error for SendAllError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.error)
    }
}

impl From<SendAllError> for io::Error {
    fn from(err: SendAllError) -> Self {
        err.error
    }
}

/// Progress of a `send_fds_all`, shared by the blocking and async loops.
pub(crate) struct SendAll<'a, F> {
    data: &'a [u8],
    fds: &'a [F],
    sent: usize,
}

impl<'a, F: AsFd> SendAll<'a, F> {
    pub(crate) fn new(data: &'a [u8], fds: &'a [F]) -> Result<Self, SendAllError> {
        check_stream_send(data, fds).map_err(|error| SendAllError {
            error,
            bytes_sent: 0,
        })?;
        Ok(Self { data, fds, sent: 0 })
    }

    pub(crate) fn is_done(&self) -> bool {
        self.sent == self.data.len()
    }

    pub(crate) fn send(&self, fd: BorrowedFd<'_>) -> io::Result<usize> {
        // Once any byte is out the descriptors are too, so never attach them again.
        let fds = if self.sent == 0 { self.fds } else { &[] };
        send(fd, &self.data[self.sent..], fds)
    }

    pub(crate) fn advance(&mut self, result: io::Result<usize>) -> Result<(), SendAllError> {
        let error = match result {
            Ok(0) => io::Error::new(io::ErrorKind::WriteZero, "socket accepted no bytes"),
            Ok(n) => {
                self.sent += n;
                return Ok(());
            }
            Err(err) => err,
        };
        Err(SendAllError {
            error,
            bytes_sent: self.sent,
        })
    }
}

/// A stream carries descriptors only alongside a payload byte. Checked before
/// waiting for the socket, so the async forms can't wait forever on a bad call.
pub(crate) fn check_stream_send<F>(data: &[u8], fds: &[F]) -> io::Result<()> {
    if data.is_empty() && !fds.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "SCM_RIGHTS over a Unix stream requires at least one payload byte",
        ));
    }
    Ok(())
}

/// One `sendmsg` with `data` and `fds`.
pub(crate) fn send<F: AsFd>(fd: BorrowedFd<'_>, data: &[u8], fds: &[F]) -> io::Result<usize> {
    send_with_flags(fd, data, fds, 0)
}

pub(crate) fn send_with_flags<F: AsFd>(
    fd: BorrowedFd<'_>,
    data: &[u8],
    fds: &[F],
    flags: libc::c_int,
) -> io::Result<usize> {
    let iov = [io::IoSlice::new(data)];
    // No descriptors: send no control message, not an empty SCM_RIGHTS header.
    if fds.is_empty() {
        return cmsg::sendmsg_vectored(fd, &iov, &[], 0, flags);
    }
    let size = SocketAncillary::checked_buffer_size_for_rights(fds.len()).ok_or(AncillaryError)?;
    with_control(size, |buf| {
        let mut ancillary = SocketAncillary::new(buf);
        ancillary.add_rights(fds.iter().map(|f| f.as_fd().as_raw_fd()))?;
        cmsg::sendmsg_vectored(fd, &iov, ancillary.buffer, ancillary.length, flags)
    })
}

/// Receive up to `N` descriptors, closing any others.
pub(crate) fn recv_into<const N: usize>(
    fd: BorrowedFd<'_>,
    data_buf: &mut [u8],
) -> io::Result<(usize, Vec<OwnedFd>)> {
    let (bytes_read, mut fds) = recv(fd, data_buf, N)?;
    fds.truncate(N);
    Ok((bytes_read, fds))
}

/// Receive exactly `N` descriptors. `can_close` says whether an empty receive
/// means the peer closed. On a datagram socket it never does.
pub(crate) fn recv_array<const N: usize>(
    fd: BorrowedFd<'_>,
    data_buf: &mut [u8],
    can_close: bool,
) -> io::Result<(usize, [OwnedFd; N])> {
    let (bytes_read, fds) = recv(fd, data_buf, N)?;
    if can_close && N > 0 && bytes_read == 0 && fds.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "peer closed the connection",
        ));
    }
    // On a mismatch the `Vec` comes back in the error and closes the whole batch.
    let fds = fds.try_into().map_err(|fds: Vec<OwnedFd>| {
        invalid_data(format!(
            "expected exactly {N} file descriptors, received {}",
            fds.len()
        ))
    })?;
    Ok((bytes_read, fds))
}

fn invalid_data(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

/// One `recvmsg`, returning every descriptor that arrived, which can be more
/// than `wanted`. Truncation is an error and closes them all.
fn recv(
    fd: BorrowedFd<'_>,
    data_buf: &mut [u8],
    wanted: usize,
) -> io::Result<(usize, Vec<OwnedFd>)> {
    let size = SocketAncillary::buffer_size_for_rights(platform::recv_budget(wanted));
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let size = size + SocketAncillary::buffer_size_for_credentials();

    let mut iov = [io::IoSliceMut::new(data_buf)];
    let (result, fds) = with_control(size, |buf| cmsg::recv_fds(fd, &mut iov, buf))?;
    if result.ancillary_truncated {
        return Err(invalid_data(
            "ancillary data truncated; discard the incomplete message",
        ));
    }
    // Real streams never set MSG_TRUNC; datagram and seqpacket sockets do,
    // including a seqpacket fd wrapped as `UnixStream`.
    if result.data_truncated {
        return Err(invalid_data(
            "message payload truncated before it fit the receive buffer",
        ));
    }
    Ok((result.bytes_read, fds))
}

/// Descriptor passing on [`UnixStream`].
///
/// Streams have no message boundaries: a receive can return part of one send, or
/// data from several. This trait is sealed, so only this crate implements it.
pub trait UnixStreamExt: sealed::Sealed {
    /// Send all of `data`, with `fds` attached to the first bytes.
    ///
    /// This is the one to use on a stream. You keep your descriptors. With descriptors,
    /// `data` needs at least one byte.
    ///
    /// On an error, see [`SendAllError`] before you retry: the peer may already have
    /// the descriptors.
    ///
    /// This can make several sends, so concurrent calls on one socket can mix their
    /// bytes. Hold a lock around the whole call if threads or tasks share it.
    fn send_fds_all(&self, data: &[u8], fds: &[impl AsFd]) -> Result<(), SendAllError>;

    /// Make one `sendmsg` call and return how many bytes it accepted.
    ///
    /// It can accept only part of `data` and still deliver every descriptor, so send
    /// the rest without them. [`send_fds_all`](Self::send_fds_all) does that for you.
    fn send_fds(&self, data: &[u8], fds: &[impl AsFd]) -> io::Result<usize>;

    /// Receive exactly `N` descriptors. Returns `(bytes_read, fds)`.
    ///
    /// ```no_run
    /// # use unix_ancillary::UnixStreamExt;
    /// # let (_tx, rx) = std::os::unix::net::UnixStream::pair()?;
    /// let mut buf = [0u8; 64];
    /// let (n, [file]) = rx.recv_fds_array(&mut buf)?;
    /// let file = std::fs::File::from(file);
    /// # std::io::Result::Ok(())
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
    fn recv_fds_array<const N: usize>(
        &self,
        data_buf: &mut [u8],
    ) -> io::Result<(usize, [OwnedFd; N])>;

    /// Receive up to `N` descriptors and close any others without an error, so ask
    /// for one more than you accept if you need to notice them. Returns
    /// `(bytes_read, fds)`.
    ///
    /// ```no_run
    /// # use unix_ancillary::UnixStreamExt;
    /// # fn main() -> std::io::Result<()> {
    /// # let (_tx, rx) = std::os::unix::net::UnixStream::pair()?;
    /// let mut buf = [0u8; 64];
    /// // Accept at most two, and notice a third.
    /// let (n, fds) = rx.recv_fds_into::<3>(&mut buf)?;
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
    fn recv_fds_into<const N: usize>(
        &self,
        data_buf: &mut [u8],
    ) -> io::Result<(usize, Vec<OwnedFd>)>;
}

impl UnixStreamExt for UnixStream {
    fn send_fds_all(&self, data: &[u8], fds: &[impl AsFd]) -> Result<(), SendAllError> {
        let mut progress = SendAll::new(data, fds)?;
        while !progress.is_done() {
            progress.advance(progress.send(self.as_fd()))?;
        }
        Ok(())
    }

    fn send_fds(&self, data: &[u8], fds: &[impl AsFd]) -> io::Result<usize> {
        check_stream_send(data, fds)?;
        send(self.as_fd(), data, fds)
    }

    fn recv_fds_array<const N: usize>(
        &self,
        data_buf: &mut [u8],
    ) -> io::Result<(usize, [OwnedFd; N])> {
        // With no room for bytes, reading none says nothing about the peer.
        let can_close = !data_buf.is_empty();
        recv_array(self.as_fd(), data_buf, can_close)
    }

    fn recv_fds_into<const N: usize>(
        &self,
        data_buf: &mut [u8],
    ) -> io::Result<(usize, Vec<OwnedFd>)> {
        recv_into::<N>(self.as_fd(), data_buf)
    }
}

/// Descriptor passing on a connected [`UnixDatagram`].
///
/// This trait is sealed, so only this crate implements it.
pub trait UnixDatagramExt: sealed::Sealed {
    /// Send `data` and `fds` as one datagram. You keep your descriptors.
    fn send_fds(&self, data: &[u8], fds: &[impl AsFd]) -> io::Result<usize>;

    /// Receive exactly `N` descriptors. Returns `(bytes_read, fds)`.
    ///
    /// ```no_run
    /// # use unix_ancillary::UnixDatagramExt;
    /// # let (_tx, rx) = std::os::unix::net::UnixDatagram::pair()?;
    /// let mut buf = [0u8; 64];
    /// let (n, [file]) = rx.recv_fds_array(&mut buf)?;
    /// let file = std::fs::File::from(file);
    /// # std::io::Result::Ok(())
    /// ```
    ///
    /// Any other number is `InvalidData`, and so is a payload that does not fit
    /// `data_buf`. An error closes every descriptor received.
    fn recv_fds_array<const N: usize>(
        &self,
        data_buf: &mut [u8],
    ) -> io::Result<(usize, [OwnedFd; N])>;

    /// Receive up to `N` descriptors and close any others without an error, so ask
    /// for one more than you accept if you need to notice them. Returns
    /// `(bytes_read, fds)`.
    ///
    /// ```no_run
    /// # use unix_ancillary::UnixDatagramExt;
    /// # fn main() -> std::io::Result<()> {
    /// # let (_tx, rx) = std::os::unix::net::UnixDatagram::pair()?;
    /// let mut buf = [0u8; 64];
    /// // Accept at most two, and notice a third.
    /// let (n, fds) = rx.recv_fds_into::<3>(&mut buf)?;
    /// if fds.len() > 2 {
    ///     return Err(std::io::ErrorKind::InvalidData.into());
    /// }
    /// # Ok(()) }
    /// ```
    ///
    /// A payload that does not fit `data_buf` is `InvalidData`.
    fn recv_fds_into<const N: usize>(
        &self,
        data_buf: &mut [u8],
    ) -> io::Result<(usize, Vec<OwnedFd>)>;
}

impl UnixDatagramExt for UnixDatagram {
    fn send_fds(&self, data: &[u8], fds: &[impl AsFd]) -> io::Result<usize> {
        send(self.as_fd(), data, fds)
    }

    fn recv_fds_array<const N: usize>(
        &self,
        data_buf: &mut [u8],
    ) -> io::Result<(usize, [OwnedFd; N])> {
        recv_array(self.as_fd(), data_buf, false)
    }

    fn recv_fds_into<const N: usize>(
        &self,
        data_buf: &mut [u8],
    ) -> io::Result<(usize, Vec<OwnedFd>)> {
        recv_into::<N>(self.as_fd(), data_buf)
    }
}
