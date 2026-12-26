//! Messages with descriptors on a `SOCK_SEQPACKET` socket. It keeps message
//! boundaries like a datagram socket, and reports a closed peer like a stream.
//!
//! Run with: `cargo run --example seqpacket` (Linux only here).

#[cfg(target_os = "linux")]
fn main() -> std::io::Result<()> {
    use std::io::ErrorKind;
    use std::os::fd::{FromRawFd, OwnedFd};
    use unix_ancillary::seqpacket;

    // std has no seqpacket type, so make the pair with libc.
    let mut raw = [0; 2];
    let kind = libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC;
    // SAFETY: `raw` has room for the two descriptors socketpair writes.
    if unsafe { libc::socketpair(libc::AF_UNIX, kind, 0, raw.as_mut_ptr()) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: socketpair just returned these and nothing else owns them.
    let (tx, rx) = unsafe { (OwnedFd::from_raw_fd(raw[0]), OwnedFd::from_raw_fd(raw[1])) };

    let file = tempfile::tempfile()?;
    seqpacket::send_fds(&tx, b"one", &[&file])?;
    seqpacket::send_fds(&tx, b"two", &[&file, &file])?;
    drop(tx);

    // Each receive returns one whole message with its own descriptors.
    let mut buf = [0u8; 64];
    let (n, [_file]) = seqpacket::recv_fds_array(&rx, &mut buf)?;
    assert_eq!(&buf[..n], b"one");
    let (n, [_a, _b]) = seqpacket::recv_fds_array(&rx, &mut buf)?;
    assert_eq!(&buf[..n], b"two");

    let closed = seqpacket::recv_fds_array::<1>(&rx, &mut buf).unwrap_err();
    assert_eq!(closed.kind(), ErrorKind::UnexpectedEof);
    println!("two messages, three descriptors, then the peer closed");
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn main() {
    println!("this example runs on Linux only");
}
