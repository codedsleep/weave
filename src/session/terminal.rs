//! Let the server write a frame straight to the client's terminal.
//!
//! The descriptor rides along with the first byte of Hello. Its absence is
//! normal, including when either peer predates this optimization. The stream
//! of bytes and the protocol version are unchanged.

use std::fs::File;
use std::io::{self, IoSlice, IoSliceMut, IsTerminal, Write};
use std::mem::MaybeUninit;
use std::os::fd::AsFd;
use std::os::unix::fs::OpenOptionsExt;

use rustix::net::{
    recvmsg, sendmsg, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendAncillaryBuffer,
    SendAncillaryMessage, SendFlags,
};
use tokio::io::unix::AsyncFd;
use tokio::io::{AsyncReadExt, AsyncWriteExt, Interest};
use tokio::net::UnixStream;

use super::protocol::{encode, read_frame, write_hello, ClientToServer, PROTOCOL_VERSION};

pub(super) async fn hello(stream: &mut UnixStream) -> anyhow::Result<()> {
    // A duplicate would share O_NONBLOCK with the shell. Open a new file
    // description, and only for a tty, never a redirected stdout.
    if io::stdout().is_terminal() {
        if let Ok(tty) = File::options()
            .write(true)
            .custom_flags(nix::libc::O_NOCTTY | nix::libc::O_NONBLOCK)
            .open("/proc/self/fd/1")
        {
            return send_hello(stream, &tty).await;
        }
    }
    write_hello(stream).await
}

async fn send_hello(stream: &mut UnixStream, tty: &File) -> anyhow::Result<()> {
    let frame = encode(&ClientToServer::Hello {
        protocol_version: PROTOCOL_VERSION,
    })?;
    // This is the first write on a fresh socket. If it can't take the fd,
    // send a plain hello and have the client write frames as usual.
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut control = SendAncillaryBuffer::new(&mut space);
    let fds = [tty.as_fd()];
    control.push(SendAncillaryMessage::ScmRights(&fds));
    let sent = sendmsg(
        &*stream,
        &[IoSlice::new(&frame)],
        &mut control,
        SendFlags::NOSIGNAL,
    )
    .unwrap_or(0);
    stream.write_all(&frame[sent..]).await?;
    Ok(())
}

pub(super) async fn receive_hello(
    stream: &mut UnixStream,
) -> anyhow::Result<(Option<ClientToServer>, Option<AsyncFd<File>>)> {
    let mut prefix = [0; 1];
    let (count, tty) = stream
        .async_io(Interest::READABLE, || {
            let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
            let mut control = RecvAncillaryBuffer::new(&mut space);
            let msg = recvmsg(
                &*stream,
                &mut [IoSliceMut::new(&mut prefix)],
                &mut control,
                RecvFlags::CMSG_CLOEXEC,
            )?;
            let tty = control.drain().find_map(|message| match message {
                RecvAncillaryMessage::ScmRights(mut fds) => fds.next().map(File::from),
                _ => None,
            });
            Ok((msg.bytes, tty))
        })
        .await?;
    let hello = read_frame(&mut prefix[..count].chain(stream)).await?;
    let tty = tty.filter(|file| {
        file.is_terminal()
            && rustix::fs::fcntl_getfl(file)
                .is_ok_and(|flags| flags.contains(rustix::fs::OFlags::NONBLOCK))
    });
    // Register both interests. Input readiness lets the server wake in
    // parallel with the client. Only the client reads and parses keys.
    Ok((hello, tty.and_then(|tty| AsyncFd::new(tty).ok())))
}

/// A full terminal queue must only suspend this client's writer. If the
/// direct path fails, pass the unwritten suffix and all subsequent frames
/// back over the socket, so a later diff cannot overtake an earlier one.
pub(super) async fn write_direct(tty: &mut Option<AsyncFd<File>>, bytes: &mut Vec<u8>) -> bool {
    let Some(file) = tty else { return false };
    let mut written = 0;
    while written < bytes.len() {
        let rest = &bytes[written..];
        let mut result = file.get_ref().write(rest);
        if matches!(&result, Err(e) if e.kind() == io::ErrorKind::WouldBlock) {
            result = file
                .async_io(Interest::WRITABLE, |mut file| file.write(rest))
                .await;
        }
        match result {
            Ok(0) | Err(_) => {
                bytes.drain(..written);
                *tty = None;
                return false;
            }
            Ok(n) => written += n,
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use nix::fcntl::OFlag;
    use nix::pty::{grantpt, posix_openpt, ptsname_r, unlockpt};
    use std::io::Read;
    use std::time::Duration;

    #[tokio::test]
    async fn a_slow_terminal_preserves_every_byte_and_the_socket_handshake() -> anyhow::Result<()> {
        let mut master = posix_openpt(OFlag::O_RDWR | OFlag::O_NOCTTY)?;
        grantpt(&master)?;
        unlockpt(&master)?;
        let slave = File::options()
            .write(true)
            .custom_flags(nix::libc::O_NOCTTY | nix::libc::O_NONBLOCK)
            .open(ptsname_r(&master)?)?;
        let (mut client, mut server) = UnixStream::pair()?;
        send_hello(&mut client, &slave).await?;
        drop(slave);
        super::super::protocol::write_frame(&mut client, &ClientToServer::Detach).await?;
        let (hello, mut tty) = receive_hello(&mut server).await?;
        assert_eq!(
            hello,
            Some(ClientToServer::Hello {
                protocol_version: PROTOCOL_VERSION
            })
        );
        assert_eq!(read_frame(&mut server).await?, Some(ClientToServer::Detach));
        assert!(tty.is_some());

        // More than the PTY can queue. Don't drain until the writer has
        // suspended, and check the partial write wasn't sent twice.
        let mut frame: Vec<_> = (b'a'..=b'z').cycle().take(256 * 1024).collect();
        let expected = frame.clone();
        let mut write = std::pin::pin!(write_direct(&mut tty, &mut frame));
        assert!(futures::poll!(&mut write).is_pending());
        let read = tokio::task::spawn_blocking(move || {
            let mut bytes = vec![0; expected.len()];
            master.read_exact(&mut bytes)?;
            Ok::<_, io::Error>(bytes == expected)
        });
        assert!(tokio::time::timeout(Duration::from_secs(5), write).await?);
        assert!(tokio::time::timeout(Duration::from_secs(5), read).await???);
        Ok(())
    }

    #[tokio::test]
    async fn a_plain_hello_still_works_in_either_direction() -> anyhow::Result<()> {
        let (mut client, mut server) = UnixStream::pair()?;
        write_hello(&mut client).await?;
        let (hello, tty) = receive_hello(&mut server).await?;
        assert!(tty.is_none());
        let file = File::open("/dev/null")?;
        send_hello(&mut client, &file).await?;
        assert_eq!(read_frame::<_, ClientToServer>(&mut server).await?, hello);
        send_hello(&mut client, &file).await?;
        assert!(receive_hello(&mut server).await?.1.is_none());
        Ok(())
    }
}
