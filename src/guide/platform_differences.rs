//! What changes outside Linux.
//!
//! The error table on the [crate page](crate) shows Linux.
//!
//! - **Closed peers.** On FreeBSD, a stream or seqpacket peer that closed with your
//!   data unread looks like an ordinary close. On a datagram socket, the next send
//!   or receive returns `ConnectionReset`, and later sends fail with `EDESTADDRREQ`.
//! - **Failed sends.** On macOS and the BSDs, a send that fails because the peer
//!   closed can report 0 bytes after delivering some, see [`SendAllError`](crate::SendAllError).
//! - **Full sockets on FreeBSD.** A send that finds the socket nearly full can in rare
//!   cases deliver the descriptors and still return `WouldBlock`. Retrying sends them
//!   again, and the tokio methods retry for you, so the peer may get duplicates.
//! - **Seqpacket on FreeBSD** splits long payloads instead of failing, and a
//!   non-blocking send can stop short, see [`seqpacket`](crate::seqpacket).
//! - **Descriptors per receive.** There is room for 253 plus credentials on Linux
//!   and Android, 254 on macOS, and between 253 and 1000 elsewhere, depending on
//!   `N`.
//! - **Open-file limit.** On Linux, reaching your process's limit during a receive
//!   shows up as truncated descriptors.
//! - **Unreceived descriptors.** Linux limits how many you can have sent but not yet
//!   received, based on your open-file limit. Past it, sends fail with
//!   `ETOOMANYREFS`, which has no [`std::io::ErrorKind`] of its own.
//! - **Truncation on macOS** can install descriptors that the kernel doesn't
//!   report, and no library can close those.
//! - **`SIGPIPE`.** Sends don't raise it on Linux, Android, Apple, BSD, illumos or
//!   Solaris. On other systems, ignore the signal yourself.
//!
//! # Fork race on macOS and Solaris
//!
//! These systems, and illumos before 2024, cannot set close-on-exec as part of the receive, so this crate sets it
//! straight afterwards. A `fork` and `exec` on another thread in between can
//! inherit the descriptor. If that matters, hold one lock around both.
