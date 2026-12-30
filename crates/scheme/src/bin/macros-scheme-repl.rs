use std::io::{self, Write};
use std::time::Instant;

use macros_scheme::{Engine, JITTieringConfig, SandboxConfig, SchemeValue};

mod line_editor {
    use std::collections::BTreeSet;
    use std::io::{self, BufRead, Write};
    use std::path::PathBuf;

    /// Checks whether a partial Scheme input buffer has balanced parens, brackets, strings,
    /// line comments (`;`), and nested `#| ... |#` block comments.
    pub fn is_balanced_input(text: &str) -> bool {
        let mut depth = 0i32;
        let mut in_string = false;
        let mut escaped = false;
        let mut in_line_comment = false;
        let mut block_comment_depth = 0usize;
        let chars: Vec<char> = text.chars().collect();
        let mut i = 0;

        while i < chars.len() {
            let ch = chars[i];
            if in_line_comment {
                if ch == '\n' {
                    in_line_comment = false;
                }
                i += 1;
                continue;
            }
            if block_comment_depth > 0 {
                if ch == '#' && i + 1 < chars.len() && chars[i + 1] == '|' {
                    block_comment_depth += 1;
                    i += 2;
                    continue;
                }
                if ch == '|' && i + 1 < chars.len() && chars[i + 1] == '#' {
                    block_comment_depth -= 1;
                    i += 2;
                    continue;
                }
                i += 1;
                continue;
            }
            if in_string {
                if escaped {
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == '"' {
                    in_string = false;
                }
                i += 1;
                continue;
            }
            if ch == '#' && i + 1 < chars.len() && chars[i + 1] == '|' {
                block_comment_depth += 1;
                i += 2;
                continue;
            }
            match ch {
                ';' => in_line_comment = true,
                '"' => in_string = true,
                '(' | '[' => depth += 1,
                ')' | ']' => depth -= 1,
                _ => {}
            }
            i += 1;
        }

        !in_string && block_comment_depth == 0 && depth <= 0
    }

    pub const SPECIAL_FORMS_AND_COMMANDS: &[&str] = &[
        "define",
        "define-syntax",
        "define-record-type",
        "define-library",
        "define-values",
        "lambda",
        "λ",
        "let",
        "let*",
        "letrec",
        "letrec*",
        "let-values",
        "let*-values",
        "let-syntax",
        "letrec-syntax",
        "syntax-rules",
        "if",
        "cond",
        "case",
        "when",
        "unless",
        "and",
        "or",
        "begin",
        "do",
        "set!",
        "quote",
        "quasiquote",
        "delay",
        "struct",
        "match",
        "guard",
        "parameterize",
        "reset",
        "shift",
        "provide",
        "require",
        ":help",
        ":disasm",
        ":time",
        ":gc",
        ":jit",
        ":stats",
        ":fuel",
        ":sandbox",
        ":load",
        ":env",
        ":history",
        ":quit",
    ];

    pub struct LineEditor {
        history: Vec<String>,
        history_path: Option<PathBuf>,
        max_history: usize,
    }

    impl LineEditor {
        pub fn new() -> Self {
            let history_path = std::env::var("HOME")
                .ok()
                .map(|h| PathBuf::from(h).join(".macros_scheme_history"));
            let max_history = 1000;
            let history = history_path
                .as_ref()
                .and_then(|p| std::fs::read_to_string(p).ok())
                .map(|s| {
                    let all: Vec<String> = s
                        .lines()
                        .filter(|l| !l.is_empty())
                        .map(str::to_string)
                        .collect();
                    let start = all.len().saturating_sub(max_history);
                    all[start..].to_vec()
                })
                .unwrap_or_default();
            Self {
                history,
                history_path,
                max_history,
            }
        }

        pub fn history(&self) -> &[String] {
            &self.history
        }

        pub fn append_history(&mut self, entry: &str) {
            let normalized = entry.trim();
            if normalized.is_empty() {
                return;
            }
            let single_line = normalized.replace('\n', " ");
            if self.history.last().is_some_and(|l| l == &single_line) {
                return;
            }
            self.history.push(single_line);
            if self.history.len() > self.max_history {
                let excess = self.history.len() - self.max_history;
                self.history.drain(..excess);
            }
            if let Some(path) = &self.history_path {
                let body = format!("{}\n", self.history.join("\n"));
                let _ = std::fs::write(path, body);
            }
        }

        pub fn read_line<F>(&self, prompt: &str, completions: F) -> Option<String>
        where
            F: Fn() -> Vec<String>,
        {
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            {
                if let Some(res) = self.read_line_raw_tty(prompt, &completions) {
                    return res;
                }
            }
            let _ = &completions;
            print!("{prompt}");
            let _ = io::stdout().flush();
            let mut line = String::new();
            match io::stdin().lock().read_line(&mut line) {
                Ok(0) | Err(_) => None,
                Ok(_) => {
                    while line.ends_with(['\n', '\r']) {
                        line.pop();
                    }
                    Some(line)
                }
            }
        }

        #[cfg(any(target_os = "macos", target_os = "linux"))]
        fn read_line_raw_tty<F>(&self, prompt: &str, completions: &F) -> Option<Option<String>>
        where
            F: Fn() -> Vec<String>,
        {
            let _guard = posix_tty::RawModeGuard::enter()?;

            let mut chars: Vec<char> = Vec::new();
            let mut cursor = 0usize;
            let mut history_idx = self.history.len();
            let mut saved_draft = String::new();

            let redraw = |chars: &[char], cursor: usize| {
                let line_str: String = chars.iter().collect();
                let back = chars.len().saturating_sub(cursor);
                let mut seq = format!("\r\x1b[2K{prompt}{line_str}");
                if back > 0 {
                    seq.push_str(&format!("\x1b[{back}D"));
                }
                let mut out = io::stdout();
                let _ = out.write_all(seq.as_bytes());
                let _ = out.flush();
            };

            redraw(&chars, cursor);

            while let Some(b) = posix_tty::read_byte() {
                match b {
                    b'\n' | b'\r' => {
                        let _ = io::stdout().write_all(b"\r\n");
                        let _ = io::stdout().flush();
                        return Some(Some(chars.into_iter().collect()));
                    }
                    0x04 => {
                        // Ctrl-D: EOF on empty line, forward-delete otherwise
                        if chars.is_empty() {
                            let _ = io::stdout().write_all(b"\r\n");
                            let _ = io::stdout().flush();
                            return Some(None);
                        }
                        if cursor < chars.len() {
                            chars.remove(cursor);
                            redraw(&chars, cursor);
                        }
                    }
                    0x03 => {
                        // Ctrl-C: cancel current line
                        let _ = io::stdout().write_all(b"^C\r\n");
                        let _ = io::stdout().flush();
                        return Some(Some(String::new()));
                    }
                    0x01 => {
                        // Ctrl-A: beginning of line
                        cursor = 0;
                        redraw(&chars, cursor);
                    }
                    0x05 => {
                        // Ctrl-E: end of line
                        cursor = chars.len();
                        redraw(&chars, cursor);
                    }
                    0x0B => {
                        // Ctrl-K: kill to end of line
                        if cursor < chars.len() {
                            chars.truncate(cursor);
                            redraw(&chars, cursor);
                        }
                    }
                    0x15 => {
                        // Ctrl-U: kill whole line
                        chars.clear();
                        cursor = 0;
                        redraw(&chars, cursor);
                    }
                    0x17 => {
                        // Ctrl-W: delete previous token
                        let start = find_token_start(&chars, cursor);
                        if start < cursor {
                            chars.drain(start..cursor);
                            cursor = start;
                            redraw(&chars, cursor);
                        }
                    }
                    0x0C => {
                        // Ctrl-L: clear screen and redraw
                        let _ = io::stdout().write_all(b"\x1b[2J\x1b[H");
                        redraw(&chars, cursor);
                    }
                    0x7F | 0x08 => {
                        // Backspace
                        if cursor > 0 {
                            chars.remove(cursor - 1);
                            cursor -= 1;
                            redraw(&chars, cursor);
                        }
                    }
                    b'\t' => {
                        let prefix_start = find_token_start(&chars, cursor);
                        let prefix: String = chars[prefix_start..cursor].iter().collect();
                        if !prefix.is_empty() {
                            let mut set: BTreeSet<String> = completions().into_iter().collect();
                            for &s in SPECIAL_FORMS_AND_COMMANDS {
                                set.insert(s.to_string());
                            }
                            let matches: Vec<String> =
                                set.into_iter().filter(|s| s.starts_with(&prefix)).collect();
                            if matches.len() == 1 {
                                let suffix: Vec<char> =
                                    matches[0][prefix.len()..].chars().collect();
                                for ch in suffix {
                                    chars.insert(cursor, ch);
                                    cursor += 1;
                                }
                                redraw(&chars, cursor);
                            } else if matches.len() > 1 {
                                let lcp = longest_common_prefix(&matches);
                                if lcp.len() > prefix.len() {
                                    let suffix: Vec<char> = lcp[prefix.len()..].chars().collect();
                                    for ch in suffix {
                                        chars.insert(cursor, ch);
                                        cursor += 1;
                                    }
                                } else {
                                    let preview: Vec<&str> =
                                        matches.iter().take(32).map(String::as_str).collect();
                                    let msg = format!("\r\n{}\r\n", preview.join("  "));
                                    let _ = io::stdout().write_all(msg.as_bytes());
                                }
                                redraw(&chars, cursor);
                            }
                        }
                    }
                    0x1B => {
                        // CSI escape sequences: arrows, Home, End, Delete
                        if posix_tty::read_byte() != Some(b'[') {
                            continue;
                        }
                        let Some(code) = posix_tty::read_byte() else {
                            continue;
                        };
                        match code {
                            b'A' => {
                                // Up arrow
                                if history_idx > 0 {
                                    if history_idx == self.history.len() {
                                        saved_draft = chars.iter().collect();
                                    }
                                    history_idx -= 1;
                                    chars = self.history[history_idx].chars().collect();
                                    cursor = chars.len();
                                    redraw(&chars, cursor);
                                }
                            }
                            b'B' => {
                                // Down arrow
                                if history_idx < self.history.len() {
                                    history_idx += 1;
                                    chars = if history_idx == self.history.len() {
                                        saved_draft.chars().collect()
                                    } else {
                                        self.history[history_idx].chars().collect()
                                    };
                                    cursor = chars.len();
                                    redraw(&chars, cursor);
                                }
                            }
                            b'C' => {
                                // Right arrow
                                if cursor < chars.len() {
                                    cursor += 1;
                                    redraw(&chars, cursor);
                                }
                            }
                            b'D' => {
                                // Left arrow
                                if cursor > 0 {
                                    cursor -= 1;
                                    redraw(&chars, cursor);
                                }
                            }
                            b'H' => {
                                cursor = 0;
                                redraw(&chars, cursor);
                            }
                            b'F' => {
                                cursor = chars.len();
                                redraw(&chars, cursor);
                            }
                            b'3' if posix_tty::read_byte() == Some(b'~')
                                && cursor < chars.len() =>
                            {
                                chars.remove(cursor);
                                redraw(&chars, cursor);
                            }
                            _ => {}
                        }
                    }
                    _ if b >= 0x20 => {
                        let expected_len = if b < 0x80 {
                            1
                        } else if (b & 0xE0) == 0xC0 {
                            2
                        } else if (b & 0xF0) == 0xE0 {
                            3
                        } else if (b & 0xF8) == 0xF0 {
                            4
                        } else {
                            1
                        };
                        let mut utf8 = vec![b];
                        while utf8.len() < expected_len {
                            if let Some(cont) = posix_tty::read_byte() {
                                utf8.push(cont);
                            } else {
                                break;
                            }
                        }
                        for ch in String::from_utf8_lossy(&utf8).chars() {
                            chars.insert(cursor, ch);
                            cursor += 1;
                        }
                        redraw(&chars, cursor);
                    }
                    _ => {}
                }
            }

            Some(None)
        }
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn find_token_start(chars: &[char], cursor: usize) -> usize {
        let mut idx = cursor;
        while idx > 0 {
            let ch = chars[idx - 1];
            if matches!(ch, ' ' | '\t' | '(' | ')' | '[' | ']' | '\'' | '"') {
                break;
            }
            idx -= 1;
        }
        idx
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn longest_common_prefix(items: &[String]) -> String {
        let Some(first) = items.first() else {
            return String::new();
        };
        let mut prefix: Vec<char> = first.chars().collect();
        for item in &items[1..] {
            let item_chars: Vec<char> = item.chars().collect();
            let mut k = 0;
            while k < prefix.len() && k < item_chars.len() && prefix[k] == item_chars[k] {
                k += 1;
            }
            prefix.truncate(k);
            if prefix.is_empty() {
                break;
            }
        }
        prefix.into_iter().collect()
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    mod posix_tty {
        use std::ffi::{c_int, c_void};

        const STDIN_FILENO: c_int = 0;
        const TCSANOW: c_int = 0;

        #[cfg(target_os = "macos")]
        mod sys {
            pub type TcFlag = u64;
            pub const ICANON: TcFlag = 0x0000_0100;
            pub const ECHO: TcFlag = 0x0000_0008;
            pub const VMIN: usize = 16;
            pub const VTIME: usize = 17;

            #[repr(C)]
            #[derive(Clone, Copy)]
            pub struct Termios {
                pub c_iflag: TcFlag,
                pub c_oflag: TcFlag,
                pub c_cflag: TcFlag,
                pub c_lflag: TcFlag,
                pub c_cc: [u8; 20],
                pub c_ispeed: u64,
                pub c_ospeed: u64,
            }
        }

        #[cfg(target_os = "linux")]
        mod sys {
            pub type TcFlag = u32;
            pub const ICANON: TcFlag = 0x0000_0002;
            pub const ECHO: TcFlag = 0x0000_0008;
            pub const VMIN: usize = 6;
            pub const VTIME: usize = 5;

            #[repr(C)]
            #[derive(Clone, Copy)]
            pub struct Termios {
                pub c_iflag: TcFlag,
                pub c_oflag: TcFlag,
                pub c_cflag: TcFlag,
                pub c_lflag: TcFlag,
                pub c_line: u8,
                pub c_cc: [u8; 32],
                pub c_ispeed: u32,
                pub c_ospeed: u32,
            }
        }

        unsafe extern "C" {
            fn isatty(fd: c_int) -> c_int;
            fn tcgetattr(fd: c_int, termios_p: *mut sys::Termios) -> c_int;
            fn tcsetattr(
                fd: c_int,
                optional_actions: c_int,
                termios_p: *const sys::Termios,
            ) -> c_int;
            fn read(fd: c_int, buf: *mut c_void, count: usize) -> isize;
        }

        pub struct RawModeGuard {
            orig: sys::Termios,
        }

        impl RawModeGuard {
            pub fn enter() -> Option<Self> {
                // SAFETY: `isatty(STDIN_FILENO)` has no memory preconditions.
                if unsafe { isatty(STDIN_FILENO) } == 0 {
                    return None;
                }
                let mut orig = std::mem::MaybeUninit::<sys::Termios>::zeroed();
                // SAFETY: `orig` is a valid aligned pointer to `Termios` for `tcgetattr` to initialize.
                if unsafe { tcgetattr(STDIN_FILENO, orig.as_mut_ptr()) } != 0 {
                    return None;
                }
                // SAFETY: `tcgetattr` succeeded, so `orig` is fully initialized.
                let orig = unsafe { orig.assume_init() };
                let mut raw = orig;
                raw.c_lflag &= !(sys::ICANON | sys::ECHO);
                raw.c_cc[sys::VMIN] = 1;
                raw.c_cc[sys::VTIME] = 0;
                // SAFETY: `raw` is a valid initialized `Termios` struct passed to `tcsetattr`.
                if unsafe { tcsetattr(STDIN_FILENO, TCSANOW, &raw) } != 0 {
                    return None;
                }
                Some(Self { orig })
            }
        }

        impl Drop for RawModeGuard {
            fn drop(&mut self) {
                // SAFETY: Restores the saved `Termios` configuration on stdin.
                unsafe {
                    let _ = tcsetattr(STDIN_FILENO, TCSANOW, &self.orig);
                }
            }
        }

        pub fn read_byte() -> Option<u8> {
            let mut b = 0u8;
            // SAFETY: Reads a single byte into stack variable `b` from stdin.
            let n = unsafe { read(STDIN_FILENO, (&mut b as *mut u8).cast::<c_void>(), 1) };
            if n == 1 { Some(b) } else { None }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn balanced_input_handles_block_comments_strings_and_brackets() {
            assert!(is_balanced_input("(+ 1 2)"));
            assert!(!is_balanced_input("(+ 1 2"));
            assert!(is_balanced_input("(+ 1 #| unclosed ( paren |# 2)"));
            assert!(!is_balanced_input("(+ 1 #| nested #| block |# 2)"));
            assert!(is_balanced_input("(+ 1 #| nested #| block |# |# 2)"));
            assert!(is_balanced_input(r#"(display "hello (world")"#));
            assert!(!is_balanced_input(r#"(display "unterminated)"#));
            assert!(is_balanced_input("(let ([x 1]) x)"));
            assert!(!is_balanced_input("(let ([x 1])"));
        }
    }
}

fn print_help() {
    println!("macros-scheme REPL commands:");
    println!("  :help              Show this help message");
    println!("  :disasm <expr>     Disassemble bytecode for <expr>");
    println!("  :time <expr>       Evaluate <expr> and print elapsed time");
    println!("  :gc                Run a full mark-and-sweep GC cycle");
    println!("  :jit               Show native JIT statistics");
    println!("  :stats             Show GC heap & last instruction count");
    println!("  :fuel <n|off>      Set or disable VM instruction fuel limit");
    println!("  :sandbox [path]    Show current sandbox JSON or load from <path>");
    println!("  :load <path>       Load and evaluate a Scheme file");
    println!("  :env [filter]      List defined global symbols");
    println!("  :history           Show recent command history");
    println!("  :quit              Exit the REPL");
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut sandbox_file: Option<String> = None;
    let mut eval_expr: Option<String> = None;
    let mut script_file: Option<String> = None;
    let mut jit_enabled = true;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-e" | "--eval" => {
                i += 1;
                if i < args.len() {
                    eval_expr = Some(args[i].clone());
                } else {
                    eprintln!("error: -e expects an expression");
                    std::process::exit(1);
                }
            }
            "--sandbox" => {
                i += 1;
                if i < args.len() {
                    sandbox_file = Some(args[i].clone());
                } else {
                    eprintln!("error: --sandbox expects a JSON file path");
                    std::process::exit(1);
                }
            }
            "--no-jit" => {
                jit_enabled = false;
            }
            "-h" | "--help" => {
                println!(
                    "Usage: macros-scheme-repl [--sandbox policy.json] [--no-jit] [-e expr | file.scm]"
                );
                return;
            }
            other => {
                script_file = Some(other.to_string());
            }
        }
        i += 1;
    }

    let jit_cfg = if jit_enabled {
        JITTieringConfig::default()
    } else {
        JITTieringConfig::DISABLED
    };

    let mut engine = if let Some(ref path) = sandbox_file {
        match Engine::from_sandbox_file(path, jit_cfg) {
            Ok(e) => e,
            Err(err) => {
                eprintln!("error loading sandbox '{path}': {err}");
                std::process::exit(1);
            }
        }
    } else {
        // Interactive developer REPL running the user's own code: trusted host
        // context. Use --sandbox <policy.json> for a restricted engine.
        Engine::with_config(SandboxConfig::unrestricted(), jit_cfg)
    };

    if let Some(expr) = eval_expr {
        match engine.eval_named(&expr, "<cli>") {
            Ok(val) => {
                if !matches!(val, SchemeValue::Void) {
                    println!("{val}");
                }
            }
            Err(err) => {
                eprintln!("{}", engine.format_error(&err));
                std::process::exit(1);
            }
        }
        return;
    }

    if let Some(path) = script_file {
        let src = match std::fs::read_to_string(&path) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("error reading '{path}': {e}");
                std::process::exit(1);
            }
        };
        match engine.eval_named(&src, &path) {
            Ok(val) => {
                if !matches!(val, SchemeValue::Void) {
                    println!("{val}");
                }
            }
            Err(err) => {
                eprintln!("{}", engine.format_error(&err));
                std::process::exit(1);
            }
        }
        return;
    }

    let jit_arch = if cfg!(target_arch = "aarch64") {
        "ARM64 JIT"
    } else if cfg!(target_arch = "x86_64") {
        "x86-64 JIT"
    } else {
        "JIT"
    };
    println!(
        "macros-scheme v{} ({jit_arch}: {}) — type :help for commands, :quit to exit",
        env!("CARGO_PKG_VERSION"),
        if engine.jit_statistics().jit_memory_available && jit_enabled {
            "enabled"
        } else {
            "interpreter"
        }
    );

    let mut editor = line_editor::LineEditor::new();
    let mut buffer = String::new();

    loop {
        let prompt = if buffer.is_empty() {
            "scheme> "
        } else {
            "   ...> "
        };
        let globals_snapshot = engine.global_names();
        let Some(line) = editor.read_line(prompt, || globals_snapshot.clone()) else {
            break;
        };

        let trimmed = line.trim();
        if buffer.is_empty() && trimmed.is_empty() {
            continue;
        }

        if buffer.is_empty() && trimmed.starts_with(':') {
            let mut parts = trimmed.splitn(2, char::is_whitespace);
            let cmd = parts.next().unwrap_or("");
            let arg = parts.next().unwrap_or("").trim();
            match cmd {
                ":quit" | ":q" | ":exit" => break,
                ":help" | ":h" => print_help(),
                ":gc" => {
                    let before = engine.heap_statistics();
                    engine.collect_garbage();
                    let after = engine.heap_statistics();
                    println!(
                        "GC: {} -> {} objects ({} -> {} bytes, total runs: {})",
                        before.live_objects,
                        after.live_objects,
                        before.estimated_bytes,
                        after.estimated_bytes,
                        after.collections_count
                    );
                }
                ":jit" => {
                    let st = engine.jit_statistics();
                    println!(
                        "JIT available: {}, compiled: {}, native calls: {}, OSR entries: {}, deopts: {}",
                        st.jit_memory_available,
                        st.compiled_functions,
                        st.native_invocations,
                        st.osr_entries,
                        st.deoptimizations
                    );
                }
                ":stats" => {
                    let hs = engine.heap_statistics();
                    println!(
                        "Heap: {} live objects, {} bytes (threshold: {}, collections: {}), last eval instructions: {}",
                        hs.live_objects,
                        hs.estimated_bytes,
                        hs.gc_threshold_bytes,
                        hs.collections_count,
                        engine.last_instruction_count()
                    );
                }
                ":disasm" => match engine.disassemble(arg) {
                    Ok(out) => println!("{out}"),
                    Err(e) => eprintln!("{}", engine.format_error(&e)),
                },
                ":time" => {
                    let t0 = Instant::now();
                    match engine.eval_named(arg, "<repl>") {
                        Ok(val) => {
                            let elapsed = t0.elapsed();
                            if !matches!(val, SchemeValue::Void) {
                                println!("{val}");
                            }
                            println!(
                                ";; {:.3} ms ({} instructions)",
                                elapsed.as_secs_f64() * 1000.0,
                                engine.last_instruction_count()
                            );
                        }
                        Err(e) => eprintln!("{}", engine.format_error(&e)),
                    }
                }
                ":fuel" => {
                    let mut cfg = engine.sandbox().clone();
                    if arg.eq_ignore_ascii_case("off") || arg.is_empty() {
                        cfg.instruction_limit = None;
                        engine.set_sandbox(cfg);
                        println!("Instruction fuel limit disabled.");
                    } else if let Ok(n) = arg.parse::<usize>() {
                        cfg.instruction_limit = Some(n);
                        engine.set_sandbox(cfg);
                        println!("Instruction fuel limit set to {n}.");
                    } else {
                        eprintln!("Usage: :fuel <number|off>");
                    }
                }
                ":sandbox" => {
                    if arg.is_empty() {
                        println!("{}", engine.sandbox().to_json(true));
                    } else {
                        match SandboxConfig::from_file(arg) {
                            Ok(cfg) => {
                                engine.set_sandbox(cfg);
                                println!("Loaded sandbox policy from {arg}");
                            }
                            Err(e) => eprintln!("Failed to load sandbox: {e}"),
                        }
                    }
                }
                ":load" => match std::fs::read_to_string(arg) {
                    Ok(src) => match engine.eval_named(&src, arg) {
                        Ok(val) => {
                            if !matches!(val, SchemeValue::Void) {
                                println!("{val}");
                            }
                        }
                        Err(e) => eprintln!("{}", engine.format_error(&e)),
                    },
                    Err(e) => eprintln!("Failed to read '{arg}': {e}"),
                },
                ":env" => {
                    let names = if arg.is_empty() {
                        engine.global_names()
                    } else {
                        engine.apropos(arg)
                    };
                    println!("{}", names.join("  "));
                }
                ":history" => {
                    let hist = editor.history();
                    let start = hist.len().saturating_sub(25);
                    for (idx, item) in hist[start..].iter().enumerate() {
                        println!("{:4}: {item}", start + idx + 1);
                    }
                }
                _ => eprintln!("Unknown command '{cmd}'. Type :help for commands."),
            }
            continue;
        }

        if !buffer.is_empty() {
            buffer.push('\n');
        }
        buffer.push_str(&line);

        if !line_editor::is_balanced_input(&buffer) {
            continue;
        }

        let expr = std::mem::take(&mut buffer);
        editor.append_history(&expr);

        match engine.eval_named(&expr, "<repl>") {
            Ok(val) => {
                if !matches!(val, SchemeValue::Void) {
                    println!("{val}");
                }
            }
            Err(err) => {
                eprintln!("{}", engine.format_error(&err));
            }
        }
        let _ = io::stdout().flush();
    }
}
