//! `recv_fds_array`: exact counts, end of stream, and closing on error.

use std::io::{ErrorKind, Read};
use std::os::unix::net::{UnixDatagram, UnixStream};
use unix_ancillary::{UnixDatagramExt, UnixStreamExt};

/// End of stream arrives only once every copy of the other end has closed.
/// Nonblocking rather than a timeout: macOS rejects `setsockopt` once the peer
/// has closed.
fn assert_closed(mut peer: UnixStream) {
    peer.set_nonblocking(true).unwrap();
    assert_eq!(peer.read(&mut [0u8; 1]).unwrap(), 0);
}

#[test]
fn returns_the_descriptors_in_order() {
    let (tx, rx) = UnixStream::pair().unwrap();
    let (a, a_peer) = UnixStream::pair().unwrap();
    let (b, b_peer) = UnixStream::pair().unwrap();
    tx.send_fds_all(b"hi", &[&a, &b]).unwrap();
    drop((a, b));

    let mut buf = [0u8; 8];
    let (n, [first, second]) = rx.recv_fds_array(&mut buf).unwrap();
    assert_eq!(&buf[..n], b"hi");
    drop(first);
    assert_closed(a_peer);
    drop(second);
    assert_closed(b_peer);
}

#[test]
fn wrong_count_is_invalid_data_and_closes_everything() {
    let (tx, rx) = UnixStream::pair().unwrap();
    let (fd, peer) = UnixStream::pair().unwrap();
    let mut buf = [0u8; 1];

    tx.send_fds_all(b"x", &[&fd, &fd]).unwrap();
    let extra = rx.recv_fds_array::<1>(&mut buf).unwrap_err();
    assert_eq!(extra.kind(), ErrorKind::InvalidData);
    assert!(extra.to_string().contains("exactly 1"), "{extra}");
    assert!(extra.to_string().contains("received 2"), "{extra}");

    tx.send_fds_all(b"x", &[&fd]).unwrap();
    let missing = rx.recv_fds_array::<2>(&mut buf).unwrap_err();
    assert_eq!(missing.kind(), ErrorKind::InvalidData);

    drop(fd);
    assert_closed(peer);
}

#[test]
fn closed_stream_is_unexpected_eof() {
    let (tx, rx) = UnixStream::pair().unwrap();
    drop(tx);
    let mut buf = [0u8; 1];
    let err = rx.recv_fds_array::<1>(&mut buf).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::UnexpectedEof);
    let (n, []) = rx.recv_fds_array(&mut buf).unwrap();
    assert_eq!(n, 0);
}

#[test]
fn empty_datagram_is_a_message_not_a_close() {
    let (tx, rx) = UnixDatagram::pair().unwrap();
    let mut buf = [0u8; 1];
    tx.send(b"").unwrap();
    let err = rx.recv_fds_array::<1>(&mut buf).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::InvalidData);

    tx.send_fds(b"", &[&rx]).unwrap();
    let (n, [_fd]) = rx.recv_fds_array(&mut buf).unwrap();
    assert_eq!(n, 0);
}

#[cfg(feature = "tokio")]
#[tokio::test]
async fn async_forms_match() {
    use unix_ancillary::{AsyncUnixDatagramExt, AsyncUnixStreamExt};
    let file = tempfile::tempfile().unwrap();
    let mut buf = [0u8; 1];

    let (tx, rx) = tokio::net::UnixStream::pair().unwrap();
    AsyncUnixStreamExt::send_fds_all(&tx, b"x", &[&file])
        .await
        .unwrap();
    let (n, [_fd]) = AsyncUnixStreamExt::recv_fds_array(&rx, &mut buf)
        .await
        .unwrap();
    assert_eq!(n, 1);
    AsyncUnixStreamExt::send_fds_all(&tx, b"x", &[&file, &file])
        .await
        .unwrap();
    let err = AsyncUnixStreamExt::recv_fds_array::<1>(&rx, &mut buf)
        .await
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::InvalidData);
    drop(tx);
    let err = AsyncUnixStreamExt::recv_fds_array::<1>(&rx, &mut buf)
        .await
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::UnexpectedEof);

    let (tx, rx) = tokio::net::UnixDatagram::pair().unwrap();
    AsyncUnixDatagramExt::send_fds(&tx, b"x", &[&file])
        .await
        .unwrap();
    let (n, [_fd]) = AsyncUnixDatagramExt::recv_fds_array(&rx, &mut buf)
        .await
        .unwrap();
    assert_eq!(n, 1);
}

