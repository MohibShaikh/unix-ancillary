# Migration guide

Start at the version you are leaving and work up the page to "From 0.6".

## From raw libc or sendfd

Pass anything that is `AsFd`, and get `OwnedFd` back. Remove your manual `close`
calls.

```rust
use std::fs::File;
use std::os::unix::net::UnixStream;
use unix_ancillary::UnixStreamExt;

fn transfer(tx: &UnixStream, rx: &UnixStream, file: &File) -> std::io::Result<File> {
    tx.send_fds_all(b"F", &[file])?;
    let mut marker = [0u8; 1];
    let (_, [received]) = rx.recv_fds_array(&mut marker)?;
    Ok(File::from(received))
}
```

A stream is still a byte stream, so keep your framing. If you don't trust the
peer, check what kind of file you received.

## From 0.6

0.7 removes methods that overlapped. Each removed call is a compile error:

| 0.6 | 0.7 |
|---|---|
| `recv_fds::<1>()` | `recv_fds_into::<1>(&mut buf)`, or `recv_fds_array` for an exact number |
| `recv_fds_exact::<N>()`, `recv_fds_exact_into::<N>(&mut buf)` | `recv_fds_array::<N>(&mut buf)` |
| `ReceivedFds { data, fds, .. }` | `(n, fds)`, with the bytes in `buf[..n]` |
| `ReceivedFds::surplus_closed` | No exact count. Ask `recv_fds_into` for one more than you accept to notice extras |
| `send_fds_vectored`, `recv_fds_vectored` | `cmsg_sendmsg`, `cmsg_recvmsg` |
| `seqpacket::tokio::recv_fds_into::<N, _>` | `seqpacket::tokio::recv_fds_into::<N>` |

For example:

```rust,ignore
// 0.6
let recv = rx.recv_fds::<1>()?;
let file = File::from(recv.fds.into_iter().next().unwrap());
```

```rust
// 0.7: an array instead of a `Vec`, and your own buffer
use std::{fs::File, os::unix::net::UnixStream};
use unix_ancillary::UnixStreamExt;

fn receive(rx: &UnixStream) -> std::io::Result<(Vec<u8>, File)> {
    let mut buf = [0u8; 4096];
    let (n, [fd]) = rx.recv_fds_array(&mut buf)?;
    Ok((buf[..n].to_vec(), File::from(fd)))
}
```

`recv_fds` used a 4 KiB buffer on streams and 64 KiB on the others. Pick a size
that fits your largest message: a datagram that doesn't fit is an error.

