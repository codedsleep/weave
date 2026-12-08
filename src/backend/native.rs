//! portable-pty backed `NativeBackend`.

use std::collections::HashMap;
use std::io::{self, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::path::PathBuf;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::thread;

use anyhow::{Context, Error};
use bytes::Bytes;
use nix::fcntl::{fcntl, FcntlArg, OFlag};
use nix::poll::{poll, PollFd, PollFlags};
use portable_pty::{native_pty_system, ChildKiller, CommandBuilder, MasterPty, PtySize};
use tokio::io::unix::AsyncFd;
use tokio::sync::mpsc;

use super::{BackendEvent, PaneBackend, PaneCommand, PaneId};

type OutputSender = mpsc::Sender<(PaneId, Bytes)>;
type EventSender = mpsc::Sender<BackendEvent>;

struct NativePane {
    master: Box<dyn MasterPty + Send>,
    /// The PTY as the event loop reads and writes it.
    pty: Arc<AsyncFd<PtyFd>>,
    /// Never written through, and kept for what dropping it does: portable-pty
    /// sends the pane's program an end-of-file on the way out.
    _writer: Box<dyn Write + Send>,
    killer: Box<dyn ChildKiller + Send + Sync>,
    /// The child's pid, kept so its working directory can be read back.
    pid: Option<u32>,
}

/// A PTY master the event loop can wait on.
///
/// A thread parked in `read` would do, and did: but then every byte a pane
/// prints wakes that thread so that it can wake the loop, and a thread that
/// last ran a keystroke ago is slow to wake. Waited on by the loop itself, a
/// pane's echo is one wake-up from the screen instead of two.
///
/// This is a descriptor of its own, duplicated from portable-pty's, so that
/// it is closed when the last task using it is done and not before. The two
/// still share one open file, so making this one non-blocking makes that one
/// non-blocking too, which is why nothing is read or written through
/// portable-pty any more.
struct PtyFd(RawFd);

impl PtyFd {
    fn open(master: &dyn MasterPty) -> Result<Self, Error> {
        let master = master
            .as_raw_fd()
            .context("the PTY has no file descriptor to wait on")?;
        // Close-on-exec, or every pane spawned after this one inherits it.
        let pty = Self(fcntl(master, FcntlArg::F_DUPFD_CLOEXEC(0))?);

        let flags = OFlag::from_bits_truncate(fcntl(pty.0, FcntlArg::F_GETFL)?);
        fcntl(pty.0, FcntlArg::F_SETFL(flags | OFlag::O_NONBLOCK))?;

        Ok(pty)
    }

    fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
        nix::unistd::read(self.0, buf).map_err(io::Error::from)
    }

    fn write(&self, data: &[u8]) -> io::Result<usize> {
        nix::unistd::write(self.0, data).map_err(io::Error::from)
    }
}

impl AsRawFd for PtyFd {
    fn as_raw_fd(&self) -> RawFd {
        self.0
    }
}

impl Drop for PtyFd {
    fn drop(&mut self) {
        let _ = nix::unistd::close(self.0);
    }
}

pub struct NativeBackend {
    panes: HashMap<PaneId, NativePane>,
    output_tx: OutputSender,
    event_tx: EventSender,
    next_id: u64,
}

impl NativeBackend {
    /// Create a backend and its output/event receivers.
    ///
    /// This constructor owns channel creation so callers cannot accidentally
    /// attach channels with mismatched capacities or lifetimes.
    pub fn new() -> (
        Self,
        mpsc::Receiver<(PaneId, Bytes)>,
        mpsc::Receiver<BackendEvent>,
    ) {
        let (output_tx, output_rx) = mpsc::channel(256);
        let (event_tx, event_rx) = mpsc::channel(64);

        (
            Self {
                panes: HashMap::new(),
                output_tx,
                event_tx,
                next_id: 1,
            },
            output_rx,
            event_rx,
        )
    }

    pub fn with_senders(output_tx: OutputSender, event_tx: EventSender) -> Self {
        Self {
            panes: HashMap::new(),
            output_tx,
            event_tx,
            next_id: 1,
        }
    }

    fn allocate_id(&mut self) -> PaneId {
        let id = PaneId(self.next_id);
        self.next_id = self.next_id.saturating_add(1);
        id
    }