#[cfg(target_os = "linux")]
fn seqpacket_pair() -> (std::os::fd::OwnedFd, std::os::fd::OwnedFd) {
    use std::os::fd::{FromRawFd, OwnedFd};
    let mut raw = [0; 2];
    let kind = libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC;
    // SAFETY: raw has room for the two descriptors socketpair writes.
    let rc = unsafe { libc::socketpair(libc::AF_UNIX, kind, 0, raw.as_mut_ptr()) };
    assert_eq!(rc, 0);
    // SAFETY: socketpair just returned these and nothing else owns them.
    unsafe { (OwnedFd::from_raw_fd(raw[0]), OwnedFd::from_raw_fd(raw[1])) }
}

#[cfg(target_os = "linux")]
#[test]
fn seqpacket_close_is_unexpected_eof() {
    use unix_ancillary::seqpacket;
    let (tx, rx) = seqpacket_pair();

    let mut buf = [0u8; 1];
    seqpacket::send_fds(&tx, b"x", &[&tx]).unwrap();
    let (n, [copy]) = seqpacket::recv_fds_array(&rx, &mut buf).unwrap();
    assert_eq!(n, 1);
    drop((tx, copy));
    // Unlike a stream, an empty buffer is a normal way to receive here.
    for buf in [&mut buf[..], &mut []] {
        let err = seqpacket::recv_fds_array::<1>(&rx, buf).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::UnexpectedEof);
    }
}

/// The closed-peer rows of the error table in the crate docs.
#[cfg(target_os = "linux")]
#[test]
fn closed_peer_errors_match_the_docs() {
    use std::io::Write;
    use unix_ancillary::seqpacket;
    let mut buf = [0u8; 1];

    let (peer, sock) = UnixStream::pair().unwrap();
    (&sock).write_all(b"never read").unwrap();
    drop(peer);
    for expected in [ErrorKind::ConnectionReset, ErrorKind::UnexpectedEof] {
        let err = sock.recv_fds_array::<1>(&mut buf).unwrap_err();
        assert_eq!(err.kind(), expected);
    }
    let err = sock.send_fds(b"x", &[&sock]).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::BrokenPipe);

    let (peer, sock) = seqpacket_pair();
    seqpacket::send_fds(&sock, b"never read", &[&sock]).unwrap();
    drop(peer);
    for expected in [ErrorKind::ConnectionReset, ErrorKind::BrokenPipe] {
        let err = seqpacket::send_fds(&sock, b"x", &[&sock]).unwrap_err();
        assert_eq!(err.kind(), expected);
    }

    // Seqpacket reports the reset before a message that is still queued.
    let (peer, sock) = seqpacket_pair();
    seqpacket::send_fds(&sock, b"never read", &[&sock]).unwrap();
    seqpacket::send_fds(&peer, b"r", &[&sock]).unwrap();
    drop(peer);
    let err = seqpacket::recv_fds_array::<1>(&sock, &mut buf).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::ConnectionReset);
    let (n, [_fd]) = seqpacket::recv_fds_array(&sock, &mut buf).unwrap();
    assert_eq!((n, &buf), (1, b"r"));

    let (peer, sock) = UnixDatagram::pair().unwrap();
    sock.set_nonblocking(true).unwrap();
    drop(peer);
    let err = sock.recv_fds_array::<1>(&mut buf).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::WouldBlock);
    for expected in [ErrorKind::ConnectionRefused, ErrorKind::NotConnected] {
        let err = sock.send_fds(b"x", &[&sock]).unwrap_err();
        assert_eq!(err.kind(), expected);
    }
}

/// FreeBSD's datagram errors, from "Platform differences" in the crate docs.
#[cfg(target_os = "freebsd")]
#[test]
fn freebsd_datagram_errors_match_the_docs() {
    let (peer, sock) = UnixDatagram::pair().unwrap();
    sock.set_nonblocking(true).unwrap();
    drop(peer);
    let err = sock.recv_fds_array::<1>(&mut [0u8; 1]).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::ConnectionReset);
    let err = sock.send_fds(b"x", &[&sock]).unwrap_err();
    assert_eq!(err.raw_os_error(), Some(libc::EDESTADDRREQ));
}
