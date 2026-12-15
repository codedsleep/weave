//! Bound the time the event loop sleeps during a burst of keys. On Linux,
//! waking from a deep idle state in both the client and the server can cost
//! more than parsing, forwarding and rendering the key combined.

use std::future::Future;
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyEventKind};

use super::protocol::ClientToServer;

const BURST_GAP: Duration = Duration::from_millis(80);

pub(super) struct Typing {
    enabled: bool,
    last_key: Option<Instant>,
    active: bool,
}

impl Typing {
    pub(super) fn new() -> Self {
        Self {
            enabled: cfg!(target_os = "linux")
                && std::env::var_os("WEAVE_LOW_LATENCY").as_deref() != Some("0".as_ref()),
            last_key: None,
            active: false,
        }
    }

    pub(super) fn observe(&mut self, message: &ClientToServer) {
        if !self.enabled {
            return;
        }
        if let ClientToServer::Input(Event::Key(key)) = message {
            if key.kind != KeyEventKind::Release {
                let now = Instant::now();
                self.active = self
                    .last_key
                    .replace(now)
                    .is_some_and(|last| now - last < BURST_GAP);
            }
        }
    }

    // Keep the same read alive across wake-ups. A partial socket frame
    // cannot be abandoned and restarted at the next byte.
    pub(super) async fn wait<F: Future>(&mut self, read: F) -> F::Output {
        if !self.active {
            return read.await;
        }
        tokio::pin!(read);
        tokio::select! {
            biased;
            result = &mut read => return result,
            _ = self.wake_during_burst() => {}
        }
        self.active = false;
        read.await
    }

    // This timer belongs to the pending read. Finishing or cancelling it
    // closes the fd. If timers are unavailable, just wait for input.
    #[cfg(target_os = "linux")]
    async fn wake_during_burst(&self) -> std::io::Result<()> {
        use nix::sys::timerfd::{ClockId, Expiration, TimerFd, TimerFlags, TimerSetTimeFlags};
        use tokio::io::{unix::AsyncFd, Interest};
        const WAKE_INTERVAL: Duration = Duration::from_millis(1);

        let timer = TimerFd::new(
            ClockId::CLOCK_MONOTONIC,
            TimerFlags::TFD_CLOEXEC | TimerFlags::TFD_NONBLOCK,
        )?;
        timer.set(
            Expiration::Interval(WAKE_INTERVAL.into()),
            TimerSetTimeFlags::empty(),
        )?;
        let timer = AsyncFd::with_interest(timer, Interest::READABLE)?;
        while self.last_key.is_some_and(|last| last.elapsed() < BURST_GAP) {
            timer
                .async_io(Interest::READABLE, |fd| fd.wait().map_err(Into::into))
                .await?;
        }
        Ok(())
    }

    #[cfg(not(target_os = "linux"))]
    async fn wake_during_burst(&self) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::protocol::{encode, read_frame};
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use tokio::io::{duplex, AsyncWriteExt};

    fn key(kind: KeyEventKind) -> ClientToServer {
        ClientToServer::Input(Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('a'),
            KeyModifiers::NONE,
            kind,
        )))
    }

    #[test]
    fn only_nearby_presses_and_repeats_start_a_burst() {
        let mut typing = Typing {
            enabled: true,
            ..Typing::new()
        };
        typing.observe(&key(KeyEventKind::Press));
        let first = typing.last_key;
        typing.observe(&key(KeyEventKind::Release));
        typing.observe(&ClientToServer::Input(Event::Paste("abc".into())));
        typing.observe(&ClientToServer::Resize { cols: 80, rows: 24 });
        assert_eq!(typing.last_key, first);
        assert!(!typing.active);

        typing.last_key = Instant::now().checked_sub(BURST_GAP);
        typing.observe(&key(KeyEventKind::Press));
        assert!(!typing.active);
        typing.observe(&key(KeyEventKind::Repeat));
        assert!(typing.active);
    }

    #[test]
    fn disabled_mode_never_tracks_keys() {
        let mut typing = Typing {
            enabled: false,
            ..Typing::new()
        };
        typing.observe(&key(KeyEventKind::Press));
        typing.observe(&key(KeyEventKind::Press));
        assert!(typing.last_key.is_none());
        assert!(!typing.active);
    }

    #[tokio::test]
    async fn an_incomplete_frame_survives_the_end_of_a_burst() -> anyhow::Result<()> {
        let mut typing = Typing {
            enabled: true,
            ..Typing::new()
        };
        let message = key(KeyEventKind::Press);
        let frame = encode(&message)?;
        let (mut tx, mut rx) = duplex(128);
        tx.write_all(&frame[..2]).await?;
        typing.observe(&message);
        typing.observe(&message);
        assert!(typing.active);

        // Start reading half a length prefix and leave it pending across
        // both the periodic wake-ups and the return to ordinary idle.
        let send_rest = async {
            tokio::time::sleep(BURST_GAP * 2).await;
            tx.write_all(&frame[2..]).await?;
            tx.shutdown().await
        };
        let (received, sent) = tokio::join!(typing.wait(read_frame(&mut rx)), send_rest);
        sent?;
        assert_eq!(received?, Some(message));
        assert!(!typing.active);
        Ok(())
    }
}