    fn pty_size(cols: u16, rows: u16) -> PtySize {
        PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        }
    }

    fn command_builder(cmd: PaneCommand) -> CommandBuilder {
        let mut builder = CommandBuilder::new(cmd.program);
        builder.args(cmd.args);

        for (key, value) in cmd.env {
            builder.env(key, value);
        }

        if let Some(cwd) = cmd.cwd {
            builder.cwd(cwd);
        }

        builder
    }

    async fn send_spawn_failed(event_tx: EventSender, id: PaneId, message: String) {
        let _ = event_tx.send(BackendEvent::SpawnFailed(id, message)).await;
    }

    /// Forward everything a pane prints, until it stops.
    ///
    /// A task on the event loop's own thread, not a thread of its own; see
    /// [`PtyFd`]. That is the short way round for a pane that says a little
    /// now and then. For one that will not stop it is the long way: every
    /// read is then time the loop is not spending on what was read. So a pane
    /// found to be pouring output is read from a thread until it pauses.
    fn spawn_reader(
        id: PaneId,
        pty: Arc<AsyncFd<PtyFd>>,
        output_tx: OutputSender,
        event_tx: EventSender,
        dead: Arc<AtomicBool>,
    ) {
        tokio::spawn(async move {
            let mut buf = vec![0; READ_BYTES];
            // How many reads in a row have found output already waiting.
            let mut streak = 0;

            loop {
                if streak >= FLOOD_STREAK {
                    streak = 0;
                    let (pty, output_tx) = (Arc::clone(&pty), output_tx.clone());
                    let flood =
                        tokio::task::spawn_blocking(move || read_a_flood(id, &pty, &output_tx));
                    match flood.await {
                        Ok(Flood::Paused) => continue,
                        Ok(Flood::Unwanted) => return,
                        Ok(Flood::Ended) | Err(_) => break,
                    }
                }

                let Ok(mut ready) = pty.readable().await else {
                    break;
                };

                match ready.try_io(|pty| pty.get_ref().read(&mut buf)) {
                    // Everything there was has been read.
                    Err(_would_block) => streak = 0,
                    Ok(Err(error)) if error.kind() == io::ErrorKind::Interrupted => {}
                    // The program is gone: a PTY whose other end has closed
                    // reads as an error, not as an end of file.
                    Ok(Ok(0) | Err(_)) => break,
                    Ok(Ok(count)) => {
                        streak += 1;
                        let output = (id, Bytes::copy_from_slice(&buf[..count]));
                        if output_tx.send(output).await.is_err() {
                            return;
                        }
                    }
                }
            }

            if !dead.swap(true, Ordering::SeqCst) {
                let _ = event_tx.send(BackendEvent::PaneDied(id)).await;
            }
        });
    }
}

/// How much of a pane's output is read at a time.
const READ_BYTES: usize = 8192;

/// How many reads in a row have to find output waiting before a pane counts
/// as flooding. A keystroke's echo is one read, and a screenful a handful.
const FLOOD_STREAK: usize = 16;

/// How long a flooding pane may say nothing before it is taken to have
/// stopped, in milliseconds. Long enough that a program drawing in bursts
/// stays on the thread between them, and short enough that the thread is out
/// of the way again before anyone types.
const FLOOD_PAUSE_MS: i32 = 20;

/// How a spell of reading a flooding pane from a thread ended.
enum Flood {
    /// The pane went quiet, and the event loop reads it again.
    Paused,
    /// The pane's program is gone.
    Ended,
    /// Nobody is taking the output any more.
    Unwanted,
}

