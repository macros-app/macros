//! Pure-Win32 ConPTY driver (`CreatePseudoConsole`, `ResizePseudoConsole`, `CreateProcessW`)
//! with zero external crate dependencies.

#![allow(non_snake_case, non_camel_case_types)]

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex, mpsc};

use super::{PtyCallbacks, PtyError, PtySize, PtySpawnConfig};

type HANDLE = *mut core::ffi::c_void;
type HPCON = *mut core::ffi::c_void;
type HRESULT = i32;
type BOOL = i32;
type DWORD = u32;
type WORD = u16;
type LPPROC_THREAD_ATTRIBUTE_LIST = *mut core::ffi::c_void;

const INVALID_HANDLE_VALUE: HANDLE = -1isize as HANDLE;
const INFINITE: DWORD = 0xFFFF_FFFF;
const EXTENDED_STARTUPINFO_PRESENT: DWORD = 0x0008_0000;
const CREATE_UNICODE_ENVIRONMENT: DWORD = 0x0000_0400;
const PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE: usize = 0x0002_0016;
const TH32CS_SNAPPROCESS: DWORD = 0x0000_0002;
const MAX_PATH: usize = 260;
const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS: DWORD = 9;
const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: DWORD = 0x0000_2000;

#[repr(C)]
struct JOBOBJECT_BASIC_LIMIT_INFORMATION {
    PerProcessUserTimeLimit: i64,
    PerJobUserTimeLimit: i64,
    LimitFlags: DWORD,
    MinimumWorkingSetSize: usize,
    MaximumWorkingSetSize: usize,
    ActiveProcessLimit: DWORD,
    Affinity: usize,
    PriorityClass: DWORD,
    SchedulingClass: DWORD,
}

#[repr(C)]
struct IO_COUNTERS {
    ReadOperationCount: u64,
    WriteOperationCount: u64,
    OtherOperationCount: u64,
    ReadTransferCount: u64,
    WriteTransferCount: u64,
    OtherTransferCount: u64,
}

#[repr(C)]
struct JOBOBJECT_EXTENDED_LIMIT_INFORMATION {
    BasicLimitInformation: JOBOBJECT_BASIC_LIMIT_INFORMATION,
    IoInfo: IO_COUNTERS,
    ProcessMemoryLimit: usize,
    JobMemoryLimit: usize,
    PeakProcessMemoryUsed: usize,
    PeakJobMemoryUsed: usize,
}

