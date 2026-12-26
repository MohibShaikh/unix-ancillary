//! What a call costs, and how to go faster.
//!
//! # Cost
//!
//! A send does not allocate. A receive allocates once if descriptors arrive, and
//! [`cmsg_recvmsg`](crate::cmsg_recvmsg) also allocates its message list the first time. Control
//! storage up to 4 KiB stays on the stack. macOS adds one
//! `setsockopt` per send. macOS, illumos and Solaris add one `fcntl` per received
//! descriptor.
//!
//! # Going faster
//!
//! Nearly all the time is spent in the kernel, so ask it for less: send descriptors
//! that are ready together in one message, or pass long-lived ones once and refer
//! to them by id. For large data that is read many times, share a sealed `memfd`
//! as in the `sealed_snapshot` example. For a constant stream of messages, use a
//! shared-memory crate such as [`shmem-ipc`](https://docs.rs/shmem-ipc) or
//! [`iceoryx2`](https://docs.rs/iceoryx2).