/// Read a pane that is pouring output, on this thread, until it pauses.
///
/// Only ever run while the task that normally reads the pane waits for this
/// to return, so there is one reader at a time and the output stays in order.
fn read_a_flood(id: PaneId, pty: &AsyncFd<PtyFd>, output_tx: &OutputSender) -> Flood {
    let mut buf = vec![0; READ_BYTES];

    loop {
        match pty.get_ref().read(&mut buf) {
            Ok(0) => return Flood::Ended,
            Ok(count) => {
                let output = (id, Bytes::copy_from_slice(&buf[..count]));
                if output_tx.blocking_send(output).is_err() {
                    return Flood::Unwanted;
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                let mut waiting = [PollFd::new(pty.as_raw_fd(), PollFlags::POLLIN)];
                match poll(&mut waiting, FLOOD_PAUSE_MS) {
                    Ok(0) => return Flood::Paused,
                    // More output, or a hang-up the next read will report.
                    Ok(_) | Err(nix::errno::Errno::EINTR) => {}
                    Err(_) => return Flood::Ended,
                }
            }
            Err(_) => return Flood::Ended,
        }
    }
}

#[async_trait::async_trait]
impl PaneBackend for NativeBackend {
    async fn spawn(&mut self, cmd: PaneCommand) -> Result<PaneId, Error> {
        let id = self.allocate_id();
        let pty_system = native_pty_system();
        let pair = match pty_system.openpty(Self::pty_size(80, 24)) {
            Ok(pair) => pair,
            Err(error) => {
                Self::send_spawn_failed(self.event_tx.clone(), id, error.to_string()).await;
                return Err(error);
            }
        };

        let mut child = match pair.slave.spawn_command(Self::command_builder(cmd)) {
            Ok(child) => child,
            Err(error) => {
                Self::send_spawn_failed(self.event_tx.clone(), id, error.to_string()).await;
                return Err(error);
            }
        };
        drop(pair.slave);

        // Before the writer below, which is what puts portable-pty's own
        // descriptor to use.
        let pty = match PtyFd::open(pair.master.as_ref())
            .and_then(|pty| AsyncFd::new(pty).context("the PTY cannot be waited on"))
        {
            Ok(pty) => Arc::new(pty),
            Err(error) => {
                Self::send_spawn_failed(self.event_tx.clone(), id, error.to_string()).await;
                return Err(error);
            }
        };

        let writer = match pair.master.take_writer() {
            Ok(writer) => writer,
            Err(error) => {
                Self::send_spawn_failed(self.event_tx.clone(), id, error.to_string()).await;
                return Err(error);
            }
        };

        let killer = child.clone_killer();
        // Read the pid before the child moves into the waiter thread.
        let pid = child.process_id();
        let dead = Arc::new(AtomicBool::new(false));
        Self::spawn_reader(
            id,
            Arc::clone(&pty),
            self.output_tx.clone(),
            self.event_tx.clone(),
            Arc::clone(&dead),
        );

        spawn_waiter(id, self.event_tx.clone(), Arc::clone(&dead), move || {
            let _ = child.wait();
        });

        self.panes.insert(
            id,
            NativePane {
                master: pair.master,
                pty,
                _writer: writer,
                killer,
                pid,
            },
        );

        Ok(id)
    }

    async fn write(&mut self, id: PaneId, data: &[u8]) -> Result<(), Error> {
        let pty = self
            .panes
            .get(&id)
            .map(|pane| Arc::clone(&pane.pty))
            .with_context(|| format!("unknown pane id {id:?}"))?;

        let mut rest = data;
        while !rest.is_empty() {
            // Written straight away, without asking whether there is room:
            // there nearly always is, and asking first would put a turn of
            // the event loop between a key and the program it is for.
            match pty.get_ref().write(rest) {
                Ok(written) => rest = &rest[written..],
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                // The program is not reading and its input queue is full.
                // Waiting here holds up the loop exactly as a blocking write
                // did, and for as long, but leaves the tasks reading the
                // panes' output running, which is what the program is most
                // likely stuck behind.
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    let mut ready = pty.writable().await?;
                    match ready.try_io(|pty| pty.get_ref().write(rest)) {
                        Ok(written) => rest = &rest[written?..],
                        Err(_would_block) => {}
                    }
                }
                Err(error) => return Err(error.into()),
            }
        }

        Ok(())
    }

    async fn resize(&mut self, id: PaneId, cols: u16, rows: u16) -> Result<(), Error> {
        let pane = self
            .panes
            .get(&id)
            .with_context(|| format!("unknown pane id {id:?}"))?;
        pane.master.resize(Self::pty_size(cols, rows))
    }

    async fn kill(&mut self, id: PaneId) -> Result<(), Error> {
        let mut pane = self
            .panes
            .remove(&id)
            .with_context(|| format!("unknown pane id {id:?}"))?;
        pane.killer.kill()?;

        Ok(())
    }

    /// Read the pane process's name from `/proc/<pid>/comm`.
    async fn pane_process_name(&mut self, pane: PaneId) -> Result<Option<String>, Error> {
        let Some(pid) = self.panes.get(&pane).and_then(|pane| pane.pid) else {
            return Ok(None);
        };

        match std::fs::read_to_string(format!("/proc/{pid}/comm")) {
            Ok(name) => Ok(Some(name.trim_end().to_owned())),
            Err(error) => {
                tracing::debug!("could not read command of pane {pane:?} (pid {pid}): {error}");
                Ok(None)
            }
        }
    }

    /// Read the pane's foreground job from `/proc/<pid>/stat`.
    ///
    /// Field 8 of the shell's stat line is `tpgid`: the process group the
    /// kernel currently gives the terminal's input to. That is the job running
    /// in the pane, which is the one worth naming — `/proc/<pid>/comm` only
    /// ever says `fish`.
    async fn pane_foreground_names(&mut self, pane: PaneId) -> Result<Vec<String>, Error> {
        let Some(pid) = self.panes.get(&pane).and_then(|pane| pane.pid) else {
            return Ok(Vec::new());
        };

        let stat = match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            Ok(stat) => stat,
            Err(error) => {
                tracing::debug!("could not read stat of pane {pane:?} (pid {pid}): {error}");
                return Ok(Vec::new());
            }
        };

        let Some(tpgid) = foreground_pgid(&stat) else {
            return Ok(Vec::new());
        };

        Ok(foreground_group_names(tpgid))
    }

    /// Read a pane's working directory from `/proc/<pid>/cwd`.
    ///
    /// This is the shell's own cwd, so a new pane opens wherever the focused
    /// pane has `cd`-ed to, which is what tmux does and what people expect.
    /// Any failure — the process just exited, `/proc` not mounted — is a
    /// `None` rather than an error: it only costs the caller a fallback.
    async fn pane_cwd(&mut self, pane: PaneId) -> Result<Option<PathBuf>, Error> {
        let Some(pid) = self.panes.get(&pane).and_then(|pane| pane.pid) else {
            return Ok(None);
        };

        match std::fs::read_link(format!("/proc/{pid}/cwd")) {
            Ok(cwd) => Ok(Some(cwd)),
            Err(error) => {
                tracing::debug!("could not read cwd of pane {pane:?} (pid {pid}): {error}");
                Ok(None)
            }
        }
    }
}

