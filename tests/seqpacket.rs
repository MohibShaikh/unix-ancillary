//! `AF_UNIX` `SOCK_SEQPACKET` descriptor passing. macOS has no such socket.
#![cfg(any(target_os = "linux", target_os = "freebsd"))]

use std::io::{Read, Seek, Write};
use std::os::fd::{FromRawFd, OwnedFd};
use unix_ancillary::{seqpacket, NO_FDS};

fn pair(extra_flags: libc::c_int) -> (OwnedFd, OwnedFd) {
    let mut fds = [0; 2];
    // SAFETY: fds has room for the two descriptors socketpair writes.
    let rc = unsafe {
        libc::socketpair(
            libc::AF_UNIX,
            libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC | extra_flags,
            0,
            fds.as_mut_ptr(),
        )
    };
    assert_eq!(rc, 0);
    // SAFETY: socketpair just returned these and nothing else owns them.
    unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) }
}

#[test]
fn messages_keep_their_boundaries_and_descriptors() {
    let (a, b) = pair(0);
    let mut first = tempfile::tempfile().unwrap();
    first.write_all(b"first").unwrap();
    let second = tempfile::tempfile().unwrap();

    seqpacket::send_fds(&a, b"one", &[&first]).unwrap();
    seqpacket::send_fds(&a, b"two", &[&second]).unwrap();

    let mut buf = [0u8; 16];
    let (n, mut fds) = seqpacket::recv_fds_into::<1>(&b, &mut buf).unwrap();
    assert_eq!(&buf[..n], b"one");
    let mut got = std::fs::File::from(fds.remove(0));
    got.rewind().unwrap();
    let mut text = String::new();
    got.read_to_string(&mut text).unwrap();
    assert_eq!(text, "first");

    let (n, [_fd]) = seqpacket::recv_fds_array(&b, &mut buf).unwrap();
    assert_eq!(&buf[..n], b"two");
}

#[test]
fn empty_payload_carries_descriptors() {
    let (a, b) = pair(0);
    let file = tempfile::tempfile().unwrap();
    assert_eq!(seqpacket::send_fds(&a, b"", &[&file]).unwrap(), 0);
    let (n, [_fd]) = seqpacket::recv_fds_array(&b, &mut []).unwrap();
    assert_eq!(n, 0);
}

#[test]
fn surplus_is_closed_and_oversized_payload_is_an_error() {
    let (a, b) = pair(0);
    let file = tempfile::tempfile().unwrap();
    seqpacket::send_fds(&a, b"x", &[&file, &file, &file]).unwrap();
    let (n, fds) = seqpacket::recv_fds_into::<1>(&b, &mut [0u8; 1]).unwrap();
    assert_eq!((n, fds.len()), (1, 1));

    seqpacket::send_fds(&a, b"too long", &[&file]).unwrap();
    let mut small = [0u8; 2];
    let result = seqpacket::recv_fds_into::<1>(&b, &mut small);
    if cfg!(target_os = "freebsd") {
        assert_eq!((result.unwrap().0, &small), (2, b"to"));
    } else {
        assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::InvalidData);
    }
}

/// Descriptors happen to keep FreeBSD's messages apart, so send none.
#[test]
fn messages_without_descriptors_stay_separate() {
    let (a, b) = pair(0);
    seqpacket::send_fds(&a, b"ab", NO_FDS).unwrap();
    seqpacket::send_fds(&a, b"cd", NO_FDS).unwrap();
    let mut buf = [0u8; 16];
    for expected in [b"ab", b"cd"] {
        let (n, fds) = seqpacket::recv_fds_into::<1>(&b, &mut buf).unwrap();
        assert_eq!((&buf[..n], fds.len()), (&expected[..], 0));
    }
}

/// A nearly full socket must not make messages join. Linux refuses the message
/// that doesn't fit; FreeBSD takes part of it, and the docs say how to finish.
#[test]
fn full_socket_keeps_messages_apart() {
    let (a, b) = pair(libc::SOCK_NONBLOCK);
    let message = [7u8; 1000];
    let mut whole = 0;
    let accepted = loop {
        match seqpacket::send_fds(&a, &message, NO_FDS) {
            Ok(1000) => whole += 1,
            Ok(n) => break n,
            Err(err) => {
                assert_eq!(err.kind(), std::io::ErrorKind::WouldBlock);
                break 0;
            }
        }
    };
    let mut buf = [0u8; 4096];
    for _ in 0..2 {
        let (n, _) = seqpacket::recv_fds_into::<0>(&b, &mut buf).unwrap();
        assert_eq!(n, 1000);
    }
    assert!(accepted == 0 || cfg!(target_os = "freebsd"), "short send");
    if accepted > 0 {
        let rest = &message[accepted..];
        assert_eq!(seqpacket::send_fds(&a, rest, NO_FDS).unwrap(), rest.len());
    }
    assert_eq!(seqpacket::send_fds(&a, b"next", NO_FDS).unwrap(), 4);
    // What is left: the other whole messages, any finished one, then "next".
    let mut left = 0;
    loop {
        let (n, _) = seqpacket::recv_fds_into::<0>(&b, &mut buf).unwrap();
        if n == 4 {
            assert_eq!(&buf[..n], b"next");
            break;
        }
        left += n;
    }
    let finished = if accepted > 0 { 1000 } else { 0 };
    assert_eq!(left, (whole - 2) * 1000 + finished);
}

#[test]
fn closed_peer_is_an_empty_result() {
    let (a, b) = pair(0);
    drop(a);
    let (n, fds) = seqpacket::recv_fds_into::<1>(&b, &mut [0u8; 1]).unwrap();
    assert_eq!((n, fds.len()), (0, 0));
}

#[cfg(feature = "tokio")]
// Newer Tokio replaces `AsyncFd::new` with `register`, which Rust 1.75 can't use.
#[allow(deprecated)]
#[tokio::test]
async fn async_forms_round_trip_after_waiting() {
    use tokio::io::unix::AsyncFd;

    let (a, b) = pair(libc::SOCK_NONBLOCK);
    let a = AsyncFd::new(a).unwrap();
    let b = AsyncFd::new(b).unwrap();
    let file = tempfile::tempfile().unwrap();

    let mut buf = [0u8; 16];
    let (received, sent) =
        tokio::join!(seqpacket::tokio::recv_fds_into::<1>(&b, &mut buf), async {
            seqpacket::tokio::send_fds(&a, b"hi", &[&file]).await
        },);
    assert_eq!(sent.unwrap(), 2);
    let (n, fds) = received.unwrap();
    assert_eq!((n, fds.len()), (2, 1));
    drop(fds);

    seqpacket::tokio::send_fds(&a, b"hi", &[&file])
        .await
        .unwrap();
    let (n, [_fd]) = seqpacket::tokio::recv_fds_array(&b, &mut buf)
        .await
        .unwrap();
    assert_eq!(n, 2);
}
