# unix-ancillary

Pass open files and sockets between processes over Unix sockets, on stable Rust.

[![Crates.io](https://img.shields.io/crates/v/unix-ancillary.svg)](https://crates.io/crates/unix-ancillary)
[![Documentation](https://docs.rs/unix-ancillary/badge.svg)](https://docs.rs/unix-ancillary)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

You send anything that is `AsFd` and receive `OwnedFd`, which closes on drop.
It works on std sockets, on Tokio sockets with the `tokio` feature, and on
`SOCK_SEQPACKET` sockets. The only default dependency is `libc`.

```toml
[dependencies]
unix-ancillary = "0.6"
```

```rust
use std::os::unix::net::UnixStream;
use unix_ancillary::UnixStreamExt;

let (tx, rx) = UnixStream::pair().unwrap();
let file = std::fs::File::open("/dev/null").unwrap();
tx.send_fds_all(b"F", &[&file]).unwrap();

let mut marker = [0u8; 1];
let (n, fds) = rx.recv_fds_exact_into::<1>(&mut marker).unwrap();
assert_eq!((n, &marker), (1, b"F"));
let received = std::fs::File::from(fds.into_iter().next().unwrap());
```

For two real processes, run `cargo run --example multiprocess`. For Tokio,
import `AsyncUnixStreamExt` and add `.await`.

## Which method

| You want to | Use |
|---|---|
| Send descriptors and the whole payload on a stream | `send_fds_all` |
| Make one `sendmsg` call and handle partial sends yourself | `send_fds` |
| Receive exactly `N` descriptors or an error | `recv_fds_exact` |
| Receive up to `N` and close any extras | `recv_fds` |
| Reuse your own buffer | the `_into` variants |
| Send or read credentials, or control the ancillary buffer | `cmsg_sendmsg`, `cmsg_recvmsg` |

## Before you ship

- **Streams have no message boundaries.** One receive can return part of a send,
  or data from several. Add framing, or use a datagram or seqpacket socket.
- **Don't retry a failed `send_fds_all`.** The descriptors may already have
  arrived, and a retry sends them twice. Drop the connection instead.
- **Handle `InvalidData`.** Receives return it when the kernel truncates a
  message or the descriptor count is wrong. The crate closes every descriptor
  it was given first.
- **macOS has a fork race.** The kernel can't set close-on-exec during the
  receive, so a `fork` and `exec` on another thread can inherit the descriptor.
  Hold one lock around both if that matters to you.
- **Check what you receive.** This crate doesn't authenticate the peer or check
  what kind of file a descriptor refers to.

CI runs the tests on Linux and macOS. It only compiles for FreeBSD, Android and
illumos.

If you already use `rustix`, its ancillary buffers also return owned descriptors
and you may not need this crate.

The minimum Rust version is 1.75. On 1.75 the `tokio` feature needs an older
Tokio: `cargo update -p tokio --precise 1.50.0`.

[API docs](https://docs.rs/unix-ancillary) ·
[Migration guide](https://github.com/MohibShaikh/unix-ancillary/blob/main/MIGRATION.md) ·
[Changelog](https://github.com/MohibShaikh/unix-ancillary/blob/main/CHANGELOG.md) ·
MIT license
