//! Pure-POSIX non-blocking PTY driver (`posix_openpt` / `grantpt` / `unlockpt` / `fork` / `execve`)
//! multiplexed on a single shared `poll(2)` I/O reactor with zero-copy coalesced read batches.

use std::collections::{HashMap, VecDeque};
use std::ffi::{CStr, CString};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::{PtyCallbacks, PtyError, PtySize, PtySpawnConfig};

/// Global lock around `ptsname(3)` because its returned static buffer is not guaranteed
/// thread-safe across all POSIX implementations.
static PTSNAME_LOCK: Mutex<()> = Mutex::new(());

/// Maximum bytes drained per PTY per reactor turn before yielding to other sessions / UI.
const MAX_READ_BATCH_BYTES: usize = 512 * 1024;
/// Maximum wall-clock time spent draining a single PTY per reactor turn.
const MAX_READ_DRAIN_BUDGET: Duration = Duration::from_millis(2);
/// Delay before escalating a host-terminated child process from `SIGHUP` to `SIGKILL`.
const REAP_SIGKILL_DELAY: Duration = Duration::from_millis(200);
/// Hard cap on how long the reactor polls a stubborn child after `SIGKILL`.
const REAP_MAX_WAIT: Duration = Duration::from_millis(500);

static NEXT_SESSION_ID: AtomicU64 = AtomicU64::new(1);
static SHARED_REACTOR: OnceLock<UnixPtyReactor> = OnceLock::new();

struct RunningState {
    session_id: u64,
    master_fd: Arc<OwnedFd>,
    pid: libc::pid_t,
}

/// Non-blocking POSIX pseudoterminal (PTY) driver multiplexed onto a shared `poll(2)` reactor.
pub struct PtyProcess {
    state: Mutex<Option<RunningState>>,
    running: Arc<AtomicBool>,
    child_pid: AtomicI32,
}

impl Default for PtyProcess {
    fn default() -> Self {
        Self::new()
    }
}

