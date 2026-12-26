//! The calls that known downstream projects make, so a change that would break
//! them fails here first.

use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use unix_ancillary::UnixStreamExt as _;

const MAX_FDS: usize = 2;

fn main() -> std::io::Result<()> {
    let (tx, rx) = UnixStream::pair()?;
    let (a, b) = UnixStream::pair()?;
    let mut buffer = [0u8; 64];

    // softnet: ask for one more than allowed to notice extras.
    tx.send_fds_all(b"frame\n", &[&a, &b])?;
    let (n, fds) = rx.recv_fds_into::<{ MAX_FDS + 1 }>(&mut buffer)?;
    assert_eq!((n, fds.len()), (6, 2));

    // peryx: borrowed descriptors and one marker byte.
    tx.send_fds(&[1], &[a.as_fd(), b.as_fd()])?;
    let (_, [_a, _b]) = rx.recv_fds_array(&mut buffer)?;

    // runner-systemd-nspawn, after moving from `recv_fds::<1>()`.
    tx.send_fds(b"hello", &[&a])?;
    let (n, [_fd]) = rx.recv_fds_array(&mut buffer)?;
    assert_eq!(&buffer[..n], b"hello");

    println!("downstream call shapes passed");
    Ok(())
}
