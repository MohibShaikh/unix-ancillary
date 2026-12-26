//! Privilege separation: a privileged process binds a socket, then hands the
//! listening socket to an unprivileged worker over a Unix socket. The worker
//! serves connections without ever holding the right to bind the port itself.
//!
//! The received listener arrives as an `OwnedFd` with `FD_CLOEXEC` set, so the
//! worker can't accidentally leak the listening socket into anything it later
//! `exec`s.
//!
//! Run with: `cargo run --example privsep`. A real server would drop the worker's
//! privileges before it handles any connection.

use std::io::{Error, Read, Result, Write};
use std::net::{TcpListener, TcpStream};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::process::Command;

use unix_ancillary::UnixStreamExt;

fn main() -> Result<()> {
    if std::env::args().nth(1).as_deref() == Some("--worker") {
        return worker();
    }
    let (socket, worker_end) = UnixStream::pair()?;
    // The worker finds its end of the socket on stdin.
    let mut worker = Command::new(std::env::current_exe()?)
        .arg("--worker")
        .stdin(OwnedFd::from(worker_end))
        .spawn()?;

    // Port 0 is any free port, so this runs without privileges. In production,
    // this is where you'd bind port 80 or 443 as root.
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    socket.send_fds_all(b"L", &[&listener])?;
    drop(listener);

    // Act as a client. Only the worker holds the listener now.
    let mut reply = String::new();
    TcpStream::connect(addr)?.read_to_string(&mut reply)?;
    println!("client of {addr} got: {reply}");
    if !worker.wait()?.success() {
        return Err(Error::other("worker failed"));
    }
    Ok(())
}

fn worker() -> Result<()> {
    let socket = UnixStream::from(std::io::stdin().as_fd().try_clone_to_owned()?);
    let mut marker = [0u8; 1];
    let (_, [listener]) = socket.recv_fds_array(&mut marker)?;
    let (mut client, _) = TcpListener::from(listener).accept()?;
    write!(client, "hello from worker {}", std::process::id())
}