impl PtyProcess {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(None),
            running: Arc::new(AtomicBool::new(false)),
            child_pid: AtomicI32::new(-1),
        }
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::Acquire)
    }

    pub fn child_pid(&self) -> i32 {
        self.child_pid.load(Ordering::Acquire)
    }

    /// Returns the executable path / leading argv tokens of the PTY's current
    /// foreground process group (e.g. `["node", "/opt/homebrew/bin/claude"]`),
    /// or an empty `Vec` if unavailable on this platform or when not running.
    pub fn foreground_process_args(&self) -> Vec<String> {
        let fg_pgid = {
            let Ok(guard) = self.state.lock() else {
                return Vec::new();
            };
            let Some(ref st) = *guard else {
                return Vec::new();
            };
            // SAFETY: `st.master_fd` is a valid open PTY master file descriptor.
            let pgid = unsafe { libc::tcgetpgrp(st.master_fd.as_raw_fd()) };
            if pgid > 0 { pgid } else { st.pid }
        };
        if fg_pgid <= 0 {
            return Vec::new();
        }
        process_args_for_pid(fg_pgid)
    }

    /// Returns the live working directory of the PTY's foreground process (or
    /// child shell) when discoverable by the OS (macOS / Linux), or `None` if
    /// unavailable, not running, or the forked child has not yet completed
    /// `chdir` + `execve`.
    pub fn child_cwd(&self) -> Option<PathBuf> {
        let (fg_pgid, root_pid) = {
            let guard = self.state.lock().ok()?;
            let st = (*guard).as_ref()?;
            // SAFETY: `st.master_fd` is a valid open PTY master file descriptor.
            let pgid = unsafe { libc::tcgetpgrp(st.master_fd.as_raw_fd()) };
            (pgid, st.pid)
        };
        if root_pid <= 0 || is_pre_exec_fork(root_pid) {
            return None;
        }
        if fg_pgid > 0
            && let Some(dir) = process_cwd_for_pid(fg_pgid)
        {
            return Some(dir);
        }
        process_cwd_for_pid(root_pid)
    }

    /// Spawns the configured command attached to a fresh POSIX PTY.
    pub fn start(&self, config: &PtySpawnConfig, callbacks: PtyCallbacks) -> Result<(), PtyError> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| PtyError::Message("PTY state lock poisoned".into()))?;
        if guard.is_some() {
            return Ok(());
        }

        // Open master PTY fd.
        // SAFETY: `posix_openpt` has no pointer preconditions.
        let master_raw = unsafe { libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY) };
        if master_raw < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        // SAFETY: `master_raw` is a newly opened valid file descriptor.
        let master_fd = unsafe { OwnedFd::from_raw_fd(master_raw) };
        set_cloexec(master_fd.as_raw_fd());

        // SAFETY: `master_fd` is a valid PTY master descriptor.
        if unsafe { libc::grantpt(master_fd.as_raw_fd()) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        // SAFETY: `master_fd` is a valid PTY master descriptor.
        if unsafe { libc::unlockpt(master_fd.as_raw_fd()) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }

        let slave_path = {
            let _pts_guard = PTSNAME_LOCK
                .lock()
                .map_err(|_| PtyError::Message("ptsname lock poisoned".into()))?;
            // SAFETY: `ptsname` is serialized by `PTSNAME_LOCK` and `master_fd` is valid.
            let ptr = unsafe { libc::ptsname(master_fd.as_raw_fd()) };
            if ptr.is_null() {
                return Err(std::io::Error::last_os_error().into());
            }
            // SAFETY: `ptr` is a non-null NUL-terminated string valid until the next `ptsname`.
            unsafe { CStr::from_ptr(ptr) }.to_owned()
        };

        // Open slave PTY fd before fork so failures report cleanly in the parent.
        // SAFETY: `slave_path` is a valid NUL-terminated path returned by `ptsname`.
        let slave_raw = unsafe { libc::open(slave_path.as_ptr(), libc::O_RDWR | libc::O_NOCTTY) };
        if slave_raw < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        // SAFETY: `slave_raw` is a newly opened valid file descriptor.
        let slave_fd = unsafe { OwnedFd::from_raw_fd(slave_raw) };

        // Apply initial window size before spawning child.
        set_winsize(master_fd.as_raw_fd(), config.size);

        // Merge environment & pre-allocate all C strings BEFORE `fork()` so the child does zero
        // heap allocations (strictly async-signal-safe).
        let merged_env = config.merged_environment();

        let resolved_exec = resolve_executable(&config.executable, merged_env.get("PATH"));
        let c_exec = CString::new(resolved_exec.as_os_str().as_encoded_bytes())
            .map_err(|_| PtyError::Message("executable path contains NUL byte".into()))?;
        let c_cwd = match &config.working_directory {
            Some(dir) => Some(
                CString::new(dir.as_os_str().as_encoded_bytes())
                    .map_err(|_| PtyError::Message("working directory contains NUL byte".into()))?,
            ),
            None => None,
        };

        let mut c_args = Vec::with_capacity(1 + config.arguments.len());
        c_args.push(
            CString::new(config.executable.as_bytes())
                .map_err(|_| PtyError::Message("executable contains NUL byte".into()))?,
        );
        for arg in &config.arguments {
            c_args.push(
                CString::new(arg.as_bytes())
                    .map_err(|_| PtyError::Message("argument contains NUL byte".into()))?,
            );
        }
        let mut argv_ptrs: Vec<*const libc::c_char> = c_args.iter().map(|s| s.as_ptr()).collect();
        argv_ptrs.push(std::ptr::null());

        let mut c_envs = Vec::with_capacity(merged_env.len());
        for (k, v) in &merged_env {
            if let Ok(entry) = CString::new(format!("{k}={v}")) {
                c_envs.push(entry);
            }
        }
        let mut envp_ptrs: Vec<*const libc::c_char> = c_envs.iter().map(|s| s.as_ptr()).collect();
        envp_ptrs.push(std::ptr::null());

        // Ensure the shared reactor is initialized before `fork()` so any pipe fds it owns
        // have `FD_CLOEXEC` set and never fail post-fork.
        let reactor = UnixPtyReactor::global()?;

        let master_raw_fd = master_fd.as_raw_fd();
        let slave_raw_fd = slave_fd.as_raw_fd();

        // SAFETY: All allocations (`c_exec`, `c_cwd`, `argv_ptrs`, `envp_ptrs`) are prepared
        // beforehand; the child branch calls only async-signal-safe POSIX functions before
        // `execve` / `_exit`.
        let pid = unsafe { libc::fork() };
        if pid < 0 {
            return Err(std::io::Error::last_os_error().into());
        }

        if pid == 0 {
            // Child process: strictly async-signal-safe POSIX calls only.
            // SAFETY: Valid fds and pre-allocated NUL-terminated C strings.
            unsafe {
                libc::close(master_raw_fd);

                libc::setsid();
                libc::ioctl(slave_raw_fd, libc::TIOCSCTTY as _, 0 as libc::c_int);

                libc::dup2(slave_raw_fd, 0);
                libc::dup2(slave_raw_fd, 1);
                libc::dup2(slave_raw_fd, 2);
                if slave_raw_fd > 2 {
                    libc::close(slave_raw_fd);
                }

                // Restore default signal handlers for the child process.
                for &sig in &[
                    libc::SIGPIPE,
                    libc::SIGINT,
                    libc::SIGQUIT,
                    libc::SIGTSTP,
                    libc::SIGTTIN,
                    libc::SIGTTOU,
                    libc::SIGCHLD,
                ] {
                    libc::signal(sig, libc::SIG_DFL);
                }

                if let Some(ref cwd) = c_cwd {
                    libc::chdir(cwd.as_ptr());
                }

                libc::execve(c_exec.as_ptr(), argv_ptrs.as_ptr(), envp_ptrs.as_ptr());
                libc::_exit(127);
            }
        }

        // Parent process: close slave fd and configure master fd non-blocking.
        drop(slave_fd);
        set_nonblocking(master_fd.as_raw_fd());

        let master_arc = Arc::new(master_fd);
        let session_id = NEXT_SESSION_ID.fetch_add(1, Ordering::Relaxed);
        self.running.store(true, Ordering::Release);
        self.child_pid.store(pid, Ordering::Release);

        reactor.send(ReactorCmd::Register(SessionEntry {
            id: session_id,
            master_fd: Arc::clone(&master_arc),
            pid,
            running: Arc::clone(&self.running),
            callbacks,
            write_queue: VecDeque::new(),
            write_offset: 0,
        }));

        *guard = Some(RunningState {
            session_id,
            master_fd: master_arc,
            pid,
        });
        Ok(())
    }

    /// Writes bytes asynchronously to the PTY master without blocking the caller.
    pub fn write(&self, bytes: Vec<u8>) {
        if bytes.is_empty() {
            return;
        }
        let session_id = {
            let Ok(guard) = self.state.lock() else {
                return;
            };
            let Some(ref st) = *guard else {
                return;
            };
            st.session_id
        };
        if let Some(reactor) = SHARED_REACTOR.get() {
            reactor.send(ReactorCmd::Write {
                id: session_id,
                bytes,
            });
        }
    }

    /// Updates the PTY window size (`TIOCSWINSZ`), delivering `SIGWINCH` to the foreground group.
    pub fn resize(&self, size: PtySize) {
        if let Ok(guard) = self.state.lock()
            && let Some(ref st) = *guard
        {
            set_winsize(st.master_fd.as_raw_fd(), size);
        }
    }

    /// Sends a POSIX signal (e.g. `SIGINT`, `SIGTERM`, `SIGHUP`) to the child process group.
    pub fn send_signal(&self, signal: i32) -> bool {
        let pid = self.child_pid.load(Ordering::Acquire);
        if !self.is_running() || pid <= 0 {
            return false;
        }
        // SAFETY: `pid` is a valid positive child process ID; `-pid` targets its session/group.
        unsafe { libc::kill(-pid, signal) == 0 || libc::kill(pid, signal) == 0 }
    }

    /// Terminates the child process group and unregisters the PTY from the shared reactor.
    pub fn terminate(&self) {
        let taken = self.state.lock().ok().and_then(|mut g| g.take());
        let was_running = self.running.swap(false, Ordering::AcqRel);
        self.child_pid.store(-1, Ordering::Release);

        if let Some(st) = taken {
            if was_running && st.pid > 0 {
                // SAFETY: `st.pid` is a valid child process ID; send SIGHUP to its process group
                // and attempt a non-blocking reap.
                unsafe {
                    if libc::kill(-st.pid, libc::SIGHUP) != 0 {
                        libc::kill(st.pid, libc::SIGHUP);
                    }
                    let mut status: libc::c_int = 0;
                    libc::waitpid(st.pid, &mut status, libc::WNOHANG);
                }
            }
            if let Some(reactor) = SHARED_REACTOR.get() {
                reactor.send(ReactorCmd::Terminate { id: st.session_id });
            }
        }
    }
}

