//! Console-subsystem CLI shim for Windows (`macros.com`).
//!
//! The release `macros.exe` is built with `windows_subsystem = "windows"` so
//! launching it from the Start Menu or Explorer never opens a console window.
//! On Windows, `cmd.exe` and PowerShell neither wait for a GUI-subsystem `.exe`
//! nor attach its stdout/stderr to the terminal.
//!
//! Packaging this tiny console-subsystem binary as `macros.com` alongside
//! `macros.exe` fixes both: `PATHEXT` lists `.COM` ahead of `.EXE`, so typing
//! `macros ...` in a Windows terminal invokes `macros.com`, which spawns
//! sibling `macros.exe` with piped stdout/stderr and `MACROS_CLI_SHIM=1`:
//! - CLI commands (`--client`, `-w`/`--wait`, `--multiplexer-list`,
//!   `--install-cli`, `--serve`, or single-instance handoff) stream output to
//!   the caller's console and propagate the exact exit code.
//! - Non-waiting fresh GUI launches see `MACROS_CLI_SHIM=1` in `macros.exe`,
//!   spawn a detached GUI process with null stdio, and exit `0` immediately so
//!   the terminal prompt returns without waiting for the editor window to close.

use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Resolve the sibling GUI executable (`macros.exe` on Windows, `macros` on
/// Unix) next to `shim_exe`. Returns `None` if resolving would point back at
/// `shim_exe` itself (preventing recursive self-invocation).
fn resolve_gui_executable(shim_exe: &Path) -> Option<PathBuf> {
    let target_name = if cfg!(windows) {
        "macros.exe"
    } else {
        "macros"
    };
    let candidate = shim_exe.with_file_name(target_name);
    if candidate == shim_exe {
        return None;
    }
    Some(candidate)
}

/// Spawn `gui_exe` with `args`, `MACROS_CLI_SHIM=1`, and piped stdout/stderr,
/// streaming output to the current console and returning the child's exit code.
fn run_shim(gui_exe: &Path, args: &[String]) -> i32 {
    let mut child = match Command::new(gui_exe)
        .args(args)
        .env("MACROS_CLI_SHIM", "1")
        .stdin(Stdio::inherit())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(err) => {
            eprintln!("macros: failed to launch {}: {err}", gui_exe.display());
            return 1;
        }
    };

    let out_thread = child.stdout.take().map(|mut out| {
        std::thread::spawn(move || {
            let mut stdout = io::stdout().lock();
            let _ = io::copy(&mut out, &mut stdout);
        })
    });
    let err_thread = child.stderr.take().map(|mut err| {
        std::thread::spawn(move || {
            let mut stderr = io::stderr().lock();
            let _ = io::copy(&mut err, &mut stderr);
        })
    });

    let code = match child.wait() {
        Ok(status) => status.code().unwrap_or(1),
        Err(err) => {
            eprintln!("macros: failed waiting for {}: {err}", gui_exe.display());
            1
        }
    };

    if let Some(t) = out_thread {
        let _ = t.join();
    }
    if let Some(t) = err_thread {
        let _ = t.join();
    }
    code
}

fn main() {
    let shim_exe = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(err) => {
            eprintln!("macros: cannot locate executable: {err}");
            std::process::exit(1);
        }
    };
    let Some(gui_exe) = resolve_gui_executable(&shim_exe) else {
        eprintln!(
            "macros: refusing to self-exec shim at {}",
            shim_exe.display()
        );
        std::process::exit(1);
    };
    let args: Vec<String> = std::env::args().skip(1).collect();
    std::process::exit(run_shim(&gui_exe, &args));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_sibling_gui_executable_and_prevents_self_exec() {
        #[cfg(windows)]
        {
            let shim = Path::new(r"C:\Program Files\Macros\macros.com");
            assert_eq!(
                resolve_gui_executable(shim),
                Some(PathBuf::from(r"C:\Program Files\Macros\macros.exe"))
            );
            assert_eq!(
                resolve_gui_executable(Path::new(r"C:\Program Files\Macros\macros.exe")),
                None
            );
        }
        #[cfg(not(windows))]
        {
            let shim = Path::new("/usr/local/bin/macros-cli");
            assert_eq!(
                resolve_gui_executable(shim),
                Some(PathBuf::from("/usr/local/bin/macros"))
            );
            assert_eq!(
                resolve_gui_executable(Path::new("/usr/local/bin/macros")),
                None
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn run_shim_streams_output_and_propagates_exit_code() {
        let code = run_shim(
            Path::new("/bin/sh"),
            &[
                "-c".to_string(),
                "printf '%s' \"$MACROS_CLI_SHIM\" >/dev/null; [ \"$MACROS_CLI_SHIM\" = 1 ] && exit 7"
                    .to_string(),
            ],
        );
        assert_eq!(code, 7);
    }
}
