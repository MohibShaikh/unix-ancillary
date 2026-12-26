#![cfg(any(target_os = "linux", target_os = "android"))]

use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use unix_ancillary::{set_passcred, AncillaryData, ScmCredentials, SocketAncillary, UnixStreamExt};

fn me() -> (i32, u32, u32) {
    (
        std::process::id() as i32,
        unsafe { libc::getuid() },
        unsafe { libc::getgid() },
    )
}

// The whole argument for putting credentials in this crate: one recvmsg
// returns descriptors and credentials out of the same cmsg buffer.
#[test]
fn fds_and_credentials_arrive_from_one_recvmsg() {
    let (tx, rx) = UnixStream::pair().unwrap();
    let (payload, _keep) = UnixStream::pair().unwrap();
    set_passcred(&rx, true).unwrap();

    let mut buf = vec![
        0u8;
        SocketAncillary::buffer_size_for_rights(1)
            + SocketAncillary::buffer_size_for_credentials()
    ];
    let mut out = SocketAncillary::new(&mut buf);
    out.add_fds(&[payload.as_fd()]).unwrap();
    out.add_credentials(ScmCredentials::for_this_process())
        .unwrap();

    unix_ancillary::cmsg_sendmsg(tx.as_fd(), &[std::io::IoSlice::new(b"x")], &out).unwrap();

    let mut data = [0u8; 8];
    let mut anc_buf = vec![0u8; 256];
    let mut parsed = SocketAncillary::new(&mut anc_buf);
    unix_ancillary::cmsg_recvmsg(
        rx.as_fd(),
        &mut [std::io::IoSliceMut::new(&mut data)],
        &mut parsed,
    )
    .unwrap();

    let mut saw_fd = 0;
    let mut saw_creds = None;
    for msg in parsed.messages() {
        match msg {
            AncillaryData::ScmRights(r) => saw_fd += r.count(),
            AncillaryData::Credentials(c) => saw_creds = Some(c),
            _ => {}
        }
    }

    assert_eq!(saw_fd, 1, "descriptor should arrive");
    let c = saw_creds.expect("credentials should arrive in the same message");
    let (pid, uid, gid) = me();
    assert_eq!((c.pid(), c.uid(), c.gid()), (pid, uid, gid));
}

// With SO_PASSCRED on, the kernel attaches credentials whether or not the
// sender asked. That is the common case and it should not need add_credentials.
#[test]
fn kernel_supplies_credentials_when_sender_sends_none() {
    let (tx, rx) = UnixStream::pair().unwrap();
    set_passcred(&rx, true).unwrap();

    tx.send_fds(b"hi", &[] as &[std::os::unix::net::UnixStream])
        .unwrap();

    let mut data = [0u8; 8];
    let mut anc_buf = vec![0u8; 256];
    let mut parsed = SocketAncillary::new(&mut anc_buf);
    unix_ancillary::cmsg_recvmsg(
        rx.as_fd(),
        &mut [std::io::IoSliceMut::new(&mut data)],
        &mut parsed,
    )
    .unwrap();

    let creds: Vec<_> = parsed
        .messages()
        .filter_map(|m| match m {
            AncillaryData::Credentials(c) => Some(c),
            _ => None,
        })
        .collect();

    assert_eq!(creds.len(), 1, "kernel should supply credentials");
    assert_eq!(creds[0].uid(), unsafe { libc::getuid() });
}

// Without SO_PASSCRED nothing arrives. Proves the flag is what does the work
// and that we are not fabricating the values locally.
#[test]
fn no_credentials_without_passcred() {
    let (tx, rx) = UnixStream::pair().unwrap();

    tx.send_fds(b"hi", &[] as &[std::os::unix::net::UnixStream])
        .unwrap();

    let mut data = [0u8; 8];
    let mut anc_buf = vec![0u8; 256];
    let mut parsed = SocketAncillary::new(&mut anc_buf);
    unix_ancillary::cmsg_recvmsg(
        rx.as_fd(),
        &mut [std::io::IoSliceMut::new(&mut data)],
        &mut parsed,
    )
    .unwrap();

    assert!(parsed
        .messages()
        .all(|m| !matches!(m, AncillaryData::Credentials(_))));
}