impl Drop for PtyProcess {
    fn drop(&mut self) {
        self.terminate();
    }
}

struct SessionEntry {
    id: u64,
    master_fd: Arc<OwnedFd>,
    pid: libc::pid_t,
    running: Arc<AtomicBool>,
    callbacks: PtyCallbacks,
    write_queue: VecDeque<Vec<u8>>,
    write_offset: usize,
}

enum ReactorCmd {
    Register(SessionEntry),
    Write { id: u64, bytes: Vec<u8> },
    Terminate { id: u64 },
}

struct PendingReap {
    pid: libc::pid_t,
    escalate_kill: bool,
    sigkill_sent: bool,
    started_at: Instant,
    running: Arc<AtomicBool>,
    on_exit: Option<Box<dyn Fn(i32) + Send + Sync>>,
}

struct UnixPtyReactor {
    wake_wr: OwnedFd,
    commands: Arc<Mutex<Vec<ReactorCmd>>>,
}

impl UnixPtyReactor {
    fn global() -> Result<&'static Self, PtyError> {
        if let Some(existing) = SHARED_REACTOR.get() {
            return Ok(existing);
        }
        let (wake_rd, wake_wr) = create_pipe()?;
        set_cloexec(wake_rd.as_raw_fd());
        set_cloexec(wake_wr.as_raw_fd());
        set_nonblocking(wake_rd.as_raw_fd());
        set_nonblocking(wake_wr.as_raw_fd());