#[repr(C)]
struct PROCESSENTRY32W {
    dwSize: DWORD,
    cntUsage: DWORD,
    th32ProcessID: DWORD,
    th32DefaultHeapID: usize,
    th32ModuleID: DWORD,
    cntThreads: DWORD,
    th32ParentProcessID: DWORD,
    pcPriClassBase: i32,
    dwFlags: DWORD,
    szExeFile: [u16; MAX_PATH],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct COORD {
    X: i16,
    Y: i16,
}

#[repr(C)]
struct SECURITY_ATTRIBUTES {
    nLength: DWORD,
    lpSecurityDescriptor: *mut core::ffi::c_void,
    bInheritHandle: BOOL,
}

#[repr(C)]
struct STARTUPINFOW {
    cb: DWORD,
    lpReserved: *mut u16,
    lpDesktop: *mut u16,
    lpTitle: *mut u16,
    dwX: DWORD,
    dwY: DWORD,
    dwXSize: DWORD,
    dwYSize: DWORD,
    dwXCountChars: DWORD,
    dwYCountChars: DWORD,
    dwFillAttribute: DWORD,
    dwFlags: DWORD,
    wShowWindow: WORD,
    cbReserved2: WORD,
    lpReserved2: *mut u8,
    hStdInput: HANDLE,
    hStdOutput: HANDLE,
    hStdError: HANDLE,
}

#[repr(C)]
struct STARTUPINFOEXW {
    StartupInfo: STARTUPINFOW,
    lpAttributeList: LPPROC_THREAD_ATTRIBUTE_LIST,
}

#[repr(C)]
struct PROCESS_INFORMATION {
    hProcess: HANDLE,
    hThread: HANDLE,
    dwProcessId: DWORD,
    dwThreadId: DWORD,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreatePipe(
        hReadPipe: *mut HANDLE,
        hWritePipe: *mut HANDLE,
        lpPipeAttributes: *const SECURITY_ATTRIBUTES,
        nSize: DWORD,
    ) -> BOOL;
    fn CloseHandle(hObject: HANDLE) -> BOOL;
    fn ReadFile(
        hFile: HANDLE,
        lpBuffer: *mut core::ffi::c_void,
        nNumberOfBytesToRead: DWORD,
        lpNumberOfBytesRead: *mut DWORD,
        lpOverlapped: *mut core::ffi::c_void,
    ) -> BOOL;
    fn WriteFile(
        hFile: HANDLE,
        lpBuffer: *const core::ffi::c_void,
        nNumberOfBytesToWrite: DWORD,
        lpNumberOfBytesWritten: *mut DWORD,
        lpOverlapped: *mut core::ffi::c_void,
    ) -> BOOL;
    fn CreatePseudoConsole(
        size: COORD,
        hInput: HANDLE,
        hOutput: HANDLE,
        dwFlags: DWORD,
        phPC: *mut HPCON,
    ) -> HRESULT;
    fn ResizePseudoConsole(hPC: HPCON, size: COORD) -> HRESULT;
    fn ClosePseudoConsole(hPC: HPCON);
    fn CreateToolhelp32Snapshot(dwFlags: DWORD, th32ProcessID: DWORD) -> HANDLE;
    fn Process32FirstW(hSnapshot: HANDLE, lppe: *mut PROCESSENTRY32W) -> BOOL;
    fn Process32NextW(hSnapshot: HANDLE, lppe: *mut PROCESSENTRY32W) -> BOOL;
    fn InitializeProcThreadAttributeList(
        lpAttributeList: LPPROC_THREAD_ATTRIBUTE_LIST,
        dwAttributeCount: DWORD,
        dwFlags: DWORD,
        lpSize: *mut usize,
    ) -> BOOL;
    fn UpdateProcThreadAttribute(
        lpAttributeList: LPPROC_THREAD_ATTRIBUTE_LIST,
        dwFlags: DWORD,
        Attribute: usize,
        lpValue: *const core::ffi::c_void,
        cbSize: usize,
        lpPreviousValue: *mut core::ffi::c_void,
        lpReturnSize: *mut usize,
    ) -> BOOL;
    fn DeleteProcThreadAttributeList(lpAttributeList: LPPROC_THREAD_ATTRIBUTE_LIST);
    fn CreateProcessW(
        lpApplicationName: *const u16,
        lpCommandLine: *mut u16,
        lpProcessAttributes: *const SECURITY_ATTRIBUTES,
        lpThreadAttributes: *const SECURITY_ATTRIBUTES,
        bInheritHandles: BOOL,
        dwCreationFlags: DWORD,
        lpEnvironment: *const core::ffi::c_void,
        lpCurrentDirectory: *const u16,
        lpStartupInfo: *const STARTUPINFOW,
        lpProcessInformation: *mut PROCESS_INFORMATION,
    ) -> BOOL;
    fn WaitForSingleObject(hHandle: HANDLE, dwMilliseconds: DWORD) -> DWORD;
    fn GetExitCodeProcess(hProcess: HANDLE, lpExitCode: *mut DWORD) -> BOOL;
    fn TerminateProcess(hProcess: HANDLE, uExitCode: u32) -> BOOL;
    fn CreateJobObjectW(lpJobAttributes: *const SECURITY_ATTRIBUTES, lpName: *const u16) -> HANDLE;
    fn SetInformationJobObject(
        hJob: HANDLE,
        JobObjectInformationClass: DWORD,
        lpJobObjectInformation: *const core::ffi::c_void,
        cbJobObjectInformationLength: DWORD,
    ) -> BOOL;
    fn AssignProcessToJobObject(hJob: HANDLE, hProcess: HANDLE) -> BOOL;
}

struct OwnedHandle(HANDLE);

// SAFETY: Win32 kernel handles (`HANDLE` / `HPCON`) are process-global tokens safe to transfer
// between threads when ownership or synchronized access is upheld.
unsafe impl Send for OwnedHandle {}
// SAFETY: Shared references only read the immutable handle value for thread-safe Win32 syscalls.
unsafe impl Sync for OwnedHandle {}

impl OwnedHandle {
    fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
            // SAFETY: `self.0` is an owned Win32 handle not closed elsewhere.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

struct OwnedHpcon(HPCON);

// SAFETY: `HPCON` is a process-global pseudoconsole handle synchronized by `PtyProcess::state`.
unsafe impl Send for OwnedHpcon {}
// SAFETY: Access to `OwnedHpcon` is serialized under `PtyProcess::state` mutex.
unsafe impl Sync for OwnedHpcon {}

impl Drop for OwnedHpcon {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` is an owned ConPTY handle created by `CreatePseudoConsole`.
            unsafe {
                ClosePseudoConsole(self.0);
            }
        }
    }
}

struct RunningState {
    hpcon: OwnedHpcon,
    process: Arc<OwnedHandle>,
    /// Optional Win32 Job Object configured with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` so closing
    /// the PTY tears down the entire child process tree cleanly without orphans.
    _job: Option<OwnedHandle>,
    write_tx: mpsc::Sender<Vec<u8>>,
}

/// Non-blocking Windows ConPTY driver streaming child I/O on background OS threads.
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

