use std::io::Write;

use crate::frontend::{SchemeError, SchemeResult};
use crate::runtime::VM;
use crate::runtime::sandbox::{FilesystemPolicy, SandboxCapabilities};
use crate::value::Value;
use crate::value::heap_objects::{ControlPrimitiveKind, NativeArity, PortBacking, PortDirection};

pub fn install(vm: &mut VM) {
    install_output_primitives(vm);
    install_filesystem_and_environment(vm);
}

pub fn emit_text(vm: &mut VM, text: &str, port: Option<Value>) -> SchemeResult<()> {
    let port_val = port.unwrap_or(vm.stdout_port);
    let is_valid = vm
        .heap
        .as_port(port_val)
        .is_some_and(|p| p.direction == PortDirection::Output && !p.is_closed);
    if !is_valid {
        return Err(SchemeError::type_err(
            "open output port",
            vm.type_name(port_val),
            Some("output"),
            vm.current_span(),
        ));
    }

    // Handle capability checks before mutably borrowing port
    enum Action {
        StringOut,
        BytesOut,
        FileOut(String),
        Stdout,
        Stderr,
        Invalid,
    }
    let action = match &vm.heap.as_port(port_val).unwrap().backing {
        PortBacking::StringOutput(_) => Action::StringOut,
        PortBacking::BytevectorOutput(_) => Action::BytesOut,
        PortBacking::FileOutput { path, .. } => Action::FileOut(path.clone()),
        PortBacking::StandardOutput => Action::Stdout,
        PortBacking::StandardError => Action::Stderr,
        _ => Action::Invalid,
    };

    match action {
        Action::StringOut => {
            if let Some(p) = vm.heap.as_port_mut(port_val)
                && let PortBacking::StringOutput(buf) = &mut p.backing
            {
                buf.push_str(text);
            }
        }
        Action::BytesOut => {
            if let Some(p) = vm.heap.as_port_mut(port_val)
                && let PortBacking::BytevectorOutput(bytes) = &mut p.backing
            {
                bytes.extend_from_slice(text.as_bytes());
            }
        }
        Action::FileOut(path) => {
            vm.require_file_write(&path, "write to file")?;
            if let Some(p) = vm.heap.as_port_mut(port_val)
                && let PortBacking::FileOutput { file, .. } = &mut p.backing
            {
                file.write_all(text.as_bytes())
                    .map_err(|e| vm.runtime_error(format!("write error: {e}")))?;
            }
        }
        Action::Stdout => {
            vm.require_capability(SandboxCapabilities::STANDARD_IO, "write to stdout")?;
            if let Some(handler) = &mut vm.output_handler {
                handler(text);
            } else {
                print!("{text}");
            }
        }
        Action::Stderr => {
            vm.require_capability(SandboxCapabilities::STANDARD_IO, "write to stderr")?;
            let _ = std::io::stderr().write_all(text.as_bytes());
        }
        Action::Invalid => {
            return Err(vm.runtime_error("Port is not writable"));
        }
    }
    Ok(())
}

pub fn emit_bytes(vm: &mut VM, data: &[u8], port: Option<Value>) -> SchemeResult<()> {
    let target = port.unwrap_or(vm.stdout_port);
    let is_valid = vm
        .heap
        .as_port(target)
        .is_some_and(|p| p.direction == PortDirection::Output && !p.is_closed);
    if !is_valid {
        return Err(SchemeError::type_err(
            "open output port",
            vm.type_name(target),
            Some("binary output"),
            vm.current_span(),
        ));
    }

    enum Action {
        BytesOut,
        FileOut(String),
        Stdout,
        Invalid,
    }
    let action = match &vm.heap.as_port(target).unwrap().backing {
        PortBacking::BytevectorOutput(_) => Action::BytesOut,
        PortBacking::FileOutput { path, .. } => Action::FileOut(path.clone()),
        PortBacking::StandardOutput => Action::Stdout,
        _ => Action::Invalid,
    };

    match action {
        Action::BytesOut => {
            if let Some(p) = vm.heap.as_port_mut(target)
                && let PortBacking::BytevectorOutput(buf) = &mut p.backing
            {
                buf.extend_from_slice(data);
            }
        }
        Action::FileOut(path) => {
            vm.require_file_write(&path, "write binary data")?;
            if let Some(p) = vm.heap.as_port_mut(target)
                && let PortBacking::FileOutput { file, .. } = &mut p.backing
            {
                file.write_all(data)
                    .map_err(|e| vm.runtime_error(format!("binary write error: {e}")))?;
            }
        }
        Action::Stdout => {
            vm.require_capability(SandboxCapabilities::STANDARD_IO, "write to stdout")?;
            std::io::stdout()
                .write_all(data)
                .map_err(|e| vm.runtime_error(format!("stdout write error: {e}")))?;
        }
        Action::Invalid => {
            return Err(vm.runtime_error("Port does not support binary output"));
        }
    }
    Ok(())
}