        let commands = Arc::new(Mutex::new(Vec::<ReactorCmd>::new()));
        let reactor_cmds = Arc::clone(&commands);
        let reactor = Self { wake_wr, commands };

        if SHARED_REACTOR.set(reactor).is_ok() {
            let _ = std::thread::Builder::new()
                .name("rustty-pty-reactor".to_string())
                .spawn(move || {
                    reactor_loop(wake_rd, reactor_cmds);
                });
        }
        Ok(SHARED_REACTOR.get().expect("reactor initialized"))
    }

    fn send(&self, cmd: ReactorCmd) {
        if let Ok(mut q) = self.commands.lock() {
            q.push(cmd);
        }
        let b = [1u8];
        // SAFETY: `wake_wr` is a valid non-blocking pipe write descriptor.
        unsafe {
            libc::write(self.wake_wr.as_raw_fd(), b.as_ptr().cast(), 1);
        }
    }
}

fn reactor_loop(wake_rd: OwnedFd, commands: Arc<Mutex<Vec<ReactorCmd>>>) {
    let mut sessions: HashMap<u64, SessionEntry> = HashMap::new();
    let mut pending_reaps: Vec<PendingReap> = Vec::new();
    let mut read_buf = vec![0u8; MAX_READ_BATCH_BYTES];
    let mut pfds: Vec<libc::pollfd> = Vec::new();
    let mut poll_ids: Vec<u64> = Vec::new();

    loop {
        drain_commands(&commands, &mut sessions, &mut pending_reaps);
        poll_pending_reaps(&mut pending_reaps);

        pfds.clear();
        poll_ids.clear();
        pfds.push(libc::pollfd {
            fd: wake_rd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        });
        for (&id, entry) in &sessions {
            let mut events = libc::POLLIN;
            if !entry.write_queue.is_empty() {
                events |= libc::POLLOUT;
            }
            pfds.push(libc::pollfd {
                fd: entry.master_fd.as_raw_fd(),
                events,
                revents: 0,
            });
            poll_ids.push(id);
        }

        let timeout_ms: libc::c_int = if pending_reaps.is_empty() { -1 } else { 10 };
        // SAFETY: `pfds` is a valid slice of `pollfd` structs.
        let rc = unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as libc::nfds_t, timeout_ms) };
        if rc < 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            std::thread::sleep(Duration::from_millis(5));
            continue;
        }

        if (pfds[0].revents & libc::POLLIN) != 0 {
            drain_wake_pipe(wake_rd.as_raw_fd());
        }

        let mut finished: Vec<u64> = Vec::new();
        for (idx, &id) in poll_ids.iter().enumerate() {
            let revents = pfds[idx + 1].revents;
            if revents == 0 {
                continue;
            }
            let Some(entry) = sessions.get_mut(&id) else {
                continue;
            };

            if (revents & libc::POLLOUT) != 0 {
                flush_write_queue(entry);
            }

            if (revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR | libc::POLLNVAL)) != 0 {
                let (bytes_read, saw_eof, saw_would_block) =
                    drain_pty_read(entry.master_fd.as_raw_fd(), &mut read_buf);
                if bytes_read > 0 {
                    (entry.callbacks.on_output)(&read_buf[..bytes_read]);
                }
                let hup_or_err = (revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL)) != 0;
                // Only finalize EOF once the kernel buffer is genuinely drained so fast-exiting
                // commands that dump >MAX_READ_BATCH_BYTES never lose trailing output.
                if saw_eof || (hup_or_err && saw_would_block) {
                    finished.push(id);
                }
            }
        }

        for id in finished {
            if let Some(entry) = sessions.remove(&id) {
                schedule_reap(entry, false, &mut pending_reaps);
            }
        }
    }
}