    /// Inspects the active descendant process tree rooted at `child_pid` via the
    /// Win32 Toolhelp32 process snapshot API, returning the leaf foreground
    /// executable name (e.g. `["claude.exe"]` or `["cargo.exe"]`) for terminal
    /// auto-naming and AI agent detection on Windows ConPTY.
    pub fn foreground_process_args(&self) -> Vec<String> {
        let root_pid = self.child_pid();
        if root_pid <= 0 || !self.is_running() {
            return Vec::new();
        }
        windows_leaf_child_exe(root_pid as DWORD)
            .map(|exe| vec![exe])
            .unwrap_or_default()
    }

    /// Live OS cwd lookup is not available on Windows ConPTY (shell integration
    /// `OSC 7` reports cwd updates instead).
    pub fn child_cwd(&self) -> Option<std::path::PathBuf> {
        None
    }

    pub fn start(&self, config: &PtySpawnConfig, callbacks: PtyCallbacks) -> Result<(), PtyError> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| PtyError::Message("PTY state lock poisoned".into()))?;
        if guard.is_some() {
            return Ok(());
        }

        let (pty_in_read, pty_in_write) = create_pipe()?;
        let (pty_out_read, pty_out_write) = create_pipe()?;

        let coord = COORD {
            X: config.size.cols.clamp(1, i16::MAX as u16) as i16,
            Y: config.size.rows.clamp(1, i16::MAX as u16) as i16,
        };
        let mut raw_hpcon: HPCON = std::ptr::null_mut();
        // SAFETY: Pipe handles are valid and `raw_hpcon` points to writable stack storage.
        let hr = unsafe {
            CreatePseudoConsole(
                coord,
                pty_in_read.raw(),
                pty_out_write.raw(),
                0,
                &mut raw_hpcon,
            )
        };
        if hr < 0 {
            return Err(PtyError::Message(format!(
                "CreatePseudoConsole failed: 0x{hr:08x}"
            )));
        }
        let hpcon = OwnedHpcon(raw_hpcon);

        // ConPTY duplicated the child-side pipe ends internally; close ours immediately so EOF
        // propagates properly when the pseudoconsole closes.
        drop(pty_in_read);
        drop(pty_out_write);