#[test]
fn maximum_rights_with_automatic_credentials_stream() {
    let (tx, rx) = UnixStream::pair().unwrap();
    set_passcred(&rx, true).unwrap();
    let file = std::fs::File::open("/dev/null").unwrap();
    tx.send_fds(b"x", &[&file; 253]).unwrap();
    assert_eq!(
        rx.recv_fds_into::<253>(&mut [0u8; 16]).unwrap().1.len(),
        253
    );
}

#[test]
fn maximum_rights_with_automatic_credentials_datagram() {
    use std::os::unix::net::UnixDatagram;
    use unix_ancillary::UnixDatagramExt;
    let (tx, rx) = UnixDatagram::pair().unwrap();
    set_passcred(&rx, true).unwrap();
    let file = std::fs::File::open("/dev/null").unwrap();
    tx.send_fds(b"x", &[&file; 253]).unwrap();
    assert_eq!(
        rx.recv_fds_into::<253>(&mut [0u8; 16]).unwrap().1.len(),
        253
    );
}

/// Linux attaches blank credentials to the end of a stream. Passing them on would
/// make any peer that closes look like root, or like another user in a namespace
/// that maps host root elsewhere.
#[test]
fn end_of_stream_has_no_credentials() {
    use std::io::IoSliceMut;
    use unix_ancillary::{cmsg_recvmsg, UnixStreamExt, NO_FDS};

    let (tx, rx) = UnixStream::pair().unwrap();
    set_passcred(&rx, true).unwrap();
    tx.send_fds_all(b"x", NO_FDS).unwrap();
    tx.shutdown(std::net::Shutdown::Write).unwrap();

    let mut storage = [0u8; 128];
    let mut ancillary = SocketAncillary::new(&mut storage);
    for (bytes, messages) in [(1, 1), (0, 0)] {
        let mut data = [0u8; 8];
        let mut iov = [IoSliceMut::new(&mut data)];
        let result = cmsg_recvmsg(rx.as_fd(), &mut iov, &mut ancillary).unwrap();
        assert_eq!(result.bytes_read, bytes);
        assert_eq!(ancillary.messages().count(), messages);
    }
    // The same with no room for bytes, as in a loop over `&mut buf[filled..]`.
    let result = cmsg_recvmsg(rx.as_fd(), &mut [], &mut ancillary).unwrap();
    assert_eq!(result.bytes_read, 0);
    assert_eq!(ancillary.messages().count(), 0);
}

/// An empty message is a real one, so its credentials must survive.
#[test]
fn empty_datagram_keeps_its_credentials() {
    use std::io::IoSliceMut;
    use unix_ancillary::cmsg_recvmsg;

    let (tx, rx) = std::os::unix::net::UnixDatagram::pair().unwrap();
    set_passcred(&rx, true).unwrap();
    tx.send(b"").unwrap();

    let mut storage = [0u8; 128];
    let mut ancillary = SocketAncillary::new(&mut storage);
    let mut data = [0u8; 8];
    let mut iov = [IoSliceMut::new(&mut data)];
    cmsg_recvmsg(rx.as_fd(), &mut iov, &mut ancillary).unwrap();
    match ancillary.messages().next() {
        Some(AncillaryData::Credentials(creds)) => {
            assert_eq!(creds, ScmCredentials::for_this_process());
        }
        other => panic!("expected credentials, got {other:?}"),
    };
}

/// Descriptors prove the stream has not ended, so credentials without a pid came
/// from a real message, here one sent before `SO_PASSCRED` was on.
#[test]
fn credentials_without_a_pid_stay_with_their_descriptors() {
    use unix_ancillary::cmsg_recvmsg;

    let (tx, rx) = UnixStream::pair().unwrap();
    tx.send_fds_all(b"x", &[&tx]).unwrap();
    set_passcred(&rx, true).unwrap();

    let mut storage = [0u8; 128];
    let mut ancillary = SocketAncillary::new(&mut storage);
    let result = cmsg_recvmsg(rx.as_fd(), &mut [], &mut ancillary).unwrap();
    assert_eq!(result.bytes_read, 0);

    let (mut fds, mut pids) = (0, vec![]);
    for message in ancillary.messages() {
        match message {
            AncillaryData::ScmRights(rights) => fds += rights.count(),
            AncillaryData::Credentials(creds) => pids.push(creds.pid()),
            _ => {}
        }
    }
    assert_eq!((fds, pids), (1, vec![0]));
}
