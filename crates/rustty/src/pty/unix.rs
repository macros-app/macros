//! Pure-POSIX non-blocking PTY driver (`posix_openpt` / `grantpt` / `unlockpt` / `fork` / `execve`)
//! with dedicated `poll(2)` reader and non-blocking writer threads.

use std::ffi::{CStr, CString};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex, mpsc};

use super::{PtyCallbacks, PtyError, PtySize, PtySpawnConfig};

/// Global lock around `ptsname(3)` because its returned static buffer is not guaranteed
/// thread-safe across all POSIX implementations.
static PTSNAME_LOCK: Mutex<()> = Mutex::new(());

struct RunningState {
    master_fd: Arc<OwnedFd>,
    write_tx: mpsc::Sender<Vec<u8>>,
    wake_wr: Option<OwnedFd>,
    pid: libc::pid_t,
}

/// Non-blocking POSIX pseudoterminal (PTY) driver streaming child I/O on background OS threads.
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

        // Shutdown wakeup pipe for the reader thread.
        let (wake_rd, wake_wr) = create_pipe()?;
        set_cloexec(wake_rd.as_raw_fd());
        set_cloexec(wake_wr.as_raw_fd());
        set_nonblocking(wake_rd.as_raw_fd());
        set_nonblocking(wake_wr.as_raw_fd());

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
                libc::close(wake_rd.as_raw_fd());
                libc::close(wake_wr.as_raw_fd());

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
        self.running.store(true, Ordering::Release);
        self.child_pid.store(pid, Ordering::Release);

        // Spawn non-blocking PTY writer thread so UI input never blocks.
        let (write_tx, write_rx) = mpsc::channel::<Vec<u8>>();
        let writer_fd = Arc::clone(&master_arc);
        let _ = std::thread::Builder::new()
            .name("rustty-pty-write".to_string())
            .spawn(move || {
                writer_loop(writer_fd, write_rx);
            });

        // Spawn `poll(2)` PTY reader thread.
        let reader_fd = Arc::clone(&master_arc);
        let running_flag = Arc::clone(&self.running);
        let _ = std::thread::Builder::new()
            .name("rustty-pty-read".to_string())
            .spawn(move || {
                reader_loop(reader_fd, wake_rd, pid, running_flag, callbacks);
            });

        *guard = Some(RunningState {
            master_fd: master_arc,
            write_tx,
            wake_wr: Some(wake_wr),
            pid,
        });
        Ok(())
    }

    /// Writes bytes asynchronously to the PTY master without blocking the caller.
    pub fn write(&self, bytes: Vec<u8>) {
        if bytes.is_empty() {
            return;
        }
        if let Ok(guard) = self.state.lock()
            && let Some(ref st) = *guard
        {
            let _ = st.write_tx.send(bytes);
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

    /// Terminates the child process group and shuts down reader/writer threads promptly.
    pub fn terminate(&self) {
        let taken = self.state.lock().ok().and_then(|mut g| g.take());
        let was_running = self.running.swap(false, Ordering::AcqRel);
        self.child_pid.store(-1, Ordering::Release);

        if let Some(mut st) = taken {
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
            // Write a byte and close the wakeup pipe to stop `poll()` immediately.
            if let Some(wake_wr) = st.wake_wr.take() {
                let b = [1u8];
                // SAFETY: `wake_wr` is a valid pipe write descriptor.
                unsafe {
                    libc::write(wake_wr.as_raw_fd(), b.as_ptr().cast(), 1);
                }
                drop(wake_wr);
            }
            // Dropping `st.write_tx` stops the writer thread; `master_fd` closes when all Arcs drop.
        }
    }
}

impl Drop for PtyProcess {
    fn drop(&mut self) {
        self.terminate();
    }
}

fn reader_loop(
    master_fd: Arc<OwnedFd>,
    wake_rd: OwnedFd,
    pid: libc::pid_t,
    running: Arc<AtomicBool>,
    callbacks: PtyCallbacks,
) {
    let mut buf = vec![0u8; 65_536];
    let mut terminated_by_host = false;

    loop {
        let mut pfds = [
            libc::pollfd {
                fd: master_fd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: wake_rd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];

        // SAFETY: `pfds` is a valid 2-element array of `pollfd`.
        let rc = unsafe { libc::poll(pfds.as_mut_ptr(), 2, -1) };
        if rc < 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            break;
        }

        if pfds[1].revents != 0 {
            terminated_by_host = true;
            break;
        }

        // Always drain available POLLIN bytes before handling POLLHUP/POLLERR so fast-exiting
        // commands never lose their final output.
        if (pfds[0].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0 {
            let mut eof = false;
            loop {
                // SAFETY: `master_fd` is valid and `buf` is writable for `buf.len()` bytes.
                let n = unsafe {
                    libc::read(master_fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len())
                };
                if n > 0 {
                    (callbacks.on_output)(buf[..n as usize].to_vec());
                } else if n == 0 {
                    eof = true;
                    break;
                } else {
                    let err = std::io::Error::last_os_error();
                    match err.kind() {
                        std::io::ErrorKind::WouldBlock => break,
                        std::io::ErrorKind::Interrupted => continue,
                        _ => {
                            // On Linux, `EIO` on PTY master signals the slave side closed.
                            eof = true;
                            break;
                        }
                    }
                }
            }
            if eof || (pfds[0].revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL)) != 0 {
                break;
            }
        }
    }

    // Always reap the child process so terminating a terminal never leaves a
    // permanent zombie in the process table; only notify `on_exit` on organic exits.
    let exit_code = reap_child(pid, terminated_by_host);
    if !terminated_by_host && running.swap(false, Ordering::AcqRel) {
        (callbacks.on_exit)(exit_code);
    }
}

fn reap_child(pid: libc::pid_t, escalate_kill: bool) -> i32 {
    if pid <= 0 {
        return 0;
    }
    let mut status: libc::c_int = 0;
    for _ in 0..40 {
        // SAFETY: `pid` is a valid child PID and `status` is valid stack storage.
        let r = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
        if r == pid {
            return decode_wait_status(status);
        }
        if r < 0 {
            return 0;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    if escalate_kill {
        // Child ignored SIGHUP during host-initiated termination: force kill and reap.
        // SAFETY: `pid` is a valid positive child process ID.
        unsafe {
            if libc::kill(-pid, libc::SIGKILL) != 0 {
                libc::kill(pid, libc::SIGKILL);
            }
            for _ in 0..20 {
                let r = libc::waitpid(pid, &mut status, libc::WNOHANG);
                if r == pid {
                    return decode_wait_status(status);
                }
                if r < 0 {
                    return 0;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
    }
    0
}

fn decode_wait_status(status: libc::c_int) -> i32 {
    if (status & 0x7F) == 0 {
        (status >> 8) & 0xFF
    } else {
        -(status & 0x7F)
    }
}

fn writer_loop(master_fd: Arc<OwnedFd>, rx: mpsc::Receiver<Vec<u8>>) {
    while let Ok(bytes) = rx.recv() {
        let mut offset = 0;
        while offset < bytes.len() {
            // SAFETY: `master_fd` is valid and `bytes[offset..]` is readable.
            let n = unsafe {
                libc::write(
                    master_fd.as_raw_fd(),
                    bytes[offset..].as_ptr().cast(),
                    bytes.len() - offset,
                )
            };
            if n > 0 {
                offset += n as usize;
            } else {
                let err = std::io::Error::last_os_error();
                match err.raw_os_error() {
                    Some(libc::EINTR) => continue,
                    Some(libc::EAGAIN) => {
                        let mut pfd = libc::pollfd {
                            fd: master_fd.as_raw_fd(),
                            events: libc::POLLOUT,
                            revents: 0,
                        };
                        // SAFETY: `pfd` is a valid `pollfd` struct.
                        let rc = unsafe { libc::poll(&mut pfd, 1, 50) };
                        if rc < 0 {
                            let pe = std::io::Error::last_os_error();
                            if pe.raw_os_error() != Some(libc::EINTR) {
                                return;
                            }
                        }
                    }
                    _ => return,
                }
            }
        }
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
}
