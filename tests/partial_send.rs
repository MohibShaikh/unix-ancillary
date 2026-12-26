//! A blocking `send_fds_all` whose first `sendmsg` really does stop short. The
//! send timeout makes the kernel return the bytes accepted so far while the
//! reader is still asleep, so the completion loop has to run.
#![cfg(any(target_os = "linux", target_os = "freebsd"))]

use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::time::Duration;
use unix_ancillary::{UnixStreamExt, NO_FDS};

#[test]
fn completion_loop_finishes_the_payload_with_one_descriptor() {
    let (tx, mut rx) = UnixStream::pair().unwrap();
    tx.set_write_timeout(Some(Duration::from_millis(200)))
        .unwrap();
    let sndbuf: libc::c_int = 2048;
    // SAFETY: live socket, correct option length for SO_SNDBUF.
    let rc = unsafe {
        libc::setsockopt(
            tx.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_SNDBUF,
            (&sndbuf as *const libc::c_int).cast(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        )
    };
    assert_eq!(rc, 0);

    let file = tempfile::tempfile().unwrap();
    let payload = vec![b'x'; 256 * 1024];
    let expected = payload.len();
    let sender = std::thread::spawn(move || tx.send_fds_all(&payload, &[&file]));

    // Stay asleep past the first timeout, and wake before a second one.
    std::thread::sleep(Duration::from_millis(300));

    let mut buffer = [0u8; 4096];
    let (mut total, fds) = rx.recv_fds_into::<8>(&mut buffer).unwrap();
    assert_eq!(fds.len(), 1, "descriptor must ride the first send");
    let mut descriptors = fds.len();
    while total < expected {
        let (n, fds) = rx.recv_fds_into::<8>(&mut buffer).unwrap();
        assert_ne!(n, 0, "stream ended early");
        total += n;
        descriptors += fds.len();
    }
    sender.join().unwrap().unwrap();
    assert_eq!(descriptors, 1, "descriptors were retransmitted");
    assert_eq!(total, expected);
    let mut rest = [0u8; 1];
    rx.set_nonblocking(true).unwrap();
    match rx.read(&mut rest) {
        Ok(0) => {}
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
        other => panic!("unexpected trailing data: {other:?}"),
    }
}

/// Fill a socket nobody reads, then resume from what the error reports. The peer
/// must end up with the exact payload and one descriptor.
#[test]
fn error_says_where_to_resume() {
    let (tx, mut rx) = UnixStream::pair().unwrap();
    tx.set_nonblocking(true).unwrap();
    let file = tempfile::tempfile().unwrap();
    let payload: Vec<u8> = (0..4 << 20).map(|i| (i % 251) as u8).collect();

    let err = tx.send_fds_all(&payload, &[&file]).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::WouldBlock);
    let sent = err.bytes_sent();
    assert!(sent > 0 && sent < payload.len());
    assert!(err
        .to_string()
        .starts_with(&format!("send failed after {sent} bytes: ")));
    let source = std::error::Error::source(&err).unwrap();
    let source: &std::io::Error = source.downcast_ref().unwrap();
    assert_eq!(source.raw_os_error(), err.io_error().raw_os_error());

    // Nothing more fits, so this attempt sends nothing and says so.
    let err = tx.send_fds_all(&payload, &[&file]).unwrap_err();
    assert_eq!(err.bytes_sent(), 0);
    let err = std::io::Error::from(err);
    assert_eq!(err.raw_os_error(), Some(libc::EAGAIN));

    // Resume as the `SendAllError` docs say, still without blocking.
    let expected = payload.clone();
    let sender = std::thread::spawn(move || {
        let mut sent = sent;
        while let Err(err) = tx.send_fds_all(&payload[sent..], NO_FDS) {
            assert_eq!(err.kind(), std::io::ErrorKind::WouldBlock);
            sent += err.bytes_sent();
            std::thread::sleep(Duration::from_millis(1));
        }
    });
    let mut received = vec![0u8; 1];
    let (n, [_fd]) = rx.recv_fds_array(&mut received).unwrap();
    assert_eq!(n, 1);
    rx.read_to_end(&mut received).unwrap();
    sender.join().unwrap();
    assert!(received == expected, "payload differs after resuming");
}

#[test]
fn descriptors_without_bytes_are_rejected() {
    let (tx, _rx) = UnixStream::pair().unwrap();
    let err = tx.send_fds_all(b"", &[&tx]).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
    assert_eq!(err.bytes_sent(), 0);
    tx.send_fds_all(b"", NO_FDS).unwrap();
}
