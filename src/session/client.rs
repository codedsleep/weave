//! The thin client: owns the terminal, owns nothing else.
//!
//! It forwards input events and resizes to the session server. On Linux it
//! offers the server a separate output handle to the terminal. It still
//! writes any frames returned over the socket straight to stdout.
//! Every piece of session state —
//! panes, layout, animation — lives in the server, which is what lets the
//! client come and go.

use std::io::{self, IsTerminal, Write};
use std::path::Path;
use std::time::Duration;

use anyhow::Context;
use crossterm::event::{Event, EventStream};
use futures::StreamExt;
use tokio::io::unix::AsyncFd;
use tokio::io::Interest;
use tokio::net::UnixStream;
use tokio::signal::unix::{signal, Signal, SignalKind};
use tokio::sync::mpsc;

use super::protocol::{
    read_frame, write_frame, ClientToServer, ExitReason, ServerToClient,
};

/// How long `wv` waits for a freshly spawned server to bind its socket.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const CONNECT_POLL_INTERVAL: Duration = Duration::from_millis(20);

/// Why a client stopped rendering a session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClientOutcome {
    /// The user detached; the session is still running.
    Detached,
    /// The goto picker or `switch-client` sent this client somewhere else.
    ///
    /// Unlike every other outcome this one is not the end: the caller connects
    /// to the named session and keeps going on the same terminal.
    Switch { name: String, window: Option<u32> },
    /// The server ended the connection for the given reason.
    Exited(ExitReason),
    /// The connection dropped without a goodbye.
    ConnectionLost,
}

impl ClientOutcome {
    /// Message to print after the terminal has been restored.
    pub fn message(&self, session: &str) -> String {
        match self {
            Self::Detached => format!("[detached from {session}]"),
            // Printed only if the hop fails; a switch that lands says nothing,
            // because nothing ended.
            Self::Switch { name, .. } => format!("[could not switch to {name}]"),
            Self::Exited(reason) => format!("[{}]", reason.message()),
            Self::ConnectionLost => format!("[lost connection to {session}]"),
        }
    }
}

/// Connect to a socket, retrying until the server has bound it.
pub async fn connect(path: &Path) -> anyhow::Result<UnixStream> {
    let deadline = tokio::time::Instant::now() + CONNECT_TIMEOUT;

    loop {
        match UnixStream::connect(path).await {
            Ok(stream) => return Ok(stream),
            Err(error) => {
                if tokio::time::Instant::now() >= deadline {
                    return Err(error).with_context(|| {
                        format!("failed to connect to session socket {}", path.display())
                    });
                }
                tokio::time::sleep(CONNECT_POLL_INTERVAL).await;
            }
        }
    }
}

/// Attach to a session and render it until the user detaches or it ends.
///
/// The caller owns the [`TerminalGuard`], and so owns raw mode and the
/// alternate screen across a whole run of attachments. That is what makes
/// switching sessions seamless: this returns, the caller connects to the next
/// socket and calls it again, and the terminal is never handed back in between.
pub async fn run(mut stream: UnixStream, name: &str) -> anyhow::Result<ClientOutcome> {
    let (cols, rows) = crossterm::terminal::size().context("failed to read terminal size")?;
    let truecolor = matches!(
        std::env::var("COLORTERM").as_deref(),
        Ok("truecolor" | "24bit")
    );
    // Read here rather than in the server: this process is the one holding the
    // terminal, so its environment is the one that describes it.
    let nested = crate::input::nesting::over_ssh();

    #[cfg(target_os = "linux")]
    super::terminal::hello(&mut stream).await?;
    #[cfg(not(target_os = "linux"))]
    super::protocol::write_hello(&mut stream).await?;
    let (mut read_half, mut write_half) = stream.into_split();
    write_frame(
        &mut write_half,
        &ClientToServer::Attach {
            cols,
            rows,
            truecolor,
            nested,
        },
    )
    .await
    .context("failed to send attach handshake")?;

    let mut input = Input::open();
    let mut stdout = std::io::stdout();
    tracing::info!("attached to session {name} at {cols}x{rows}");

    // Frames are read on their own task rather than inside the `select!` below.
    // `read_frame` is not cancel-safe — half a frame consumed by a future that
    // `select!` then drops is gone for good, and the stream desyncs on the very
    // first keystroke. `Receiver::recv` is cancel-safe, so the select branch
    // reads from this channel instead. Closing it means end of stream.
    let (frames_tx, mut frames_rx) = mpsc::unbounded_channel::<anyhow::Result<ServerToClient>>();
    let reader = tokio::spawn(async move {
        loop {
            match read_frame::<_, ServerToClient>(&mut read_half).await {
                Ok(Some(message)) => {
                    if frames_tx.send(Ok(message)).is_err() {
                        return;
                    }
                }
                Ok(None) => return,
                Err(error) => {
                    let _ = frames_tx.send(Err(error));
                    return;
                }
            }
        }
    });

    let mut typing = super::typing::Typing::new();
    let result: anyhow::Result<ClientOutcome> = async {
        loop {
            tokio::select! {
                frame = frames_rx.recv() => {
                    match frame {
                        Some(Ok(ServerToClient::Frame(bytes))) => {
                            stdout.write_all(&bytes)?;
                            stdout.flush()?;
                        }
                        Some(Ok(ServerToClient::Detached)) => return Ok(ClientOutcome::Detached),
                        Some(Ok(ServerToClient::SwitchSession { name, window })) => {
                            return Ok(ClientOutcome::Switch { name, window });
                        }
                        Some(Ok(ServerToClient::Exit(reason))) => {
                            return Ok(ClientOutcome::Exited(reason));
                        }
                        Some(Ok(ServerToClient::Error(message))) => {
                            tracing::warn!("session error: {message}");
                        }
                        // An attached client has no requests in flight yet;
                        // PR 7's command prompt is the first thing to send one.
                        Some(Ok(ServerToClient::Reply { id, result })) => {
                            tracing::debug!("unexpected reply to request {id}: {result:?}");
                        }
                        Some(Err(error)) => return Err(error),
                        None => return Ok(ClientOutcome::ConnectionLost),
                    }
                }
                events = typing.wait(input.next()) => {
                    // stdin closed: nothing more can be sent, so leave the
                    // session running rather than killing its panes.
                    let Some(events) = events else {
                        return Ok(ClientOutcome::Detached);
                    };

                    for event in events {
                        match event {
                            Ok(Event::Resize(cols, rows)) => {
                                write_frame(&mut write_half, &ClientToServer::Resize { cols, rows }).await?;
                            }
                            Ok(event) => {
                                let message = ClientToServer::Input(event);
                                write_frame(&mut write_half, &message).await?;
                                typing.observe(&message);
                            }
                            Err(error) => {
                                tracing::warn!("terminal input error: {error:#}");
                            }
                        }
                    }
                }
            }
        }
    }
    .await;

    reader.abort();

    result
}

