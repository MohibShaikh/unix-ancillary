//! Finish a send that stopped partway, without sending the descriptor twice.
//!
//! The reader starts late, so a large `send_fds_all` runs into the write timeout. Its
//! error says how many bytes went, and the descriptor goes with the first of them.
//!
//! Run with: `cargo run --example resume_send`

use std::io::{ErrorKind, Result};
use std::os::unix::net::UnixStream;
use std::thread;
use std::time::Duration;

use unix_ancillary::{UnixStreamExt, NO_FDS};

const SIZE: usize = 1 << 20;

fn main() -> Result<()> {
    let (tx, rx) = UnixStream::pair()?;
    tx.set_write_timeout(Some(Duration::from_millis(20)))?;
    let reader = thread::spawn(move || read_late(&rx));

    let file = tempfile::tempfile()?;
    let data = vec![7u8; SIZE];
    let (mut sent, mut timeouts) = (0, 0);
    loop {
        let result = if sent == 0 {
            tx.send_fds_all(&data, &[&file])
        } else {
            tx.send_fds_all(&data[sent..], NO_FDS)
        };
        match result {
            Ok(()) => break,
            // A timeout. A real program would give up after a few of these.
            Err(err) if err.kind() == ErrorKind::WouldBlock => {
                sent += err.bytes_sent();
                timeouts += 1;
                println!("timed out with {sent} of {SIZE} bytes sent, resuming");
            }
            // The peer closed or something else broke. Don't resend the file.
            Err(err) => return Err(err.into()),
        }
    }

    let (bytes, files) = reader.join().expect("reader panicked")?;
    println!("reader got {bytes} bytes and {files} descriptor(s)");
    assert_eq!((bytes, files), (SIZE, 1));
    assert!(timeouts > 0, "the send never had to resume");
    Ok(())
}

fn read_late(rx: &UnixStream) -> Result<(usize, usize)> {
    let (mut bytes, mut files) = (0, 0);
    let mut buf = vec![0u8; 64 * 1024];
    thread::sleep(Duration::from_millis(200));
    while bytes < SIZE {
        let (n, fds) = rx.recv_fds_into::<2>(&mut buf)?;
        if n == 0 {
            return Err(ErrorKind::UnexpectedEof.into());
        }
        bytes += n;
        files += fds.len();
    }
    Ok((bytes, files))
}