The vectored methods did some checks that `cmsg_sendmsg` and `cmsg_recvmsg` leave
to you. The [`cmsg_recvmsg`](https://docs.rs/unix-ancillary/latest/unix_ancillary/fn.cmsg_recvmsg.html)
docs have a full example.

- Size the control buffer for the most descriptors you accept, plus credentials if
  you turned them on. The old methods always made room for the Linux maximum.
- Count the descriptors you get. The buffer can hold more than you sized it for,
  and `recv_fds_vectored::<N>` closed those beyond `N`.
- Check `truncated` and `data_truncated` after a receive. They are not errors.
- On a stream, send at least one byte with descriptors. Otherwise nothing is sent
  and you get `Ok(0)`.
- On Tokio, make the call inside the socket's `async_io`, as shown below.

These replace `send_fds_vectored(parts, &[file])` and
`recv_fds_vectored::<1>(parts)`:

```rust
use std::io::{ErrorKind, IoSlice, IoSliceMut, Result};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream;
use unix_ancillary::{cmsg_recvmsg, cmsg_sendmsg, AncillaryData, SocketAncillary};

fn send(tx: &UnixStream, parts: &[IoSlice], file: &std::fs::File) -> Result<usize> {
    let mut storage = [0u8; 128];
    let mut ancillary = SocketAncillary::new(&mut storage);
    ancillary.add_fds(&[file.as_fd()])?;
    cmsg_sendmsg(tx.as_fd(), parts, &ancillary)
}

fn receive(rx: &UnixStream, parts: &mut [IoSliceMut]) -> Result<(usize, Vec<OwnedFd>)> {
    let mut storage = [0u8; 128];
    let mut ancillary = SocketAncillary::new(&mut storage);
    let result = cmsg_recvmsg(rx.as_fd(), parts, &mut ancillary)?;
    if result.truncated || result.data_truncated {
        return Err(ErrorKind::InvalidData.into());
    }
    let mut fds = Vec::new();
    for message in ancillary.messages() {
        if let AncillaryData::ScmRights(rights) = message {
            fds.extend(rights);
        }
    }
    fds.truncate(1); // closes any extras
    Ok((result.bytes_read, fds))
}
```

On Tokio, replace the `cmsg_recvmsg` line and keep the rest:

```rust,ignore
let result = rx
    .async_io(Interest::READABLE, || {
        cmsg_recvmsg(rx.as_fd(), parts, &mut ancillary)
    })
    .await?;
```

Also changed:

- `recv_fds_array` reports a closed stream or seqpacket peer as `UnexpectedEof`.
  `recv_fds_exact` used `InvalidData`.
  `recv_fds` returned an empty result, and `recv_fds_into` still does.
- `send_fds_all` returns `SendAllError`. `?` still works in a function that
  returns `io::Result`. Add `.map_err(std::io::Error::from)` if your error type
  only converts from `io::Error`, or if the call is the last expression of a
  function or async block that should give an `io::Result`.
- If you use `anyhow` or `Box<dyn Error>` and downcast to `io::Error`, this one
  still compiles but stops matching. Convert it the same way first.
- The extension traits are sealed, so you can't implement them for your own types.

## From 0.5

If you only call `send_fds` and the `recv_fds` methods, one error
changed: when descriptors are truncated you now get `InvalidData`, not `Other`.
Update any code that matches on `Other`.

The low-level API changed more, to fix safety bugs:

- `SocketAncillary::messages` takes `&mut self` and yields each message once.
  Descriptors you don't take are closed.
- `add_fds` borrows the descriptors until the buffer is dropped, so keep the
  files alive that long. `clear` does not end the borrow.
- A receive buffer can't be sent until cleared. To forward descriptors, collect
  them into a `Vec<OwnedFd>` and add them to a new buffer.

```rust
use std::io::{IoSlice, IoSliceMut};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream;
use unix_ancillary::{cmsg_recvmsg, cmsg_sendmsg, AncillaryData, SocketAncillary};

fn send(socket: &UnixStream, file: &std::fs::File) -> std::io::Result<usize> {
    let mut storage = [0u8; 128];
    let mut ancillary = SocketAncillary::new(&mut storage);
    ancillary.add_fds(&[file.as_fd()]).unwrap();
    cmsg_sendmsg(socket.as_fd(), &[IoSlice::new(b"F")], &ancillary)
}

fn receive(socket: &UnixStream) -> std::io::Result<Vec<OwnedFd>> {
    let mut bytes = [0u8; 1];
    let mut storage = [0u8; 128];
    let mut ancillary = SocketAncillary::new(&mut storage);
    let result = cmsg_recvmsg(socket.as_fd(), &mut [IoSliceMut::new(&mut bytes)], &mut ancillary)?;
    if result.truncated || result.data_truncated {
        // Returning closes every descriptor that did arrive.
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    let mut fds = Vec::new();
    for message in ancillary.messages() {
        if let AncillaryData::ScmRights(rights) = message {
            fds.extend(rights);
        }
    }
    Ok(fds)
}
```

## From 0.4

- Add a wildcard arm when you match on `AncillaryData`.

## From 0.3

- A stream send with descriptors needs at least one payload byte.
- A datagram that doesn't fit your buffer is `InvalidData`. It used to be cut
  short without an error.
- `RecvResult` is non-exhaustive, so you can't build or fully destructure it.
