//! Accept one descriptor, and only from a process run by the same user, using sender
//! credentials that the kernel vouches for.
//!
//! Run with: `cargo run --example credentials` (Linux and Android only).

#[cfg(any(target_os = "linux", target_os = "android"))]
fn main() -> std::io::Result<()> {
    use std::io::{Error, ErrorKind, IoSliceMut};
    use std::os::fd::AsFd;
    use std::os::unix::net::UnixStream;
    use unix_ancillary::{
        cmsg_recvmsg, set_passcred, AncillaryData, ScmCredentials, SocketAncillary, UnixStreamExt,
    };

    let (tx, rx) = UnixStream::pair()?;
    // Before the peer can send: earlier messages carry placeholder ids.
    set_passcred(&rx, true)?;

    let file = tempfile::tempfile()?;
    tx.send_fds_all(b"F", &[&file])?;

    let mut buf = [0u8; 1];
    let size =
        SocketAncillary::buffer_size_for_rights(1) + SocketAncillary::buffer_size_for_credentials();
    let mut storage = vec![0u8; size];
    let mut ancillary = SocketAncillary::new(&mut storage);
    let result = cmsg_recvmsg(rx.as_fd(), &mut [IoSliceMut::new(&mut buf)], &mut ancillary)?;
    if result.bytes_read == 0 || result.truncated {
        return Err(Error::new(ErrorKind::InvalidData, "incomplete message"));
    }

    let (mut sender, mut fds) = (None, Vec::new());
    for message in ancillary.messages() {
        match message {
            AncillaryData::Credentials(creds) => sender = Some(creds),
            AncillaryData::ScmRights(rights) => fds.extend(rights),
            _ => {}
        }
    }
    let me = ScmCredentials::for_this_process();
    match sender {
        // Count them: the buffer can hold more than the one it was sized for.
        Some(sender) if sender.uid() == me.uid() && fds.len() == 1 => {
            println!("accepted one descriptor from uid {}", sender.uid());
            Ok(())
        }
        // Returning drops `fds`, which closes them.
        _ => Err(Error::new(
            ErrorKind::PermissionDenied,
            "unexpected sender or descriptor count",
        )),
    }
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn main() {
    println!("this example runs on Linux and Android only");
}
