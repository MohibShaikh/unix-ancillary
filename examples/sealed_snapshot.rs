//! Share one large read-only buffer with another process without copying it.
//!
//! The owner writes a snapshot to a `memfd`, seals it so nobody can change it,
//! and passes the descriptor. The reader checks the seals, then reads only the
//! records it needs.
//!
//! This pays off when a large snapshot is read many times, a little at a time.
//! Building one copies the data too, so for a single full read a socket is
//! simpler. To publish new data, build a new snapshot.
//!
//! Run with: `cargo run --example sealed_snapshot` (Linux and Android only).
//! Both ends run in one process here; the calls are the same across two.

#[cfg(any(target_os = "linux", target_os = "android"))]
mod demo {
    use std::fs::File;
    use std::io::{Error, ErrorKind, Result, Write};
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::fs::FileExt;
    use std::os::unix::net::UnixStream;

    use unix_ancillary::UnixStreamExt;

    const RECORD: usize = 64;
    /// No writes, no resizing, and no further seals. Seals can never be removed.
    const SEALS: libc::c_int =
        libc::F_SEAL_WRITE | libc::F_SEAL_GROW | libc::F_SEAL_SHRINK | libc::F_SEAL_SEAL;

    fn build_snapshot(data: &[u8]) -> Result<File> {
        let flags = libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING;
        // SAFETY: the name is a NUL-terminated string that outlives the call.
        let fd = unsafe { libc::memfd_create(b"snapshot\0".as_ptr().cast(), flags) };
        if fd < 0 {
            return Err(Error::last_os_error());
        }
        // SAFETY: memfd_create just returned this descriptor and nothing else owns it.
        let mut file = unsafe { File::from_raw_fd(fd) };
        file.write_all(data)?;
        // SAFETY: F_ADD_SEALS takes an int and touches no memory.
        if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_ADD_SEALS, SEALS) } < 0 {
            return Err(Error::last_os_error());
        }
        Ok(file)
    }

    /// The peer chose this descriptor, so check it before trusting it. Without
    /// the seals, the peer could change or shrink the file during a read.
    fn receive_snapshot(socket: &UnixStream) -> Result<File> {
        let mut marker = [0u8; 1];
        let (_, [fd]) = socket.recv_fds_array(&mut marker)?;
        if marker != *b"S" {
            return Err(Error::new(ErrorKind::InvalidData, "unexpected message"));
        }
        let file = File::from(fd);
        // SAFETY: F_GET_SEALS takes no argument and touches no memory.
        let seals = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GET_SEALS) };
        // Files without seal support return -1, which has every bit set.
        if seals < 0 || seals & SEALS != SEALS {
            return Err(Error::new(ErrorKind::InvalidData, "not a sealed snapshot"));
        }
        Ok(file)
    }

    pub fn main() -> Result<()> {
        let (owner, reader) = UnixStream::pair()?;

        // 16 MiB of records, each filled with its own index.
        let count = (16 << 20) / RECORD;
        let data: Vec<u8> = (0..count)
            .flat_map(|i| (i as u64).to_ne_bytes().repeat(RECORD / 8))
            .collect();
        let snapshot = build_snapshot(&data)?;
        assert!(
            (&snapshot).write_all(b"x").is_err(),
            "sealed against writes"
        );

        // One snapshot can go to any number of readers.
        owner.send_fds_all(b"S", &[&snapshot])?;
        let received = receive_snapshot(&reader)?;
        let mut record = [0u8; RECORD];
        for index in [0, 1234, count - 1] {
            received.read_exact_at(&mut record, (index * RECORD) as u64)?;
            assert_eq!(record[..8], (index as u64).to_ne_bytes());
        }
        println!(
            "read 3 records of a {} byte snapshot",
            received.metadata()?.len()
        );

        // An ordinary file is refused.
        owner.send_fds_all(b"S", &[File::open("/dev/null")?])?;
        let refused = receive_snapshot(&reader).unwrap_err();
        assert_eq!(refused.kind(), ErrorKind::InvalidData);
        println!("refused an unsealed file");
        Ok(())
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn main() -> std::io::Result<()> {
    demo::main()
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn main() {
    println!("this example needs memfd sealing, which is Linux and Android only");
}
