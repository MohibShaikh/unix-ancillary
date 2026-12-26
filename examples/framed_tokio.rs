//! The `framed` example on Tokio: a client asks for files by name, and the server
//! replies to each request with one frame, carrying the file if it has it.
//!
//! Neither `send_frame` nor `recv_frame` is safe to cancel: either can stop halfway
//! through a frame. Run them in their own task rather than as a branch of
//! `tokio::select!`.
//!
//! Run with: `cargo run --example framed_tokio --features tokio`

use std::fs::File;
use std::io::{Error, ErrorKind, Read, Result, Seek, Write};
use std::os::fd::{AsFd, OwnedFd};

use tokio::net::UnixStream;
use unix_ancillary::{AsyncUnixStreamExt, NO_FDS};

const MAX_PAYLOAD: usize = 64 * 1024;
const MAX_FDS: usize = 4;

struct Frame {
    payload: Vec<u8>,
    fds: Vec<OwnedFd>,
}

async fn send_frame(socket: &UnixStream, payload: &[u8], fds: &[impl AsFd]) -> Result<()> {
    if payload.len() > MAX_PAYLOAD || fds.len() > MAX_FDS {
        return Err(Error::new(ErrorKind::InvalidInput, "frame too large"));
    }
    let mut frame = (payload.len() as u32).to_le_bytes().to_vec();
    frame.extend_from_slice(payload);
    socket.send_fds_all(&frame, fds).await?;
    Ok(())
}

/// Returns `None` if the peer closed between frames.
async fn recv_frame(socket: &UnixStream) -> Result<Option<Frame>> {
    let mut fds = Vec::new();
    let mut header = [0u8; 4];
    if !fill(socket, &mut header, &mut fds).await? {
        return Ok(None);
    }
    // The peer chose this length, so check it before allocating.
    let len = u32::from_le_bytes(header) as usize;
    if len > MAX_PAYLOAD {
        return Err(Error::new(ErrorKind::InvalidData, "frame too large"));
    }
    let mut payload = vec![0u8; len];
    if !fill(socket, &mut payload, &mut fds).await? {
        return Err(ErrorKind::UnexpectedEof.into());
    }
    Ok(Some(Frame { payload, fds }))
}

/// Fill `buf`, collecting descriptors on the way. Returns `false` if the peer
/// closed before the first byte.
async fn fill(socket: &UnixStream, buf: &mut [u8], fds: &mut Vec<OwnedFd>) -> Result<bool> {
    let mut filled = 0;
    while filled < buf.len() {
        // Ask for one more than allowed, to notice a peer that sends too many.
        let (n, more) = socket
            .recv_fds_into::<{ MAX_FDS + 1 }>(&mut buf[filled..])
            .await?;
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

async fn serve(socket: UnixStream) -> Result<()> {
    while let Some(request) = recv_frame(&socket).await? {
        if request.payload == b"greeting" {
            let mut file = tempfile::tempfile()?;
            file.write_all(b"hello from the server")?;
            send_frame(&socket, b"ok", &[file]).await?;
        } else {
            send_frame(&socket, b"not found", NO_FDS).await?;
        }
    }
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let (client, server) = UnixStream::pair()?;
    let server = tokio::spawn(serve(server));

    for name in ["greeting", "missing"] {
        send_frame(&client, name.as_bytes(), NO_FDS).await?;
        let reply = recv_frame(&client).await?.ok_or(ErrorKind::UnexpectedEof)?;
        println!("{name}: {}", String::from_utf8_lossy(&reply.payload));
        for fd in reply.fds {
            let mut file = File::from(fd);
            file.rewind()?;
            let mut contents = String::new();
            file.read_to_string(&mut contents)?;
            assert_eq!(contents, "hello from the server");
        }
    }
    drop(client);
    server.await?
}
