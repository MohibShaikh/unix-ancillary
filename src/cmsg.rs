use std::io;
use std::mem;
use std::os::unix::io::{AsRawFd, BorrowedFd, OwnedFd};

use crate::ancillary::{take_received, ReceivedMessage};
use crate::platform;

pub(crate) struct RecvMsgResult {
    pub bytes_read: usize,
    pub ancillary_len: usize,
    pub ancillary_truncated: bool,
    pub data_truncated: bool,
}

/// Send data and ancillary control messages over a Unix socket.
pub(crate) fn sendmsg_vectored(
    fd: BorrowedFd<'_>,
    iov: &[io::IoSlice<'_>],
    ancillary_buf: &[u8],
    ancillary_len: usize,
    extra_flags: libc::c_int,
) -> io::Result<usize> {
    // `mem::zeroed::<msghdr>()` is sound on every libc target: every field is
    // either explicitly initialised below or unused for `sendmsg` (msg_name*,
    // msg_flags), and any padding bytes are inert.
    let mut msg: libc::msghdr = unsafe { mem::zeroed() };
    msg.msg_iov = iov.as_ptr() as *mut libc::iovec;
    msg.msg_iovlen = iov.len() as _;

    if ancillary_len > 0 {
        msg.msg_control = ancillary_buf.as_ptr() as *mut libc::c_void;
        #[allow(clippy::useless_conversion)]
        {
            msg.msg_controllen = ancillary_len.try_into().map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidInput, "ancillary length overflow")
            })?;
        }
    }

    // SAFETY: msghdr fully populated; iov and ancillary_buf borrowed for the
    // syscall duration; fd is a valid descriptor.
    platform::prepare_send(fd.as_raw_fd())?;
    loop {
        // SAFETY: same justification as above; SEND_FLAGS is defined by
        // platform.rs for every target.
        let ret =
            unsafe { libc::sendmsg(fd.as_raw_fd(), &msg, platform::SEND_FLAGS | extra_flags) };
        if ret >= 0 {
            return Ok(ret as usize);
        }
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
}

/// Receive into caller storage, leaving descriptors unowned in `ancillary_buf`.
/// The caller must take ownership before doing anything fallible.
pub(crate) fn recvmsg_raw(
    fd: BorrowedFd<'_>,
    iov: &mut [io::IoSliceMut<'_>],
    ancillary_buf: &mut [u8],
    extra_flags: libc::c_int,
) -> io::Result<RecvMsgResult> {
    // SAFETY: same justification as sendmsg_vectored.
    let mut msg: libc::msghdr = unsafe { mem::zeroed() };
    msg.msg_iov = iov.as_mut_ptr() as *mut libc::iovec;
    msg.msg_iovlen = iov.len() as _;
    msg.msg_control = ancillary_buf.as_mut_ptr() as *mut libc::c_void;
    #[allow(clippy::useless_conversion)]
    {
        msg.msg_controllen = ancillary_buf.len().try_into().map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "ancillary buffer length overflow",
            )
        })?;
    }

    // SAFETY: msghdr fully populated; ancillary_buf borrowed mutably for the
    // syscall duration; fd is a valid descriptor.
    let ret = loop {
        let ret =
            unsafe { libc::recvmsg(fd.as_raw_fd(), &mut msg, platform::RECV_FLAGS | extra_flags) };
        if ret >= 0 {
            break ret;
        }
        let err = io::Error::last_os_error();
        // Retry interrupted syscalls, but surface `WouldBlock` unchanged so
        // readiness adapters can retry when the socket becomes ready.
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err);
        }
    };

    #[allow(clippy::unnecessary_cast)]
    let ancillary_len = (msg.msg_controllen as usize).min(ancillary_buf.len());
    Ok(RecvMsgResult {
        bytes_read: ret as usize,
        ancillary_len,
        ancillary_truncated: (msg.msg_flags & libc::MSG_CTRUNC) != 0,
        data_truncated: (msg.msg_flags & libc::MSG_TRUNC) != 0,
    })
}

/// Receive and own every delivered descriptor as one flat list.
///
/// Where the kernel lacks `MSG_CMSG_CLOEXEC`, sets `FD_CLOEXEC` before
/// returning. If that fails for any fd, every received fd is closed.
pub(crate) fn recv_fds(
    fd: BorrowedFd<'_>,
    iov: &mut [io::IoSliceMut<'_>],
    ancillary_buf: &mut [u8],
) -> io::Result<(RecvMsgResult, Vec<OwnedFd>)> {
    let result = recvmsg_raw(fd, iov, ancillary_buf, 0)?;
    // SAFETY: this is fresh, kernel-produced recvmsg output, consumed once.
    // Establish ownership before fallible CLOEXEC processing so an error drops
    // every delivered descriptor, including those not yet processed.
    let fds = unsafe { flatten_fds(&ancillary_buf[..result.ancillary_len]) };
    platform::cloexec_received(&fds)?;
    Ok((result, fds))
}

/// All descriptors in arrival order, reusing the first message's storage.
///
/// # Safety
/// Same fresh-recv contract as [`take_received`].
pub(crate) unsafe fn flatten_fds(buffer: &[u8]) -> Vec<OwnedFd> {
    let mut fds = Vec::new();
    // SAFETY: the caller upholds the fresh-recv contract.
    unsafe {
        take_received(buffer, |message| match message {
            ReceivedMessage::Rights(more) if fds.is_empty() => fds = more,
            ReceivedMessage::Rights(more) => fds.extend(more),
            #[cfg(any(target_os = "linux", target_os = "android"))]
            ReceivedMessage::Credentials(_) => {}
        })
    };
    fds
}

/// Whether this is a `SOCK_STREAM` socket. If the kernel won't say, assume so,
/// because the caller then drops credentials rather than trusting them.
pub(crate) fn is_stream(fd: BorrowedFd<'_>) -> bool {
    let mut kind: libc::c_int = libc::SOCK_STREAM;
    let mut len = mem::size_of::<libc::c_int>() as libc::socklen_t;
    // SAFETY: the buffer and length match the option's documented size.
    unsafe {
        libc::getsockopt(
            fd.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_TYPE,
            (&mut kind as *mut libc::c_int).cast(),
            &mut len,
        )
    };
    kind == libc::SOCK_STREAM
}