fn install_output_primitives(vm: &mut VM) {
    vm.register_native(
        "display",
        NativeArity::Range(1, 2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let text = vm.format_value(args[0], false);
            emit_text(vm, &text, args.get(1).copied())?;
            Ok(Value::VOID)
        },
    );
    vm.register_native(
        "write",
        NativeArity::Range(1, 2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let text = vm.format_value(args[0], true);
            emit_text(vm, &text, args.get(1).copied())?;
            Ok(Value::VOID)
        },
    );
    vm.register_native(
        "newline",
        NativeArity::Range(0, 1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            emit_text(vm, "\n", args.first().copied())?;
            Ok(Value::VOID)
        },
    );
    vm.register_native(
        "displayln",
        NativeArity::Range(1, 2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let text = format!("{}\n", vm.format_value(args[0], false));
            emit_text(vm, &text, args.get(1).copied())?;
            Ok(Value::VOID)
        },
    );
    vm.register_native(
        "write-char",
        NativeArity::Range(1, 2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let ch = vm.expect_char(args[0], "write-char")?;
            let mut buf = [0u8; 4];
            emit_text(vm, ch.encode_utf8(&mut buf), args.get(1).copied())?;
            Ok(Value::VOID)
        },
    );
    vm.register_native(
        "write-string",
        NativeArity::Range(1, 4),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let s = vm.expect_string(args[0], "write-string")?;
            let port = args.get(1).copied();
            if args.len() <= 2 {
                emit_text(vm, &s, port)?;
            } else {
                let chars: Vec<char> = s.chars().collect();
                let start = vm.expect_non_negative_int(args[2], "write-string")?;
                let end = if args.len() == 4 {
                    vm.expect_non_negative_int(args[3], "write-string")?
                } else {
                    chars.len()
                };
                if start > end || end > chars.len() {
                    return Err(vm.runtime_error(format!(
                        "write-string: slice range {start}..{end} out of bounds"
                    )));
                }
                let slice: String = chars[start..end].iter().collect();
                emit_text(vm, &slice, port)?;
            }
            Ok(Value::VOID)
        },
    );
    vm.register_native(
        "write-u8",
        NativeArity::Range(1, 2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let b = vm.expect_int(args[0], "write-u8")?;
            if !(0..=255).contains(&b) {
                return Err(vm.runtime_error(format!("write-u8: byte {b} out of range 0..255")));
            }
            emit_bytes(vm, &[b as u8], args.get(1).copied())?;
            Ok(Value::VOID)
        },
    );
    vm.register_native(
        "write-bytevector",
        NativeArity::Range(1, 4),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let bytes = vm
                .heap
                .as_bytevector(args[0])
                .ok_or_else(|| {
                    SchemeError::type_err(
                        "bytevector",
                        vm.type_name(args[0]),
                        Some("write-bytevector"),
                        vm.current_span(),
                    )
                })?
                .clone();
            let port = args.get(1).copied();
            let start = if args.len() >= 3 {
                vm.expect_non_negative_int(args[2], "write-bytevector")?
            } else {
                0
            };
            let end = if args.len() == 4 {
                vm.expect_non_negative_int(args[3], "write-bytevector")?
            } else {
                bytes.len()
            };
            if start > end || end > bytes.len() {
                return Err(vm.runtime_error(format!(
                    "write-bytevector: slice range {start}..{end} out of bounds"
                )));
            }
            emit_bytes(vm, &bytes[start..end], port)?;
            Ok(Value::VOID)
        },
    );
    vm.register_native(
        "flush-output-port",
        NativeArity::Range(0, 1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            if let Some(&port_val) = args.first() {
                let actual = vm.type_name(port_val);
                let span = vm.current_span();
                let Some(p) = vm.heap.as_port_mut(port_val) else {
                    return Err(SchemeError::type_err(
                        "open output port",
                        actual,
                        Some("flush-output-port"),
                        span,
                    ));
                };
                if p.direction != PortDirection::Output || p.is_closed {
                    return Err(SchemeError::type_err(
                        "open output port",
                        actual,
                        Some("flush-output-port"),
                        span,
                    ));
                }
                if let PortBacking::FileOutput { file, .. } = &mut p.backing {
                    let _ = file.flush();
                }
            } else {
                let _ = std::io::stdout().flush();
            }
            Ok(Value::VOID)
        },
    );
}

fn install_filesystem_and_environment(vm: &mut VM) {
    vm.register_native(
        "file-exists?",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let path = vm.expect_str(args[0], "file-exists?")?;
            vm.require_file_read(path, "file-exists?")?;
            let canon = FilesystemPolicy::canonicalize_path(path);
            Ok(Value::from_bool(canon.exists()))
        },
    );
    vm.register_native(
        "read-file",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let content = {
                let path = vm.expect_str(args[0], "read-file")?;
                vm.require_file_read(path, "read-file")?;
                let canon = FilesystemPolicy::canonicalize_path(path);
                std::fs::read_to_string(&canon)
                    .map_err(|e| vm.runtime_error(format!("read-file '{path}': {e}")))?
            };
            vm.alloc_string(content)
        },
    );
    vm.register_native(
        "write-file",
        NativeArity::Exact(2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let path = vm.expect_str(args[0], "write-file")?;
            let body = vm.expect_str(args[1], "write-file")?;
            vm.require_file_write(path, "write-file")?;
            let canon = FilesystemPolicy::canonicalize_path(path);
            std::fs::write(&canon, body)
                .map_err(|e| vm.runtime_error(format!("write-file '{path}': {e}")))?;
            Ok(Value::VOID)
        },
    );
    vm.register_native(
        "get-environment-variable",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let env_val = {
                let name = vm.expect_str(args[0], "get-environment-variable")?;
                vm.require_environment_variable(name, "get-environment-variable")?;
                std::env::var(name).ok()
            };
            match env_val {
                Some(val) => vm.alloc_string(val),
                None => Ok(Value::FALSE),
            }
        },
    );
    vm.register_native(
        "gc-collect!",
        NativeArity::Exact(0),
        ControlPrimitiveKind::None,
        None,
        |vm, _| {
            vm.collect_garbage();
            Ok(Value::VOID)
        },
    );
}
