//! Peer credentials carried as `SCM_CREDENTIALS` control messages.
//!
//! Linux and Android only. These are ancillary data: the kernel puts them in
//! the same cmsg buffer as `SCM_RIGHTS`, so one `recvmsg` returns descriptors
//! and credentials together.
//!
//! BSD `SCM_CREDS` is deliberately absent. It is sent implicitly rather than
//! attached, and modelling it as the same variant would describe semantics
//! that platform does not have.

use std::io;
use std::mem;
use std::os::fd::{AsFd, AsRawFd};

/// Credentials of the process that sent a message. Linux and Android only.
///
/// To learn who is on the other end of a connection, you probably want the
/// `SO_PEERCRED` socket option instead, which tokio has as `UnixStream::peer_cred`.
/// It answers once for the whole connection, and on a socketpair it names the process
/// that created the pair. Use these when each message needs its own sender, such as
/// on a socket that several processes write to.
///
/// The kernel validates these on send. An unprivileged sender may only claim
/// its own pid and its real, effective or saved uid and gid; anything else
/// needs `CAP_SYS_ADMIN` for the pid or `CAP_SETUID` / `CAP_SETGID` for the
/// ids. So a received value is trustworthy in a way the payload is not, as long
/// as `SO_PASSCRED` was on when the peer sent the message (see [`set_passcred`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScmCredentials {
    pid: libc::pid_t,
    uid: libc::uid_t,
    gid: libc::gid_t,
}

impl ScmCredentials {
    /// The values this process may always send without privileges.
    ///
    /// Reads the process id and the real user and group ids (`getpid`,
    /// `getuid`, `getgid`). Linux attaches the same real ids by itself under
    /// `SO_PASSCRED`. In a setuid or setgid process, use [`new`](Self::new) to
    /// claim the effective ids instead.
    ///
    /// Use this unless you specifically need to claim something else. The
    /// kernel checks the values on send: an unprivileged process may only
    /// claim its own pid, and a uid and gid that are its real, effective or
    /// saved ones. Anything else needs `CAP_SYS_ADMIN` for the pid, or
    /// `CAP_SETUID` and `CAP_SETGID` for the ids.
    ///
    /// A rejected claim fails the whole `sendmsg` with `EPERM`, surfacing as
    /// [`io::ErrorKind::PermissionDenied`](std::io::ErrorKind::PermissionDenied)
    /// on the send call rather than as an error from [`new`](Self::new). If a
    /// send starts failing with `PermissionDenied` after you switched away
    /// from this constructor, that is why.
    pub fn for_this_process() -> Self {
        // SAFETY: these three calls cannot fail and touch no memory.
        unsafe {
            ScmCredentials {
                pid: libc::getpid(),
                uid: libc::getuid(),
                gid: libc::getgid(),
            }
        }
    }

    /// Claim specific values.
    ///
    /// Nothing is validated here. The kernel checks on send and fails the
    /// whole `sendmsg` with `EPERM`, seen as
    /// [`io::ErrorKind::PermissionDenied`](std::io::ErrorKind::PermissionDenied),
    /// if this process may not make the claim. See
    /// [`for_this_process`](Self::for_this_process) for what is always allowed.
    pub fn new(pid: libc::pid_t, uid: libc::uid_t, gid: libc::gid_t) -> Self {
        ScmCredentials { pid, uid, gid }
    }

    /// Process id of the sender.
    ///
    /// Zero when the sender is in a pid namespace the receiver cannot
    /// translate. Pids are recycled, so use this for logs rather than for
    /// authorization.
    pub fn pid(&self) -> libc::pid_t {
        self.pid
    }

    /// User id of the sender.
    pub fn uid(&self) -> libc::uid_t {
        self.uid
    }

    /// Group id of the sender.
    pub fn gid(&self) -> libc::gid_t {
        self.gid
    }

    pub(crate) fn from_ucred(c: libc::ucred) -> Self {
        ScmCredentials {
            pid: c.pid,
            uid: c.uid,
            gid: c.gid,
        }
    }

    pub(crate) fn to_ucred(self) -> libc::ucred {
        libc::ucred {
            pid: self.pid,
            uid: self.uid,
            gid: self.gid,
        }
    }

    pub(crate) const SIZE: usize = mem::size_of::<libc::ucred>();
}

/// Turn `SO_PASSCRED` on or off for a socket. Linux and Android only.
///
/// This gives you the sender of each message. To identify the peer once per
/// connection, use `SO_PEERCRED` instead, see [`ScmCredentials`].
///
/// A free function rather than an extension-trait method on purpose. std has an
/// unstable inherent `UnixStream::set_passcred`, and a trait method of the same
/// name collides with it: today that is an `unstable_name_collisions` warning,
/// and if std stabilizes it the inherent method silently wins. Taking `AsFd`
/// also means this works on a tokio socket or a bare `OwnedFd`, which a method
/// on the std types would not.
///
/// Credentials only arrive on a socket that has this set, and it must be set
/// before the peer sends. A message queued earlier reports pid 0 and the overflow
/// uid and gid, which look like real values, so enable this before the peer can
/// connect or before handing it the socket. Once on, the kernel attaches the
/// sender's credentials to every message whether or not the sender asked, so
/// this is usually all a receiver needs. A closed peer has none.
///
/// Don't change this while another thread or process may be receiving on the socket.
/// Linux can then report pid 0 and uid 0 for a message from any user, so don't trust
/// the uid when the pid is 0.
///
/// ```
/// use std::io::IoSliceMut;
/// use std::os::fd::AsFd;
/// use std::os::unix::net::UnixStream;
/// use unix_ancillary::{
///     cmsg_recvmsg, set_passcred, AncillaryData, SocketAncillary, UnixStreamExt,
/// };
///
/// # fn main() -> std::io::Result<()> {
/// let (tx, rx) = UnixStream::pair()?;
/// set_passcred(&rx, true)?;
/// tx.send_fds_all(b"hi", &[&tx])?;
///
/// let (mut buf, mut storage) = ([0u8; 16], [0u8; 128]);
/// let mut ancillary = SocketAncillary::new(&mut storage);
/// let result = cmsg_recvmsg(rx.as_fd(), &mut [IoSliceMut::new(&mut buf)], &mut ancillary)?;
/// assert!(!result.truncated);
/// for message in ancillary.messages() {
///     match message {
///         AncillaryData::Credentials(sender) => assert_eq!(sender.pid() as u32, std::process::id()),
///         AncillaryData::ScmRights(fds) => assert_eq!(fds.count(), 1),
///         _ => {}
///     }
/// }
/// # Ok(())
/// # }
/// ```
pub fn set_passcred<T: AsFd>(sock: &T, on: bool) -> io::Result<()> {
    let value: libc::c_int = i32::from(on);
    // SAFETY: passing a correctly sized int for a documented boolean option.
    let rc = unsafe {
        libc::setsockopt(
            sock.as_fd().as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PASSCRED,
            (&value as *const libc::c_int).cast(),
            mem::size_of::<libc::c_int>() as libc::socklen_t,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Whether `SO_PASSCRED` is on. Linux and Android only.
pub fn passcred<T: AsFd>(sock: &T) -> io::Result<bool> {
    let mut value: libc::c_int = 0;
    let mut len = mem::size_of::<libc::c_int>() as libc::socklen_t;
    // SAFETY: buffer and length match the option's documented size.
    let rc = unsafe {
        libc::getsockopt(
            sock.as_fd().as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PASSCRED,
            (&mut value as *mut libc::c_int).cast(),
            &mut len,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(value != 0)
}