fn drain_wake_pipe(fd: RawFd) {
    let mut scratch = [0u8; 64];
    loop {
        // SAFETY: `fd` is a valid non-blocking pipe read descriptor.
        let n = unsafe { libc::read(fd, scratch.as_mut_ptr().cast(), scratch.len()) };
        if n <= 0 {
            break;
        }
    }
}

fn drain_commands(
    commands: &Arc<Mutex<Vec<ReactorCmd>>>,
    sessions: &mut HashMap<u64, SessionEntry>,
    pending_reaps: &mut Vec<PendingReap>,
) {
    let batch = {
        let Ok(mut q) = commands.lock() else {
            return;
        };
        if q.is_empty() {
            return;
        }
        std::mem::take(&mut *q)
    };
    for cmd in batch {
        match cmd {
            ReactorCmd::Register(entry) => {
                sessions.insert(entry.id, entry);
            }
            ReactorCmd::Write { id, bytes } => {
                if let Some(entry) = sessions.get_mut(&id) {
                    entry.write_queue.push_back(bytes);
                    flush_write_queue(entry);
                }
            }
            ReactorCmd::Terminate { id } => {
                if let Some(entry) = sessions.remove(&id) {
                    schedule_reap(entry, true, pending_reaps);
                }
            }
        }
    }
}

fn drain_pty_read(fd: RawFd, buf: &mut [u8]) -> (usize, bool, bool) {
    let start = Instant::now();
    let mut total = 0usize;
    let mut saw_eof = false;
    let mut saw_would_block = false;
    while total < buf.len() {
        // SAFETY: `fd` is a valid non-blocking PTY master fd and `buf[total..]` is writable.
        let n = unsafe { libc::read(fd, buf[total..].as_mut_ptr().cast(), buf.len() - total) };
        if n > 0 {
            total += n as usize;
            if start.elapsed() >= MAX_READ_DRAIN_BUDGET {
                break;
            }
        } else if n == 0 {
            saw_eof = true;
            break;
        } else {
            let err = std::io::Error::last_os_error();
            match err.kind() {
                std::io::ErrorKind::WouldBlock => {
                    saw_would_block = true;
                    break;
                }
                std::io::ErrorKind::Interrupted => continue,
                _ => {
                    // On Linux, `EIO` on PTY master signals the slave side closed.
                    saw_eof = true;
                    break;
                }
            }
        }
    }
    (total, saw_eof, saw_would_block)
}

fn flush_write_queue(entry: &mut SessionEntry) {
    let fd = entry.master_fd.as_raw_fd();
    while let Some(front) = entry.write_queue.front() {
        if entry.write_offset >= front.len() {
            entry.write_queue.pop_front();
            entry.write_offset = 0;
            continue;
        }
        let slice = &front[entry.write_offset..];
        // SAFETY: `fd` is a valid non-blocking PTY master fd and `slice` is readable.
        let n = unsafe { libc::write(fd, slice.as_ptr().cast(), slice.len()) };
        if n > 0 {
            entry.write_offset += n as usize;
            if entry.write_offset >= front.len() {
                entry.write_queue.pop_front();
                entry.write_offset = 0;
            }
        } else {
            let err = std::io::Error::last_os_error();
            match err.raw_os_error() {
                Some(libc::EINTR) => continue,
                Some(libc::EAGAIN) => break,
                _ => {
                    entry.write_queue.clear();
                    entry.write_offset = 0;
                    break;
                }
            }
        }
    }
}