/// Where the client's keys come from.
enum Input {
    /// The terminal on stdin, waited on by the client's own loop.
    ///
    /// crossterm's stream would do the waiting on a thread of its own and
    /// wake this one when something came, which puts a second wake-up between
    /// every key and the session, and a thread that last ran a keystroke ago
    /// is slow to wake. Here the loop waits on the terminal itself. crossterm
    /// still does all the reading and all the parsing, so a key is the same
    /// event it always was.
    Terminal {
        stdin: AsyncFd<io::Stdin>,
        /// crossterm hears of a resize through a pipe of its own, which
        /// nothing here is waiting on. The same signal, heard here, says when
        /// to go and ask it.
        resized: Signal,
        /// What had already been typed when the terminal was opened. Asking
        /// crossterm anything has it read the terminal dry, so those keys
        /// are in its hands from then on and the terminal will not be heard
        /// from again on their account: they are handed over first, without
        /// waiting.
        typed_ahead: Vec<io::Result<Event>>,
    },
    /// crossterm's stream, for a terminal that is not on stdin: crossterm
    /// then opens `/dev/tty` for itself, and there is nothing here to wait on.
    Stream(EventStream),
}

impl Input {
    fn open() -> Self {
        let stdin = io::stdin();
        if !stdin.is_terminal() {
            return Self::Stream(EventStream::new());
        }

        let waited = AsyncFd::with_interest(stdin, Interest::READABLE)
            .and_then(|stdin| Ok((stdin, signal(SignalKind::window_change())?)));
        match waited {
            Ok((stdin, resized)) => {
                // Asked once before anything is waited for, which is what has
                // crossterm start listening for resizes at all.
                let typed_ahead = pending_events();
                Self::Terminal {
                    stdin,
                    resized,
                    typed_ahead,
                }
            }
            Err(error) => {
                tracing::debug!("reading the terminal through crossterm's stream: {error:#}");
                Self::Stream(EventStream::new())
            }
        }
    }

    /// Wait for input and return all of it that has arrived, or `None` once
    /// there will be no more.
    ///
    /// Safe to drop part way through, which `select!` does whenever a frame
    /// arrives first: events are only taken from crossterm on the way out.
    async fn next(&mut self) -> Option<Vec<io::Result<Event>>> {
        match self {
            Self::Stream(events) => events.next().await.map(|event| vec![event]),
            Self::Terminal {
                stdin,
                resized,
                typed_ahead,
            } => loop {
                if !typed_ahead.is_empty() {
                    return Some(std::mem::take(typed_ahead));
                }

                tokio::select! {
                    ready = stdin.readable() => match ready {
                        // Cleared after crossterm has read the terminal dry,
                        // so the next wait is for something new.
                        Ok(mut ready) => {
                            let events = pending_events();
                            ready.clear_ready();
                            if !events.is_empty() {
                                return Some(events);
                            }
                        }
                        Err(error) => return Some(vec![Err(error)]),
                    },
                    _ = resized.recv() => {
                        let events = pending_events();
                        if !events.is_empty() {
                            return Some(events);
                        }
                    }
                }
            },
        }
    }
}

/// Every event crossterm can produce without waiting.
fn pending_events() -> Vec<io::Result<Event>> {
    let mut events = Vec::new();

    loop {
        match crossterm::event::poll(Duration::ZERO) {
            Ok(true) => {
                let event = crossterm::event::read();
                let failed = event.is_err();
                events.push(event);
                if failed {
                    break;
                }
            }
            Ok(false) => break,
            Err(error) => {
                events.push(Err(error));
                break;
            }
        }
    }

    events
}

#[cfg(test)]
mod tests {
    use super::{ClientOutcome, ExitReason};

    #[test]
    fn outcome_messages_name_the_session() {
        assert_eq!(
            ClientOutcome::Detached.message("weave-1a2b3c4d"),
            "[detached from weave-1a2b3c4d]"
        );
        assert_eq!(
            ClientOutcome::Exited(ExitReason::TakenOver).message("weave-1a2b3c4d"),
            "[detached: another client attached to this session]"
        );
        assert_eq!(
            ClientOutcome::ConnectionLost.message("main"),
            "[lost connection to main]"
        );
    }
}
