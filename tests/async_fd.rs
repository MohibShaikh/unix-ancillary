//! Async (tokio) fd-passing tests. Compiled only with `--features tokio`.
#![cfg(feature = "tokio")]

use std::io::{Read, Seek, Write};

use tokio::io::AsyncReadExt;
use tokio::net::{UnixDatagram, UnixStream};
use unix_ancillary::{AsyncUnixDatagramExt, AsyncUnixStreamExt};

#[tokio::test]
async fn async_stream_send_recv_fd() {
    let (tx, rx) = UnixStream::pair().unwrap();

    let mut file = tempfile::tempfile().unwrap();
    file.write_all(b"async payload").unwrap();
    file.flush().unwrap();

    tx.send_fds(b"async", &[&file]).await.unwrap();

    let mut buf = [0u8; 16];
    let (n, [received]) = rx.recv_fds_array(&mut buf).await.unwrap();
    assert_eq!(&buf[..n], b"async");

    // The received fd points at the same file — read it back through it.
    let mut received = std::fs::File::from(received);
    received.seek(std::io::SeekFrom::Start(0)).unwrap();
    let mut contents = String::new();
    received.read_to_string(&mut contents).unwrap();
    assert_eq!(contents, "async payload");
}

#[tokio::test]
async fn async_stream_surplus_fds_capped() {
    let (tx, rx) = UnixStream::pair().unwrap();
    let f1 = tempfile::tempfile().unwrap();
    let f2 = tempfile::tempfile().unwrap();
    let f3 = tempfile::tempfile().unwrap();

    tx.send_fds(b"three", &[&f1, &f2, &f3]).await.unwrap();

    // Ask for one; surplus two are wrapped in OwnedFd and dropped/closed.
    let mut buf = [0u8; 16];
    let (n, fds) = rx.recv_fds_into::<1>(&mut buf).await.unwrap();
    assert_eq!(fds.len(), 1);
    assert_eq!(&buf[..n], b"three");
}

#[tokio::test]
async fn async_datagram_send_recv_fd() {
    let (a, b) = UnixDatagram::pair().unwrap();

    let file = tempfile::tempfile().unwrap();
    a.send_fds(b"dgram", &[&file]).await.unwrap();

    let mut buf = [0u8; 16];
    let (n, [_fd]) = b.recv_fds_array(&mut buf).await.unwrap();
    assert_eq!(&buf[..n], b"dgram");
}

#[tokio::test]
async fn async_stream_rejects_fds_without_payload_byte() {
    let (tx, _rx) = UnixStream::pair().unwrap();
    let file = tempfile::tempfile().unwrap();

    let err = tx.send_fds(b"", &[&file]).await.unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
}

#[tokio::test]
async fn async_send_fds_all_transfers_payload_and_descriptor() {
    let (tx, mut rx) = UnixStream::pair().unwrap();
    let file = tempfile::tempfile().unwrap();
    let expected = vec![b'x'; 128 * 1024];
    let payload = expected.clone();

    let sender = tokio::spawn(async move {
        tx.send_fds_all(&payload, &[&file]).await.unwrap();
    });

    let mut buf = [0u8; 4096];
    let (n, [_fd]) = rx.recv_fds_array(&mut buf).await.unwrap();
    let mut received = buf[..n].to_vec();
    while received.len() < expected.len() {
        let mut buf = [0u8; 8192];
        let n = rx.read(&mut buf).await.unwrap();
        assert_ne!(n, 0);
        received.extend_from_slice(&buf[..n]);
    }

    sender.await.unwrap();
    assert_eq!(received, expected);
}

/// See the blocking `shrink_sndbuf`: forces the first `sendmsg` to be short so
/// the completion loop in `send_fds_all` actually runs.
fn shrink_sndbuf(s: &UnixStream) {
    use std::os::unix::io::AsRawFd;
    let v: libc::c_int = 2048;
    // SAFETY: live socket, correct option length for SO_SNDBUF.
    let ret = unsafe {
        libc::setsockopt(
            s.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_SNDBUF,
            (&v as *const libc::c_int).cast(),
            std::mem::size_of_val(&v) as libc::socklen_t,
        )
    };
    assert_eq!(ret, 0, "setsockopt(SO_SNDBUF) failed");
}

