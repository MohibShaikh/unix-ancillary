# Changelog

Upgrading across a breaking release? See [MIGRATION.md](MIGRATION.md).

## [0.7.1] - 2026-12-27

- `cmsg_recvmsg` with no room for bytes keeps a sender's credentials when they arrive
  with descriptors and have no pid, as from a process outside your pid namespace.
  0.7.0 dropped them.
- Docs: say when to use `SO_PEERCRED` instead of `SO_PASSCRED`, that the tokio sends wait
  instead of returning `WouldBlock`, that seqpacket payloads can be truncated too, and
  how to finish a short seqpacket send on FreeBSD.
- Docs: warn that changing `SO_PASSCRED` during a receive can make any sender look like
  uid 0, and that a send retried after `WouldBlock` on FreeBSD can deliver its
  descriptors twice.

## [0.7.0] - 2026-12-26

Fewer methods, the same on every socket type. See
[MIGRATION.md](MIGRATION.md#from-06) for each replacement.

- Security: when a stream peer closes, `cmsg_recvmsg` no longer returns
  credentials. Linux attaches blank ones there, usually claiming uid 0, and code
  that checked the uid before the byte count could mistake any peer for root.
  Affects 0.5.0 to 0.6.3 on Linux and Android. On those versions, ignore
  credentials from a stream receive that returned 0 bytes.
- Add `recv_fds_array`, which returns exactly the descriptors you name:
  `let (n, [file]) = rx.recv_fds_array(&mut buf)?`. A closed stream is
  `UnexpectedEof`.
- Breaking: `send_fds_all` returns `SendAllError`, which says how many bytes were
  sent, so you can resume after `WouldBlock` without sending descriptors twice.
- Add `NO_FDS`, an empty descriptor list for sending bytes alone.
- Breaking: remove `recv_fds`, `recv_fds_exact`, `recv_fds_exact_into`,
  `send_fds_vectored`, `recv_fds_vectored` and `ReceivedFds`.
- Breaking: the extension traits are sealed, so adding a method later doesn't break
  implementors.
- Breaking: the async `seqpacket` receives take one generic argument, not two.
- FreeBSD: fix `seqpacket` messages running together when sent close to each
  other.
- Correct the `ScmCredentials` docs: Linux attaches the sender's real user and
  group ids, not the effective ones.
- illumos: receives set close-on-exec in the kernel where it is supported, which
  closes the fork race. Compile-checked only.
- BSD: receives make room for at most 1000 descriptors, however large `N` is.
- Add examples for framed messages on a stream (`framed`, `framed_tokio`), `seqpacket`, sender
  `credentials`, resuming a send (`resume_send`), and sharing large read-only data (`sealed_snapshot`).
- Shorter README, API docs, migration guide and changelog.

## [0.6.3] - 2026-11-21

- macOS: receives no longer call `getrlimit` or allocate up to 4 MiB, and make
  one `fcntl` call per descriptor instead of two.
- Fix silently shortened messages when a `SOCK_SEQPACKET` socket is wrapped as a
  `UnixStream`. They are now `InvalidData`.
- Fix a panic on huge `N` values.
- illumos and Solaris: sends no longer raise `SIGPIPE`. Compile-checked only.
- Low-level receives allocate once per descriptor message.
- Document that a non-blocking `send_fds_all` can return `WouldBlock` after the
  descriptors were sent.
- Add `Debug`, `ExactSizeIterator`, `FusedIterator`, `PartialEq` and `Eq` where
  they were missing, and `From<AncillaryError> for io::Error`.

## [0.6.2] - 2026-11-05

- Add the `seqpacket` module, `cmsg_recvmsg_peek` (Linux and Android) and
  `ReceivedFds::surplus_closed`.
- Sends no longer allocate. `recv_fds_into` allocates once with descriptors and
  not at all without.
- Sends without descriptors no longer attach an empty control message.
- macOS: fix a descriptor leak on truncated messages.
- macOS: a send to a closed peer is `BrokenPipe`. It was `InvalidInput`.
- Fix a panic on `sparcv9-sun-solaris`.
- Require `libc` 0.2.80 and `tokio` 1.28.

## [0.6.1] - 2026-10-08

- Linux and Android: fix a leaked pidfd on every receive when `SO_PASSPIDFD` is
  set.
- `AsyncUnixStreamExt::recv_fds_vectored` works with `tokio::spawn`.

## [0.6.0] - 2026-09-06

Fixes safety bugs in the low-level API. Upgrade from any earlier version.

- Breaking: truncated descriptors are `InvalidData` in the `recv_fds` methods.
  They were `Other`.

Breaking changes to the low-level API:

- Send buffers borrow their descriptors. Before, safe code could close a file
  first and send whichever file reused its number.
- `SocketAncillary::messages` takes `&mut self` and yields each message once.
  Unread descriptors are closed. Before, one descriptor could get two owners.
- Receive buffers can't be sent until cleared.
- Control buffers can have any alignment.
- Linux and Android: leave room for credentials next to 253 descriptors.

## [0.5.0] - 2026-09-03

- Breaking: `AncillaryData` is non-exhaustive.
- Add sender credentials on Linux and Android: `ScmCredentials`, `set_passcred`,
  `passcred` and `SocketAncillary::add_credentials`.
- Add `send_fds_vectored` and `recv_fds_vectored`, except on async datagrams.

## [0.4.0] - 2026-08-17

- Breaking: a stream send with descriptors needs at least one payload byte.
- Breaking: a datagram that doesn't fit the buffer is `InvalidData`.
- Breaking: `RecvResult` is non-exhaustive and has `data_truncated`.
- Add `send_fds_all`, `recv_fds_exact` and `recv_fds_exact_into`.
- A send to a closed peer returns `BrokenPipe` and no longer raises `SIGPIPE`.
- `EINTR` is retried.

## [0.3.0]

- Async (tokio) fd passing on `UnixStream` and `UnixDatagram` behind the
  optional `tokio` feature.
- `recv_fds_into` for caller-supplied data buffers.
- Leak-count regression test and `fcntl`-path tests.

## [0.2.2]

- Parser hardening surfaced by fuzz testing: bounded `cmsg_len` walks and
  defensive fd validation.

## [0.2.1]

- Bug fixes.

## [0.2.0]

- Initial feature-complete release.