fn schedule_reap(
    entry: SessionEntry,
    terminated_by_host: bool,
    pending_reaps: &mut Vec<PendingReap>,
) {
    let on_exit = if terminated_by_host {
        None
    } else {
        Some(entry.callbacks.on_exit)
    };
    if entry.pid <= 0 {
        if let Some(cb) = on_exit
            && entry.running.swap(false, Ordering::AcqRel)
        {
            cb(0);
        }
        return;
    }
    let mut status: libc::c_int = 0;
    // SAFETY: `entry.pid` is a valid child PID and `status` is valid stack storage.
    let r = unsafe { libc::waitpid(entry.pid, &mut status, libc::WNOHANG) };
    if r == entry.pid || r < 0 {
        let code = if r == entry.pid {
            decode_wait_status(status)
        } else {
            0
        };
        if let Some(cb) = on_exit
            && entry.running.swap(false, Ordering::AcqRel)
        {
            cb(code);
        }
        return;
    }
    pending_reaps.push(PendingReap {
        pid: entry.pid,
        escalate_kill: terminated_by_host,
        sigkill_sent: false,
        started_at: Instant::now(),
        running: entry.running,
        on_exit,
    });
}

fn poll_pending_reaps(pending_reaps: &mut Vec<PendingReap>) {
    let mut i = 0;
    while i < pending_reaps.len() {
        let mut status: libc::c_int = 0;
        // SAFETY: `pid` is a valid child PID and `status` is valid stack storage.
        let r = unsafe { libc::waitpid(pending_reaps[i].pid, &mut status, libc::WNOHANG) };
        if r == pending_reaps[i].pid || r < 0 {
            let item = pending_reaps.swap_remove(i);
            let code = if r == item.pid {
                decode_wait_status(status)
            } else {
                0
            };
            if let Some(cb) = item.on_exit
                && item.running.swap(false, Ordering::AcqRel)
            {
                cb(code);
            }
            continue;
        }
        let elapsed = pending_reaps[i].started_at.elapsed();
        if pending_reaps[i].escalate_kill
            && !pending_reaps[i].sigkill_sent
            && elapsed >= REAP_SIGKILL_DELAY
        {
            let pid = pending_reaps[i].pid;
            // SAFETY: `pid` is a valid positive child process ID.
            unsafe {
                if libc::kill(-pid, libc::SIGKILL) != 0 {
                    libc::kill(pid, libc::SIGKILL);
                }
            }
            pending_reaps[i].sigkill_sent = true;
        }
        if elapsed >= REAP_MAX_WAIT {
            let item = pending_reaps.swap_remove(i);
            if let Some(cb) = item.on_exit
                && item.running.swap(false, Ordering::AcqRel)
            {
                cb(0);
            }
            continue;
        }
        i += 1;
    }
}

fn decode_wait_status(status: libc::c_int) -> i32 {
    if (status & 0x7F) == 0 {
        (status >> 8) & 0xFF
    } else {
        -(status & 0x7F)
    }
}

fn set_winsize(fd: RawFd, size: PtySize) {
    let ws = libc::winsize {
        ws_row: size.rows.max(1),
        ws_col: size.cols.max(1),
        ws_xpixel: size.pixel_width,
        ws_ypixel: size.pixel_height,
    };
    // SAFETY: `fd` is a valid PTY master descriptor and `ws` is a valid `winsize`.
    unsafe {
        libc::ioctl(fd, libc::TIOCSWINSZ as _, &ws);
    }
}

fn set_cloexec(fd: RawFd) {
    // SAFETY: `fd` is a valid open file descriptor.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFD);
        if flags >= 0 {
            libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC);
        }
    }
}

fn set_nonblocking(fd: RawFd) {
    // SAFETY: `fd` is a valid open file descriptor.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags >= 0 {
            libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
    }
}

fn create_pipe() -> Result<(OwnedFd, OwnedFd), PtyError> {
    let mut fds = [-1 as RawFd; 2];
    // SAFETY: `fds` is a valid 2-element `c_int` array.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    // SAFETY: Both descriptors were just created by `pipe(2)`.
    unsafe { Ok((OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1]))) }
}