#[tokio::test]
async fn async_partial_first_send_delivers_exactly_one_descriptor() {
    const SIZE: usize = 128 * 1024;

    let (tx, rx) = UnixStream::pair().unwrap();
    shrink_sndbuf(&tx);
    let file = tempfile::tempfile().unwrap();
    let payload = vec![b'x'; SIZE];

    let sender = tokio::spawn(async move {
        tx.send_fds_all(&payload, &[&file]).await.unwrap();
    });

    // recvmsg on every read: a retransmitted descriptor delivered to a plain
    // read() would be closed by the kernel and go unnoticed.
    let (mut seen_fds, mut total) = (0, 0);
    while total < SIZE {
        let mut buf = [0u8; 8192];
        let (n, extra) = rx.recv_fds_into::<8>(&mut buf).await.unwrap();
        assert_ne!(n, 0);
        seen_fds += extra.len();
        total += n;
    }
    sender.await.unwrap();

    assert_eq!(total, SIZE);
    assert_eq!(
        seen_fds, 1,
        "descriptor retransmitted across the partial send"
    );
}

#[tokio::test]
async fn async_datagram_payload_truncation_is_an_error() {
    let (tx, rx) = UnixDatagram::pair().unwrap();
    tx.send(b"payload-larger-than-buffer").await.unwrap();
    let mut small = [0u8; 4];

    let err = rx.recv_fds_into::<0>(&mut small).await.unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
}

/// The bad call must fail at once, even when the socket has no room to write.
#[tokio::test]
async fn descriptors_without_bytes_fail_on_a_full_socket() {
    let (tx, _rx) = UnixStream::pair().unwrap();
    // tokio assumes a new socket is not writable until it has checked once.
    tx.writable().await.unwrap();
    let mut filled = 0;
    while let Ok(n) = tx.try_write(&[0u8; 4096]) {
        filled += n;
    }
    assert!(filled > 0);
    let file = tempfile::tempfile().unwrap();
    let fds = [&file];
    let limit = std::time::Duration::from_secs(5);
    let one = tokio::time::timeout(limit, tx.send_fds(b"", &fds));
    assert_eq!(
        one.await.unwrap().unwrap_err().kind(),
        std::io::ErrorKind::InvalidInput
    );
    let all = tokio::time::timeout(limit, tx.send_fds_all(b"", &fds));
    assert_eq!(
        all.await.unwrap().unwrap_err().kind(),
        std::io::ErrorKind::InvalidInput
    );
}

/// Every async method must return a `Send` future so it can run on a
/// multi-threaded runtime via `tokio::spawn`.
#[allow(dead_code)]
fn async_futures_are_send(
    stream: &UnixStream,
    datagram: &UnixDatagram,
    seq: &tokio::io::unix::AsyncFd<std::os::fd::OwnedFd>,
    buf: &mut [u8],
    file: &std::fs::File,
) {
    fn send<T: Send>(_: T) {}
    use unix_ancillary::seqpacket::tokio as seqpacket;
    send(stream.send_fds(b"x", &[file]));
    send(stream.send_fds_all(b"x", &[file]));
    send(stream.recv_fds_array::<1>(buf));
    send(stream.recv_fds_into::<1>(buf));
    send(datagram.send_fds(b"x", &[file]));
    send(datagram.recv_fds_array::<1>(buf));
    send(datagram.recv_fds_into::<1>(buf));
    send(seqpacket::send_fds(seq, b"x", &[file]));
    send(seqpacket::recv_fds_array::<1>(seq, buf));
    send(seqpacket::recv_fds_into::<1>(seq, buf));
}
