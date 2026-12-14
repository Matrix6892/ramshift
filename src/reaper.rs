#![forbid(unsafe_code)]

use crate::Result;
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    io::Errno,
    process::{
        Pid, PidfdFlags, Signal, WaitOptions, kill_process_group, pidfd_open, pidfd_send_signal,
        set_child_subreaper, wait,
    },
};
use signal_hook::{
    consts::{SIGCHLD, SIGHUP, SIGINT, SIGTERM},
    flag,
    iterator::{backend::SignalDelivery, exfiltrator::SignalOnly},
};
use std::{
    collections::HashSet,
    fs, io,
    os::fd::OwnedFd,
    os::unix::net::UnixStream,
    os::unix::process::{CommandExt, ExitStatusExt},
    process::Command,
    sync::{Arc, atomic::AtomicBool},
    thread,
    time::{Duration, Instant},
};

const GRACE: Duration = Duration::from_secs(1);
const RESCAN: Duration = Duration::from_millis(10);

struct Shutdown {
    deadline: Instant,
    terminated: HashSet<Pid>,
}

impl Shutdown {
    fn new(grace: Duration) -> Self {
        Self {
            deadline: Instant::now() + grace,
            terminated: HashSet::new(),
        }
    }

    fn remaining(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }

    fn signal_children(&mut self, leader: Option<Pid>) -> Result<()> {
        let signal = if self.remaining().is_zero() {
            Signal::KILL
        } else {
            Signal::TERM
        };
        // This CLI thread is the only waiter. A listed child keeps its PID until we reap it.
        for raw in fs::read_to_string("/proc/thread-self/children")?.split_whitespace() {
            let pid = Pid::from_raw(raw.parse()?).ok_or("invalid child PID")?;
            if Some(pid) == leader || signal == Signal::TERM && !self.terminated.insert(pid) {
                continue;
            }
            if_present(
                pidfd_open(pid, PidfdFlags::empty()).and_then(|fd| pidfd_send_signal(fd, signal)),
            )?;
        }
        Ok(())
    }

    fn reap(mut self) -> Result<()> {
        loop {
            match wait(WaitOptions::NOHANG) {
                Ok(Some((pid, _))) => {
                    self.terminated.remove(&pid);
                }
                Ok(None) => {
                    // A scan can miss a child as the tree changes. Only ECHILD proves it is empty.
                    self.signal_children(None)?;
                    let remaining = self.remaining();
                    thread::sleep(if remaining.is_zero() {
                        RESCAN
                    } else {
                        remaining.min(RESCAN)
                    });
                }
                Err(Errno::CHILD) => return Ok(()),
                Err(Errno::INTR) => continue,
                Err(error) => return Err(error.into()),
            }
        }
    }
}

fn if_present(result: rustix::io::Result<()>) -> rustix::io::Result<()> {
    match result {
        Err(Errno::SRCH) => Ok(()),
        result => result,
    }
}

fn wait_events(fds: &mut [PollFd<'_>], limit: Duration) -> Result<bool> {
    let deadline = Instant::now() + limit;
    loop {
        let remaining = Timespec::try_from(deadline.saturating_duration_since(Instant::now()))?;
        match poll(fds, Some(&remaining)) {
            Ok(ready) => return Ok(ready > 0),
            Err(Errno::INTR) => continue,
            Err(error) => return Err(error.into()),
        }
    }
}

type Interrupts = SignalDelivery<UnixStream, SignalOnly>;

fn stop_request(
    leader: &OwnedFd,
    signals: &mut Interrupts,
    limit: Duration,
) -> Result<Option<(Signal, u8)>> {
    let deadline = Instant::now() + limit;
    loop {
        let mut events = [
            PollFd::new(leader, PollFlags::IN),
            PollFd::new(signals.get_read(), PollFlags::IN),
        ];
        if !wait_events(
            &mut events,
            deadline.saturating_duration_since(Instant::now()),
        )? {
            return Ok(Some((Signal::TERM, 124)));
        }
        let [leader_event, _] = events;
        if !leader_event.revents().is_empty() {
            return Ok(None);
        }
        if let Some(number) = signals.pending().next() {
            return Ok(Some((
                Signal::from_named_raw(number).ok_or("unexpected signal")?,
                u8::try_from(128 + number)?,
            )));
        }
    }
}

fn monitor(
    pid: Pid,
    limit: Duration,
    signals: &mut Interrupts,
    cleanup: &mut Option<Shutdown>,
) -> Result<Option<u8>> {
    let leader = pidfd_open(pid, PidfdFlags::empty())?;
    let Some((signal, code)) = stop_request(&leader, signals, limit)? else {
        return Ok(None);
    };

    let shutdown = cleanup.insert(Shutdown::new(GRACE));
    // Keep the leader waitable until group signaling completes so its PGID cannot be recycled.
    if_present(kill_process_group(pid, signal))?;
    loop {
        shutdown.signal_children(Some(pid))?;
        let remaining = shutdown.remaining();
        if wait_events(
            &mut [PollFd::new(&leader, PollFlags::IN)],
            remaining.min(RESCAN),
        )? {
            return Ok(Some(code));
        }
        if remaining.is_zero() {
            if_present(kill_process_group(pid, Signal::KILL))?;
            if_present(pidfd_send_signal(&leader, Signal::KILL))?;
            return Ok(Some(137));
        }
    }
}

pub(super) fn run(mut command: Command, limit: Duration) -> Result<u8> {
    set_child_subreaper(Pid::from_raw(1))?;
    let (reader, writer) = UnixStream::pair()?;
    let mut signals = Interrupts::with_pipe(reader, writer, SignalOnly, [SIGINT, SIGTERM, SIGHUP])?;
    // A caller can exec the CLI with SIGCHLD ignored. Install a handler to keep children waitable.
    flag::register(SIGCHLD, Arc::new(AtomicBool::new(false)))?;
    let mut child = match command.process_group(0).spawn() {
        Ok(child) => child,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            eprintln!("could not launch {:?}: {error}", command.get_program());
            return Ok(127);
        }
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            eprintln!("could not launch {:?}: {error}", command.get_program());
            return Ok(126);
        }
        Err(error) => return Err(error.into()),
    };
    let pid = Pid::from_child(&child);
    let mut cleanup = None;
    let result = monitor(pid, limit, &mut signals, &mut cleanup);
    if result.is_err() {
        // A failed supervision syscall must not leave a successfully spawned command running.
        if let Err(error) = if_present(kill_process_group(pid, Signal::KILL)) {
            eprintln!("could not stop child process group: {error}");
        }
        child.kill()?;
        cleanup = Some(Shutdown::new(Duration::ZERO));
    }
    let status = child.wait();
    cleanup.unwrap_or_else(|| Shutdown::new(GRACE)).reap()?;
    let timed_out = result?;
    let status = status?;
    if let Some(code) = timed_out {
        return Ok(code);
    }
    let code = status
        .code()
        .or_else(|| status.signal().map(|signal| 128 + signal));
    Ok(code.ok_or("unknown child exit status")?.try_into()?)
}