/// Pull `tpgid` out of a `/proc/<pid>/stat` line.
///
/// The second field is the executable name in parentheses and may itself
/// contain spaces and parentheses, so the fields are counted from the last
/// `)` rather than split from the start. After it come state, ppid, pgrp,
/// session, `tty_nr`, tpgid — `tpgid` sixth.
fn foreground_pgid(stat: &str) -> Option<i32> {
    let rest = &stat[stat.rfind(')')? + 1..];
    let tpgid: i32 = rest.split_whitespace().nth(5)?.parse().ok()?;

    // -1 means the terminal has no foreground process group at all.
    (tpgid > 0).then_some(tpgid)
}

/// Pull `pgrp` out of a `/proc/<pid>/stat` line.
///
/// Counted from the last `)` for the same reason as `tpgid`, and third after
/// it: state, ppid, pgrp.
fn process_group(stat: &str) -> Option<i32> {
    let rest = &stat[stat.rfind(')')? + 1..];

    rest.split_whitespace().nth(2)?.parse().ok()
}

/// How deep below the group leader the foreground scan looks, and how many
/// commands it will name.
///
/// A wrapper shell puts the real job one level down, and a launcher one below
/// that. Deeper than this is the job's own work — the subprocesses a build or
/// an agent spawns — which the pane is not meaningfully "running".
const FOREGROUND_MAX_DEPTH: usize = 4;
const FOREGROUND_MAX_NAMES: usize = 16;

