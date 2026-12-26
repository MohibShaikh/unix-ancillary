//! Messages with descriptors on a stream, which has no message boundaries.
//!
//! Each frame is a 4-byte length, then the payload. The sender attaches the
//! descriptors to the frame's first bytes. The receiver never reads past the end
//! of a frame, so every descriptor it collects belongs to that frame. After any
//! error, drop the connection: you no longer know where the next frame starts.
//!
//! Run with: `cargo run --example framed`

use std::fs::File;
use std::io::{Error, ErrorKind, Read, Result, Seek, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream;

use unix_ancillary::{UnixStreamExt, NO_FDS};

const MAX_PAYLOAD: usize = 64 * 1024;
const MAX_FDS: usize = 4;

struct Frame {
    payload: Vec<u8>,
    fds: Vec<OwnedFd>,
}

fn send_frame(socket: &UnixStream, payload: &[u8], fds: &[impl AsFd]) -> Result<()> {
    if payload.len() > MAX_PAYLOAD || fds.len() > MAX_FDS {
        return Err(Error::new(ErrorKind::InvalidInput, "frame too large"));
    }
    let mut frame = (payload.len() as u32).to_le_bytes().to_vec();
    frame.extend_from_slice(payload);
    socket.send_fds_all(&frame, fds)?;
    Ok(())
}

/// Returns `None` if the peer closed between frames.
fn recv_frame(socket: &UnixStream) -> Result<Option<Frame>> {
    let mut fds = Vec::new();
    let mut header = [0u8; 4];
    if !fill(socket, &mut header, &mut fds)? {
        return Ok(None);
    }
    // The peer chose this length, so check it before allocating.
    let len = u32::from_le_bytes(header) as usize;
    if len > MAX_PAYLOAD {
        return Err(Error::new(ErrorKind::InvalidData, "frame too large"));
    }
    let mut payload = vec![0u8; len];
    if !fill(socket, &mut payload, &mut fds)? {
        return Err(ErrorKind::UnexpectedEof.into());
    }
    Ok(Some(Frame { payload, fds }))
}

/// Fill `buf`, collecting descriptors on the way. Returns `false` if the peer
/// closed before the first byte.
fn fill(socket: &UnixStream, buf: &mut [u8], fds: &mut Vec<OwnedFd>) -> Result<bool> {
    let mut filled = 0;
    while filled < buf.len() {
        // Ask for one more than allowed, to notice a peer that sends too many.
        let (n, more) = socket.recv_fds_into::<{ MAX_FDS + 1 }>(&mut buf[filled..])?;
        if n == 0 {
            return if filled == 0 {
                Ok(false)
            } else {
                Err(ErrorKind::UnexpectedEof.into())
            };
        }
        filled += n;
        fds.extend(more);
        if fds.len() > MAX_FDS {
            return Err(Error::new(ErrorKind::InvalidData, "too many descriptors"));
        }
    }
    Ok(true)
}

fn main() -> Result<()> {
    let (tx, rx) = UnixStream::pair()?;

    // Send everything before reading anything, so the frames sit together in the
    // socket and only the framing keeps them apart.
    for name in ["first", "second"] {
        let mut file = tempfile::tempfile()?;
        file.write_all(name.as_bytes())?;
        send_frame(&tx, name.as_bytes(), &[file])?;
    }
    send_frame(&tx, b"no descriptors", NO_FDS)?;
    drop(tx);

    while let Some(frame) = recv_frame(&rx)? {
        let name = String::from_utf8_lossy(&frame.payload);
        println!("{name:?} came with {} descriptor(s)", frame.fds.len());
        for fd in frame.fds {
            let mut file = File::from(fd);
            file.rewind()?;
            let mut contents = String::new();
            file.read_to_string(&mut contents)?;
            assert_eq!(contents, name, "descriptor belongs to its own frame");
        }
    }
    Ok(())
}