fn resolve_executable(program: &str, path_env: Option<&String>) -> PathBuf {
    let p = Path::new(program);
    if program.contains('/') || p.is_absolute() {
        return p.to_path_buf();
    }
    if let Some(paths) = path_env {
        for dir in std::env::split_paths(paths) {
            let candidate = dir.join(program);
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    p.to_path_buf()
}

/// Maximum number of leading argv tokens extracted for CLI tool detection.
const MAX_FG_ARGS: usize = 6;

/// Parse a Darwin `KERN_PROCARGS2` buffer into leading argv tokens.
///
/// Buffer layout: `[argc: i32][exec_path\0][\0...][argv[0]\0][argv[1]\0]...`.
#[cfg(any(target_os = "macos", test))]
fn parse_darwin_procargs2(buf: &[u8]) -> Vec<String> {
    if buf.len() < 4 {
        return Vec::new();
    }
    let argc = i32::from_ne_bytes([buf[0], buf[1], buf[2], buf[3]]);
    if argc <= 0 {
        return Vec::new();
    }
    let mut i = 4;
    // Skip `exec_path` up to its terminating NUL.
    let exec_start = i;
    while i < buf.len() && buf[i] != 0 {
        i += 1;
    }
    let exec_path = std::str::from_utf8(&buf[exec_start..i])
        .ok()
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    // Skip NUL padding between `exec_path` and `argv[0]`.
    while i < buf.len() && buf[i] == 0 {
        i += 1;
    }
    let mut args = Vec::with_capacity((argc as usize).min(MAX_FG_ARGS));
    for _ in 0..(argc as usize).min(MAX_FG_ARGS) {
        if i >= buf.len() {
            break;
        }
        let start = i;
        while i < buf.len() && buf[i] != 0 {
            i += 1;
        }
        if let Ok(tok) = std::str::from_utf8(&buf[start..i])
            && !tok.is_empty()
        {
            args.push(tok.to_string());
        }
        i += 1; // step past NUL terminator
    }
    if args.is_empty()
        && let Some(exec) = exec_path
    {
        args.push(exec);
    }
    args
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn current_exe_canonical() -> Option<&'static PathBuf> {
    static EXE: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    EXE.get_or_init(|| {
        std::env::current_exe()
            .ok()
            .map(|p| std::fs::canonicalize(&p).unwrap_or(p))
    })
    .as_ref()
}

/// Returns `true` when `pid` still points at this process's own executable (or
/// can no longer be inspected), meaning the freshly-forked child has not yet
/// completed `chdir` + `execve` and its OS cwd would reflect the parent's cwd.
#[cfg(target_os = "macos")]
fn is_pre_exec_fork(pid: libc::pid_t) -> bool {
    let mut buf = [0u8; 4096];
    // SAFETY: `buf` is a valid writable byte buffer of length `buf.len()`.
    let rc = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
    if rc <= 0 {
        return true;
    }
    let Ok(path_str) = std::str::from_utf8(&buf[..rc as usize]) else {
        return true;
    };
    let pid_path = Path::new(path_str);
    let pid_canon = std::fs::canonicalize(pid_path).unwrap_or_else(|_| pid_path.to_path_buf());
    current_exe_canonical().is_some_and(|me| me == &pid_canon)
}

#[cfg(target_os = "linux")]
fn is_pre_exec_fork(pid: libc::pid_t) -> bool {
    let Ok(pid_path) = std::fs::read_link(format!("/proc/{pid}/exe")) else {
        return true;
    };
    let pid_canon = std::fs::canonicalize(&pid_path).unwrap_or(pid_path);
    current_exe_canonical().is_some_and(|me| me == &pid_canon)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn is_pre_exec_fork(_pid: libc::pid_t) -> bool {
    false
}

#[cfg(target_os = "macos")]
fn process_cwd_for_pid(pid: libc::pid_t) -> Option<PathBuf> {
    let mut vpi = std::mem::MaybeUninit::<libc::proc_vnodepathinfo>::zeroed();
    let size = std::mem::size_of::<libc::proc_vnodepathinfo>() as libc::c_int;
    // SAFETY: `vpi` is properly aligned and sized for `PROC_PIDVNODEPATHINFO`.
    let rc = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDVNODEPATHINFO,
            0,
            vpi.as_mut_ptr().cast(),
            size,
        )
    };
    if rc != size {
        return None;
    }
    // SAFETY: `proc_pidinfo` returned `size`, confirming the struct was fully populated.
    let vpi = unsafe { vpi.assume_init() };
    let raw = vpi.pvi_cdir.vip_path.as_flattened();
    let len = raw.iter().position(|&c| c == 0).unwrap_or(raw.len());
    let bytes: Vec<u8> = raw[..len].iter().map(|&c| c as u8).collect();
    let path = std::str::from_utf8(&bytes).ok()?;
    (!path.is_empty()).then(|| PathBuf::from(path))
}

#[cfg(target_os = "linux")]
fn process_cwd_for_pid(pid: libc::pid_t) -> Option<PathBuf> {
    std::fs::read_link(format!("/proc/{pid}/cwd")).ok()
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn process_cwd_for_pid(_pid: libc::pid_t) -> Option<PathBuf> {
    None
}

#[cfg(target_os = "macos")]
fn process_args_for_pid(pid: libc::pid_t) -> Vec<String> {
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    let mut size: libc::size_t = 0;
    // SAFETY: Querying required buffer size with a null output pointer is standard `sysctl(3)`.
    let rc = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as libc::c_uint,
            std::ptr::null_mut(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 || size < 4 {
        return Vec::new();
    }
    let cap = size.min(65_536);
    let mut buf = vec![0u8; cap];
    let mut out_len = cap;
    // SAFETY: `buf` has length `out_len` and `mib` is a valid 3-element sysctl MIB.
    let rc = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as libc::c_uint,
            buf.as_mut_ptr().cast(),
            &mut out_len,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 {
        return Vec::new();
    }
    buf.truncate(out_len);
    parse_darwin_procargs2(&buf)
}

#[cfg(target_os = "linux")]
fn process_args_for_pid(pid: libc::pid_t) -> Vec<String> {
    if let Ok(bytes) = std::fs::read(format!("/proc/{pid}/cmdline")) {
        let args: Vec<String> = bytes
            .split(|&b| b == 0)
            .filter(|s| !s.is_empty())
            .take(MAX_FG_ARGS)
            .filter_map(|s| std::str::from_utf8(s).ok().map(str::to_string))
            .collect();
        if !args.is_empty() {
            return args;
        }
    }
    if let Ok(comm) = std::fs::read_to_string(format!("/proc/{pid}/comm")) {
        let trimmed = comm.trim();
        if !trimmed.is_empty() {
            return vec![trimmed.to_string()];
        }
    }
    Vec::new()
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn process_args_for_pid(_pid: libc::pid_t) -> Vec<String> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_darwin_procargs2_extracts_argv_tokens() {
        let mut buf = Vec::new();
        buf.extend_from_slice(&3i32.to_ne_bytes());
        buf.extend_from_slice(b"/opt/homebrew/bin/node\0\0\0");
        buf.extend_from_slice(b"node\0");
        buf.extend_from_slice(b"/opt/homebrew/bin/claude\0");
        buf.extend_from_slice(b"--resume\0");
        buf.extend_from_slice(b"HOME=/Users/test\0");

        let args = parse_darwin_procargs2(&buf);
        assert_eq!(args, vec!["node", "/opt/homebrew/bin/claude", "--resume"]);
    }

    #[test]
    fn process_args_for_self_returns_executable() {
        let args = process_args_for_pid(std::process::id() as libc::pid_t);
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        assert!(!args.is_empty(), "expected non-empty argv for current pid");
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        let _ = args;
    }

    #[test]
    fn shared_reactor_multiplexes_concurrent_ptys_and_coalesces_output() {
        use std::sync::mpsc;

        let mut handles = Vec::new();
        for idx in 0..4usize {
            let pty = PtyProcess::new();
            let out = Arc::new(Mutex::new(Vec::<u8>::new()));
            let out_cb = Arc::clone(&out);
            let (exit_tx, exit_rx) = mpsc::channel::<i32>();
            let cfg = PtySpawnConfig {
                executable: "/bin/sh".to_string(),
                arguments: vec![
                    "-c".to_string(),
                    format!("printf 'pty-{idx}-hello\\n'; exit {}", idx + 1),
                ],
                environment: std::collections::HashMap::new(),
                working_directory: None,
                size: PtySize::new(80, 24, 640, 384),
                term: "xterm-256color".to_string(),
                term_program: "Rustty".to_string(),
                term_program_version: "0.1.0".to_string(),
            };
            pty.start(
                &cfg,
                PtyCallbacks {
                    on_output: Box::new(move |bytes| {
                        out_cb.lock().unwrap().extend_from_slice(bytes);
                    }),
                    on_exit: Box::new(move |code| {
                        let _ = exit_tx.send(code);
                    }),
                },
            )
            .expect("spawn pty");
            handles.push((idx, pty, out, exit_rx));
        }

        for (idx, _pty, out, exit_rx) in handles {
            let code = exit_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("pty should exit promptly");
            assert_eq!(code, (idx + 1) as i32);
            let text = String::from_utf8_lossy(&out.lock().unwrap()).into_owned();
            assert!(
                text.contains(&format!("pty-{idx}-hello")),
                "missing expected output for pty {idx}: {text:?}"
            );
        }
    }
}