        // Allocate proc-thread attribute list for PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE.
        let mut attr_size: usize = 0;
        // SAFETY: First call queries required byte size.
        unsafe {
            InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &mut attr_size);
        }
        let mut attr_buf = vec![0u8; attr_size.max(64)];
        let attr_list = attr_buf.as_mut_ptr().cast::<core::ffi::c_void>();
        // SAFETY: `attr_buf` has at least `attr_size` bytes.
        if unsafe { InitializeProcThreadAttributeList(attr_list, 1, 0, &mut attr_size) } == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        struct AttrListGuard(LPPROC_THREAD_ATTRIBUTE_LIST);
        impl Drop for AttrListGuard {
            fn drop(&mut self) {
                // SAFETY: `self.0` was initialized by `InitializeProcThreadAttributeList`.
                unsafe {
                    DeleteProcThreadAttributeList(self.0);
                }
            }
        }
        let _attr_guard = AttrListGuard(attr_list);

        // SAFETY: `attr_list` is initialized and `hpcon.0` is a valid `HPCON`.
        if unsafe {
            UpdateProcThreadAttribute(
                attr_list,
                0,
                PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE,
                hpcon.0,
                std::mem::size_of::<HPCON>(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        } == 0
        {
            return Err(std::io::Error::last_os_error().into());
        }

        let mut cmdline = build_command_line(&config.executable, &config.arguments);
        let env_block = build_environment_block(config);
        let cwd_wide = config
            .working_directory
            .as_ref()
            .map(|p| to_wide_nul(p.as_os_str()));

        // SAFETY: All-zero `STARTUPINFOW` is valid before setting `cb`.
        let mut si_ex: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
        si_ex.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as DWORD;
        si_ex.lpAttributeList = attr_list;

        // SAFETY: All-zero `PROCESS_INFORMATION` is valid output storage.
        let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: All buffers (`cmdline`, `env_block`, `cwd_wide`, `si_ex`, `pi`) live across the
        // `CreateProcessW` call.
        let ok = unsafe {
            CreateProcessW(
                std::ptr::null(),
                cmdline.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
                env_block.as_ptr().cast(),
                cwd_wide.as_ref().map_or(std::ptr::null(), Vec::as_ptr),
                &si_ex.StartupInfo,
                &mut pi,
            )
        };
        if ok == 0 {
            return Err(std::io::Error::last_os_error().into());
        }

        let proc_handle = Arc::new(OwnedHandle(pi.hProcess));
        let _thread_handle = OwnedHandle(pi.hThread);
        let pid = pi.dwProcessId as i32;
        let job = attach_kill_on_close_job(proc_handle.raw());

        self.running.store(true, Ordering::Release);
        self.child_pid.store(pid, Ordering::Release);

        let (write_tx, write_rx) = mpsc::channel::<Vec<u8>>();
        let _ = std::thread::Builder::new()
            .name("rustty-pty-write".to_string())
            .spawn(move || {
                writer_loop(pty_in_write, write_rx);
            });

        let running_flag = Arc::clone(&self.running);
        let proc_wait = Arc::clone(&proc_handle);
        let _ = std::thread::Builder::new()
            .name("rustty-pty-read".to_string())
            .spawn(move || {
                reader_loop(pty_out_read, proc_wait, running_flag, callbacks);
            });

        *guard = Some(RunningState {
            hpcon,
            process: proc_handle,
            _job: job,
            write_tx,
        });
        Ok(())
    }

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

    pub fn resize(&self, size: PtySize) {
        if let Ok(guard) = self.state.lock()
            && let Some(ref st) = *guard
        {
            let coord = COORD {
                X: size.cols.clamp(1, i16::MAX as u16) as i16,
                Y: size.rows.clamp(1, i16::MAX as u16) as i16,
            };
            // SAFETY: `st.hpcon.0` is a live `HPCON` protected by the state mutex.
            unsafe {
                ResizePseudoConsole(st.hpcon.0, coord);
            }
        }
    }

    pub fn send_signal(&self, _signal: i32) -> bool {
        if !self.is_running() {
            return false;
        }
        self.write(vec![0x03]);
        true
    }

    pub fn terminate(&self) {
        let taken = self.state.lock().ok().and_then(|mut g| g.take());
        let was_running = self.running.swap(false, Ordering::AcqRel);
        self.child_pid.store(-1, Ordering::Release);

        if let Some(st) = taken {
            if was_running {
                // SAFETY: `st.process` is a valid process handle.
                unsafe {
                    TerminateProcess(st.process.raw(), 1);
                }
            }
            // Dropping `st` closes `_job` (killing any surviving child tree), closes `HPCON`
            // (unblocking `ReadFile`), and drops `write_tx`.
        }
    }
}