/// Every command in the foreground process group, leader first.
///
/// The leader alone is not enough: a shell running `fish -c claude` does no job
/// control, so it never hands the terminal to the agent. The group stays the
/// shell's, the leader stays `fish`, and the agent sits below it in that same
/// group — invisible to anything that reads only `/proc/<tpgid>/comm`. Walking
/// the leader's children finds it.
///
/// The walk stays inside the group, so a pane's background jobs are not named,
/// and a child that has left the group takes its descendants out of the walk
/// with it. Children come from `/proc/<pid>/task/<pid>/children`, which is the
/// main thread's — a job spawned from some other thread of the shell is missed,
/// which no shell does.
fn foreground_group_names(leader: i32) -> Vec<String> {
    let mut names = Vec::new();
    let mut frontier = vec![leader];

    for _ in 0..=FOREGROUND_MAX_DEPTH {
        if frontier.is_empty() || names.len() >= FOREGROUND_MAX_NAMES {
            break;
        }

        let mut next = Vec::new();
        for pid in frontier {
            // Read fresh rather than trusting the parent's view: the walk races
            // processes starting and exiting, and a stale answer names a job
            // that is no longer the pane's.
            if !in_group(pid, leader) {
                continue;
            }
            if let Some(name) = comm(pid) {
                names.push(name);
            }
            if names.len() >= FOREGROUND_MAX_NAMES {
                break;
            }
            next.extend(children(pid));
        }
        frontier = next;
    }

    names
}

/// A process's name, or `None` if it exited mid-walk.
fn comm(pid: i32) -> Option<String> {
    std::fs::read_to_string(format!("/proc/{pid}/comm"))
        .ok()
        .map(|name| name.trim_end().to_owned())
}

/// Whether a process is still in `group`.
fn in_group(pid: i32, group: i32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .and_then(|stat| process_group(&stat))
        == Some(group)
}

/// A process's direct children.
fn children(pid: i32) -> Vec<i32> {
    std::fs::read_to_string(format!("/proc/{pid}/task/{pid}/children"))
        .map(|list| {
            list.split_whitespace()
                .filter_map(|pid| pid.parse().ok())
                .collect()
        })
        .unwrap_or_default()
}

fn emit_pane_died(id: PaneId, event_tx: &EventSender, dead: &AtomicBool) {
    if !dead.swap(true, Ordering::SeqCst) {
        let _ = event_tx.blocking_send(BackendEvent::PaneDied(id));
    }
}

fn spawn_waiter<F>(id: PaneId, event_tx: EventSender, dead: Arc<AtomicBool>, wait: F)
where
    F: FnOnce() + Send + 'static,
{
    thread::spawn(move || {
        wait();
        emit_pane_died(id, &event_tx, &dead);
    });
}

#[cfg(test)]
mod tests {
    use super::{foreground_pgid, process_group};

    /// A real line, trimmed to the fields that matter.
    #[test]
    fn reads_tpgid_from_a_stat_line() {
        let stat = "1234 (fish) S 1 1234 1234 34816 5678 4194304 0 0";

        assert_eq!(foreground_pgid(stat), Some(5678));
    }

    #[test]
    fn reads_pgrp_from_a_stat_line() {
        let stat = "1234 (fish) S 1 4321 1234 34816 5678 4194304 0 0";

        assert_eq!(process_group(stat), Some(4321));
    }

    /// The same escaping problem as `tpgid`, and the same fix.
    #[test]
    fn a_command_containing_parens_does_not_shift_the_pgrp_field() {
        let stat = "1234 (od) ) (weird) S 1 4321 1234 34816 5678 4194304 0 0";

        assert_eq!(process_group(stat), Some(4321));
    }

    #[test]
    fn a_truncated_stat_line_has_no_pgrp() {
        assert_eq!(process_group("1234 (fish) S 1"), None);
        assert_eq!(process_group("garbage"), None);
    }

    /// The comm field is not escaped, so a process named `a ) b` would break
    /// any parser that split from the left.
    #[test]
    fn a_command_containing_spaces_and_parens_does_not_shift_the_fields() {
        let stat = "1234 (od) ) (weird) S 1 1234 1234 34816 5678 4194304 0 0";

        assert_eq!(foreground_pgid(stat), Some(5678));
    }

    #[test]
    fn no_foreground_process_group_is_none() {
        let stat = "1234 (fish) S 1 1234 1234 34816 -1 4194304 0 0";

        assert_eq!(foreground_pgid(stat), None);
    }

    #[test]
    fn a_truncated_stat_line_is_none() {
        assert_eq!(foreground_pgid("1234 (fish) S 1"), None);
        assert_eq!(foreground_pgid("nonsense"), None);
    }
}
