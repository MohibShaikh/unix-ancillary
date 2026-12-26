# unix-ancillary

Pass open files and sockets between processes over Unix sockets, on stable Rust.

[![Crates.io](https://img.shields.io/crates/v/unix-ancillary.svg)](https://crates.io/crates/unix-ancillary)
[![Documentation](https://docs.rs/unix-ancillary/badge.svg)](https://docs.rs/unix-ancillary)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](https://github.com/MohibShaikh/unix-ancillary/blob/main/LICENSE)

You send anything that is `AsFd` and receive `OwnedFd`, which closes on drop. To
send different types together, use `&[file.as_fd(), socket.as_fd()]` with
`std::os::fd::AsFd`.
It works on std sockets, on Tokio sockets with the `tokio` feature, and on
`SOCK_SEQPACKET` sockets. The only default dependency is `libc`.

```toml
[dependencies]
unix-ancillary = "0.7"
```

```rust
use std::os::unix::net::UnixStream;
use unix_ancillary::UnixStreamExt;

let (tx, rx) = UnixStream::pair().unwrap();
let file = std::fs::File::open("/dev/null").unwrap();
tx.send_fds_all(b"F", &[&file]).unwrap();

let mut buf = [0u8; 64];
let (n, [received]) = rx.recv_fds_array(&mut buf).unwrap();
assert_eq!(&buf[..n], b"F");
let received = std::fs::File::from(received);
```

With `features = ["tokio"]` it is the same on a `tokio::net::UnixStream`:

```rust,ignore
use unix_ancillary::AsyncUnixStreamExt;

tx.send_fds_all(b"F", &[&file]).await?;
let (n, [received]) = rx.recv_fds_array(&mut buf).await?;
```

The [examples](https://github.com/MohibShaikh/unix-ancillary/tree/main/examples)
include two real processes (`multiprocess`) and framed messages on a stream
(`framed`, `framed_tokio`).

## Which method

| You want to | Use |
|---|---|
| Send on a stream | `send_fds_all` |
| Send on a datagram or seqpacket socket | `send_fds` |
| Receive exactly the descriptors you name | `recv_fds_array` |
| Receive up to `N` descriptors, closing any extras | `recv_fds_into` |
| Use credentials, several buffers or your own control buffer | `cmsg_sendmsg`, `cmsg_recvmsg` |

## Before you ship

- **Streams have no message boundaries.** One receive can return part of a send,
  or data from several. Add framing as in the `framed`
  example, or use a datagram or seqpacket socket.
- **Don't send descriptors twice.** `send_fds_all` can fail after sending them. On
  `WouldBlock`, its error says how many bytes went. If that isn't 0, the
  descriptors went too, so send only the remaining bytes, with `NO_FDS`. If the
  peer closed or you cancelled the async version, assume it may have them.
- **Lock a shared stream.** `send_fds_all` can make several sends, so two threads
  using one socket can mix their bytes.
- **Expect disconnects.** When the peer closes a stream, `recv_fds_array` returns
  `UnexpectedEof`, or `ConnectionReset` if the peer left your data unread. A
  truncated message or a wrong count is `InvalidData`, and you should then drop
  the connection, because some of its bytes are gone. The
  [API docs](https://docs.rs/unix-ancillary) have a table for each socket type.
- **macOS, illumos and Solaris have a fork race.** The kernel can't set close-on-exec during the
  receive, so a `fork` and `exec` on another thread can inherit the descriptor.
  Hold one lock around both if that matters to you.
- **Check what you receive.** This crate doesn't authenticate the peer or check
  what kind of file a descriptor refers to.

Don't use versions before 0.6.0. Their low-level API has safety bugs, listed in
the [changelog](https://github.com/MohibShaikh/unix-ancillary/blob/main/CHANGELOG.md).

CI runs the tests on Linux, macOS and FreeBSD, and only compiles for Android and
illumos.

If you already use `rustix`, its ancillary buffers also return owned descriptors
and you may not need this crate.

The minimum Rust version is 1.75. On 1.75 the `tokio` feature needs an older
Tokio: `cargo update -p tokio --precise 1.50.0`.

[API docs](https://docs.rs/unix-ancillary) ·
[Migration guide](https://github.com/MohibShaikh/unix-ancillary/blob/main/MIGRATION.md) ·
[Changelog](https://github.com/MohibShaikh/unix-ancillary/blob/main/CHANGELOG.md) ·
MIT license