/// Creates a Win32 Job Object with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` and attaches `process`
/// to it. Best-effort: returns `None` if the host environment restricts nested job assignment.
fn attach_kill_on_close_job(process: HANDLE) -> Option<OwnedHandle> {
    // SAFETY: Null attributes and name request an anonymous Job Object.
    let raw_job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
    if raw_job.is_null() {
        return None;
    }
    let job = OwnedHandle(raw_job);
    // SAFETY: All-zero `JOBOBJECT_EXTENDED_LIMIT_INFORMATION` is valid before setting `LimitFlags`.
    let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
    info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    // SAFETY: `job.raw()` is a valid Job Object handle and `info` has matching struct size.
    let ok_set = unsafe {
        SetInformationJobObject(
            job.raw(),
            JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS,
            (&raw const info).cast(),
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as DWORD,
        )
    };
    if ok_set == 0 {
        return None;
    }
    // SAFETY: Both `job.raw()` and `process` are valid Win32 handles.
    let ok_assign = unsafe { AssignProcessToJobObject(job.raw(), process) };
    if ok_assign == 0 {
        return None;
    }
    Some(job)
}

impl Drop for PtyProcess {
    fn drop(&mut self) {
        self.terminate();
    }
}

fn reader_loop(
    out_read: OwnedHandle,
    process: Arc<OwnedHandle>,
    running: Arc<AtomicBool>,
    callbacks: PtyCallbacks,
) {
    let mut buf = vec![0u8; 65_536];
    loop {
        let mut n: DWORD = 0;
        // SAFETY: `out_read` is a valid pipe handle and `buf` is writable for `buf.len()` bytes.
        let ok = unsafe {
            ReadFile(
                out_read.raw(),
                buf.as_mut_ptr().cast(),
                buf.len() as DWORD,
                &mut n,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 || n == 0 {
            break;
        }
        (callbacks.on_output)(&buf[..n as usize]);
    }

    // SAFETY: `process` is a valid Win32 process handle.
    unsafe {
        WaitForSingleObject(process.raw(), INFINITE);
    }
    let mut code: DWORD = 0;
    // SAFETY: `process` is valid and `code` is writable stack storage.
    unsafe {
        GetExitCodeProcess(process.raw(), &mut code);
    }
    if running.swap(false, Ordering::AcqRel) {
        (callbacks.on_exit)(code as i32);
    }
}

fn writer_loop(in_write: OwnedHandle, rx: mpsc::Receiver<Vec<u8>>) {
    while let Ok(bytes) = rx.recv() {
        let mut offset = 0;
        while offset < bytes.len() {
            let mut written: DWORD = 0;
            // SAFETY: `in_write` is a valid pipe handle and `bytes[offset..]` is readable.
            let ok = unsafe {
                WriteFile(
                    in_write.raw(),
                    bytes[offset..].as_ptr().cast(),
                    (bytes.len() - offset) as DWORD,
                    &mut written,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 || written == 0 {
                return;
            }
            offset += written as usize;
        }
    }
}

/// Walks the live Windows process snapshot rooted at `root_pid` and returns the
/// executable name of the deepest non-conhost descendant (or the root process
/// itself if no child is running).
fn windows_leaf_child_exe(root_pid: DWORD) -> Option<String> {
    // SAFETY: `CreateToolhelp32Snapshot` with `TH32CS_SNAPPROCESS` takes no pointers.
    let raw_snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if raw_snap.is_null() || raw_snap == INVALID_HANDLE_VALUE {
        return None;
    }
    let snap = OwnedHandle(raw_snap);

    let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as DWORD,
        cntUsage: 0,
        th32ProcessID: 0,
        th32DefaultHeapID: 0,
        th32ModuleID: 0,
        cntThreads: 0,
        th32ParentProcessID: 0,
        pcPriClassBase: 0,
        dwFlags: 0,
        szExeFile: [0u16; MAX_PATH],
    };

    let mut procs: Vec<(DWORD, DWORD, String)> = Vec::new();
    // SAFETY: `snap.raw()` is a live Toolhelp32 snapshot handle and `entry.dwSize` is set.
    let mut ok = unsafe { Process32FirstW(snap.raw(), &mut entry) };
    while ok != 0 {
        let nul = entry
            .szExeFile
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(MAX_PATH);
        let name = String::from_utf16_lossy(&entry.szExeFile[..nul]);
        procs.push((entry.th32ProcessID, entry.th32ParentProcessID, name));
        // SAFETY: `snap.raw()` is still live and `entry` is valid writable storage.
        ok = unsafe { Process32NextW(snap.raw(), &mut entry) };
    }

    let is_console_helper = |name: &str| {
        let lower = name.to_ascii_lowercase();
        lower == "conhost.exe" || lower == "openconsole.exe"
    };

    // Breadth-first walk from `root_pid`, keeping the deepest non-helper descendant.
    let mut queue = std::collections::VecDeque::new();
    queue.push_back((root_pid, 0usize));
    let mut visited = std::collections::HashSet::new();
    visited.insert(root_pid);

    let mut best: Option<(usize, String)> = procs
        .iter()
        .find(|(pid, _, _)| *pid == root_pid)
        .filter(|(_, _, name)| !name.is_empty() && !is_console_helper(name))
        .map(|(_, _, name)| (0, name.clone()));

    while let Some((parent, depth)) = queue.pop_front() {
        for (pid, ppid, name) in &procs {
            if *ppid == parent && visited.insert(*pid) {
                let next_depth = depth + 1;
                if !name.is_empty()
                    && !is_console_helper(name)
                    && best.as_ref().is_none_or(|(d, _)| next_depth >= *d)
                {
                    best = Some((next_depth, name.clone()));
                }
                queue.push_back((*pid, next_depth));
            }
        }
    }

    best.map(|(_, name)| name)
}

fn create_pipe() -> Result<(OwnedHandle, OwnedHandle), PtyError> {
    let mut rd: HANDLE = std::ptr::null_mut();
    let mut wr: HANDLE = std::ptr::null_mut();
    // SAFETY: `rd` and `wr` are writable stack storage.
    if unsafe { CreatePipe(&mut rd, &mut wr, std::ptr::null(), 0) } == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok((OwnedHandle(rd), OwnedHandle(wr)))
}

fn to_wide_nul(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

fn build_command_line(executable: &str, args: &[String]) -> Vec<u16> {
    let mut cmd = quote_windows_arg(executable);
    for arg in args {
        cmd.push(' ');
        cmd.push_str(&quote_windows_arg(arg));
    }
    to_wide_nul(OsStr::new(&cmd))
}

fn quote_windows_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.chars().any(|c| c == ' ' || c == '\t' || c == '"') {
        return arg.to_string();
    }
    let mut out = String::from("\"");
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                for _ in 0..(backslashes * 2 + 1) {
                    out.push('\\');
                }
                out.push('"');
                backslashes = 0;
            }
            _ => {
                for _ in 0..backslashes {
                    out.push('\\');
                }
                out.push(ch);
                backslashes = 0;
            }
        }
    }
    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
    out
}

fn build_environment_block(config: &PtySpawnConfig) -> Vec<u16> {
    let mut pairs: Vec<(String, String)> = config.merged_environment().into_iter().collect();
    pairs.sort_by(|a, b| a.0.to_ascii_uppercase().cmp(&b.0.to_ascii_uppercase()));

    let mut block = Vec::new();
    for (k, v) in pairs {
        let entry = format!("{k}={v}");
        block.extend(OsStr::new(&entry).encode_wide());
        block.push(0);
    }
    block.push(0);
    block
}
