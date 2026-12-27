use std::fs::File;
use std::io::{BufRead, Read};

use crate::bytecode::Compiler;
use crate::frontend::lexer::Lexer;
use crate::frontend::parser::Parser;
use crate::frontend::{SchemeError, SchemeResult};
use crate::runtime::VM;
use crate::runtime::sandbox::{FilesystemPolicy, SandboxCapabilities};
use crate::value::Value;
use crate::value::heap_objects::*;

pub fn install(vm: &mut VM) {
    install_predicates_and_std_ports(vm);
    install_input_primitives(vm);
    install_file_and_memory_ports(vm);
}

fn install_predicates_and_std_ports(vm: &mut VM) {
    vm.register_native(
        "input-port?",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            Ok(Value::from_bool(
                vm.heap
                    .as_port(args[0])
                    .is_some_and(|p| p.direction == PortDirection::Input),
            ))
        },
    );
    vm.register_native(
        "output-port?",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            Ok(Value::from_bool(
                vm.heap
                    .as_port(args[0])
                    .is_some_and(|p| p.direction == PortDirection::Output),
            ))
        },
    );
    vm.register_native(
        "textual-port?",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            Ok(Value::from_bool(
                vm.heap.as_port(args[0]).is_some_and(|p| !p.is_binary),
            ))
        },
    );
    vm.register_native(
        "binary-port?",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            Ok(Value::from_bool(
                vm.heap.as_port(args[0]).is_some_and(|p| p.is_binary),
            ))
        },
    );
    vm.register_native(
        "input-port-open?",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let Some(p) = vm.heap.as_port(args[0]) else {
                return Err(SchemeError::type_err(
                    "input port",
                    vm.type_name(args[0]),
                    Some("input-port-open?"),
                    vm.current_span(),
                ));
            };
            if p.direction != PortDirection::Input {
                return Err(SchemeError::type_err(
                    "input port",
                    vm.type_name(args[0]),
                    Some("input-port-open?"),
                    vm.current_span(),
                ));
            }
            Ok(Value::from_bool(!p.is_closed))
        },
    );
    vm.register_native(
        "output-port-open?",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let Some(p) = vm.heap.as_port(args[0]) else {
                return Err(SchemeError::type_err(
                    "output port",
                    vm.type_name(args[0]),
                    Some("output-port-open?"),
                    vm.current_span(),
                ));
            };
            if p.direction != PortDirection::Output {
                return Err(SchemeError::type_err(
                    "output port",
                    vm.type_name(args[0]),
                    Some("output-port-open?"),
                    vm.current_span(),
                ));
            }
            Ok(Value::from_bool(!p.is_closed))
        },
    );
    vm.register_native(
        "current-input-port",
        NativeArity::Range(0, 1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            if let Some(&port_val) = args.first() {
                let ok = vm
                    .heap
                    .as_port(port_val)
                    .is_some_and(|p| p.direction == PortDirection::Input);
                if !ok {
                    return Err(SchemeError::type_err(
                        "input port",
                        vm.type_name(port_val),
                        Some("current-input-port"),
                        vm.current_span(),
                    ));
                }
                vm.stdin_port = port_val;
                return Ok(Value::VOID);
            }
            Ok(vm.stdin_port)
        },
    );
    vm.register_native(
        "current-output-port",
        NativeArity::Range(0, 1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            if let Some(&port_val) = args.first() {
                let ok = vm
                    .heap
                    .as_port(port_val)
                    .is_some_and(|p| p.direction == PortDirection::Output);
                if !ok {
                    return Err(SchemeError::type_err(
                        "output port",
                        vm.type_name(port_val),
                        Some("current-output-port"),
                        vm.current_span(),
                    ));
                }
                vm.stdout_port = port_val;
                return Ok(Value::VOID);
            }
            Ok(vm.stdout_port)
        },
    );
    vm.register_native(
        "current-error-port",
        NativeArity::Range(0, 1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            if let Some(&port_val) = args.first() {
                let ok = vm
                    .heap
                    .as_port(port_val)
                    .is_some_and(|p| p.direction == PortDirection::Output);
                if !ok {
                    return Err(SchemeError::type_err(
                        "output port",
                        vm.type_name(port_val),
                        Some("current-error-port"),
                        vm.current_span(),
                    ));
                }
                vm.stderr_port = port_val;
                return Ok(Value::VOID);
            }
            Ok(vm.stderr_port)
        },
    );
}

fn require_open_input(vm: &VM, args: &[Value], index: usize, context: &str) -> SchemeResult<Value> {
    let port_val = args.get(index).copied().unwrap_or(vm.stdin_port);
    let ok = vm
        .heap
        .as_port(port_val)
        .is_some_and(|p| p.direction == PortDirection::Input && !p.is_closed);
    if !ok {
        return Err(SchemeError::type_err(
            "open input port",
            vm.type_name(port_val),
            Some(context),
            vm.current_span(),
        ));
    }
    Ok(port_val)
}

fn read_byte(port_val: Value, peek: bool, vm: &mut VM) -> SchemeResult<Option<u8>> {
    let err_span = vm.current_span();
    let Some(p) = vm.heap.as_port_mut(port_val) else {
        return Err(SchemeError::runtime("Corrupted port", err_span));
    };
    match &mut p.backing {
        PortBacking::BytevectorInput { bytes, pos } => {
            if *pos >= bytes.len() {
                return Ok(None);
            }
            let b = bytes[*pos];
            if !peek {
                *pos += 1;
            }
            Ok(Some(b))
        }
        PortBacking::FileInput { file, buf, pos, .. } => {
            if *pos >= buf.len() {
                let mut chunk = vec![0u8; 4096];
                let n = file
                    .read(&mut chunk)
                    .map_err(|e| SchemeError::runtime(format!("file read error: {e}"), err_span))?;
                if n == 0 {
                    return Ok(None);
                }
                chunk.truncate(n);
                *buf = chunk;
                *pos = 0;
            }
            let b = buf[*pos];
            if !peek {
                *pos += 1;
            }
            Ok(Some(b))
        }
        PortBacking::StringInput { buf, byte_offset } => {
            let bytes = buf.as_bytes();
            if *byte_offset >= bytes.len() {
                return Ok(None);
            }
            let b = bytes[*byte_offset];
            if !peek {
                *byte_offset += 1;
            }
            Ok(Some(b))
        }
        _ => Err(SchemeError::runtime(
            "Input port does not support byte streaming",
            err_span,
        )),
    }
}

fn read_char_scalar(port_val: Value, peek: bool, vm: &mut VM) -> SchemeResult<Option<char>> {
    let err_span = vm.current_span();
    let Some(p) = vm.heap.as_port_mut(port_val) else {
        return Err(SchemeError::runtime("Corrupted port", err_span));
    };
    match &mut p.backing {
        PortBacking::StringInput { buf, byte_offset } => {
            if *byte_offset >= buf.len() {
                return Ok(None);
            }
            let ch = buf[*byte_offset..].chars().next();
            if let Some(c) = ch {
                if !peek {
                    *byte_offset += c.len_utf8();
                }
                Ok(Some(c))
            } else {
                Ok(None)
            }
        }
        PortBacking::FileInput { file, buf, pos, .. } => {
            if buf.len().saturating_sub(*pos) < 4 {
                let mut remaining = if *pos < buf.len() {
                    buf[*pos..].to_vec()
                } else {
                    Vec::new()
                };
                let mut chunk = vec![0u8; 4096];
                let n = file
                    .read(&mut chunk)
                    .map_err(|e| SchemeError::runtime(format!("file read error: {e}"), err_span))?;
                if n > 0 {
                    remaining.extend_from_slice(&chunk[..n]);
                }
                *buf = remaining;
                *pos = 0;
            }
            if *pos >= buf.len() {
                return Ok(None);
            }
            let lead = buf[*pos];
            let width = if lead < 0x80 {
                1
            } else if (lead & 0xE0) == 0xC0 {
                2
            } else if (lead & 0xF0) == 0xE0 {
                3
            } else if (lead & 0xF8) == 0xF0 {
                4
            } else {
                1
            };
            let end = (*pos + width).min(buf.len());
            let s = String::from_utf8_lossy(&buf[*pos..end]);
            let ch = s.chars().next().unwrap_or('\u{FFFD}');
            if !peek {
                *pos = end;
            }
            Ok(Some(ch))
        }
        _ => Err(SchemeError::runtime(
            "Input port does not support character streaming",
            err_span,
        )),
    }
}

fn read_all_remaining_string(port_val: Value, vm: &mut VM) -> SchemeResult<String> {
    let err_span = vm.current_span();
    let Some(p) = vm.heap.as_port_mut(port_val) else {
        return Err(SchemeError::runtime("Corrupted port", err_span));
    };
    match &mut p.backing {
        PortBacking::StringInput { buf, byte_offset } => {
            if *byte_offset >= buf.len() {
                return Ok(String::new());
            }
            let rest = buf[*byte_offset..].to_string();
            *byte_offset = buf.len();
            Ok(rest)
        }
        PortBacking::FileInput { file, buf, pos, .. } => {
            let mut all = if *pos < buf.len() {
                buf[*pos..].to_vec()
            } else {
                Vec::new()
            };
            file.read_to_end(&mut all)
                .map_err(|e| SchemeError::runtime(format!("file read error: {e}"), err_span))?;
            buf.clear();
            *pos = 0;
            Ok(String::from_utf8_lossy(&all).into_owned())
        }
        _ => Err(SchemeError::runtime(
            "Port does not support reading text",
            err_span,
        )),
    }
}

fn install_input_primitives(vm: &mut VM) {
    vm.register_native(
        "read-char",
        NativeArity::Range(0, 1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let pv = require_open_input(vm, args, 0, "read-char")?;
            match read_char_scalar(pv, false, vm)? {
                Some(c) => Ok(Value::from_char(c)),
                None => Ok(Value::EOF),
            }
        },
    );
    vm.register_native(
        "peek-char",
        NativeArity::Range(0, 1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let pv = require_open_input(vm, args, 0, "peek-char")?;
            match read_char_scalar(pv, true, vm)? {
                Some(c) => Ok(Value::from_char(c)),
                None => Ok(Value::EOF),
            }
        },
    );
    vm.register_native(
        "read-line",
        NativeArity::Range(0, 1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            if args.is_empty() {
                vm.require_capability(SandboxCapabilities::STANDARD_IO, "read-line")?;
                let mut line = String::new();
                let n = std::io::stdin()
                    .lock()
                    .read_line(&mut line)
                    .map_err(|e| vm.runtime_error(format!("read-line error: {e}")))?;
                if n == 0 {
                    return Ok(Value::EOF);
                }
                while line.ends_with(['\n', '\r']) {
                    line.pop();
                }
                return vm.alloc_string(line);
            }
            let pv = require_open_input(vm, args, 0, "read-line")?;
            let mut out = String::new();
            let mut saw_any = false;
            while let Some(ch) = read_char_scalar(pv, false, vm)? {
                saw_any = true;
                if ch == '\n' {
                    break;
                }
                if ch == '\r' {
                    if read_char_scalar(pv, true, vm)? == Some('\n') {
                        let _ = read_char_scalar(pv, false, vm)?;
                    }
                    break;
                }
                out.push(ch);
            }
            if saw_any {
                vm.alloc_string(out)
            } else {
                Ok(Value::EOF)
            }
        },
    );
    vm.register_native(
        "read-string",
        NativeArity::Range(1, 2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let count = vm.expect_non_negative_int(args[0], "read-string")?;
            let pv = require_open_input(vm, args, 1, "read-string")?;
            if count == 0 {
                return vm.alloc_with_gc(|h| h.make_string(""));
            }
            let mut out = String::with_capacity(count.min(4096));
            let mut n = 0;
            while n < count {
                let Some(ch) = read_char_scalar(pv, false, vm)? else {
                    break;
                };
                out.push(ch);
                n += 1;
            }
            if n == 0 {
                Ok(Value::EOF)
            } else {
                vm.alloc_string(out)
            }
        },
    );
    vm.register_native(
        "read-u8",
        NativeArity::Range(0, 1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let pv = require_open_input(vm, args, 0, "read-u8")?;
            match read_byte(pv, false, vm)? {
                Some(b) => Ok(Value::from_fixnum_unchecked(b as i64)),
                None => Ok(Value::EOF),
            }
        },
    );
    vm.register_native(
        "peek-u8",
        NativeArity::Range(0, 1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let pv = require_open_input(vm, args, 0, "peek-u8")?;
            match read_byte(pv, true, vm)? {
                Some(b) => Ok(Value::from_fixnum_unchecked(b as i64)),
                None => Ok(Value::EOF),
            }
        },
    );
    vm.register_native(
        "read-bytevector",
        NativeArity::Range(1, 2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let count = vm.expect_non_negative_int(args[0], "read-bytevector")?;
            let pv = require_open_input(vm, args, 1, "read-bytevector")?;
            if count == 0 {
                return vm.alloc_with_gc(|h| h.make_bytevector(Vec::new()));
            }
            let mut out = Vec::with_capacity(count.min(4096));
            while out.len() < count {
                let Some(b) = read_byte(pv, false, vm)? else {
                    break;
                };
                out.push(b);
            }
            if out.is_empty() {
                Ok(Value::EOF)
            } else {
                vm.alloc_bytevector(out)
            }
        },
    );
    vm.register_native(
        "read",
        NativeArity::Range(0, 1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let pv = require_open_input(vm, args, 0, "read")?;
            let snapshot_text = match &vm.heap.as_port(pv).unwrap().backing {
                PortBacking::StringInput { buf, byte_offset } => {
                    if *byte_offset >= buf.len() {
                        return Ok(Value::EOF);
                    }
                    buf[*byte_offset..].to_string()
                }
                _ => {
                    let s = read_all_remaining_string(pv, vm)?;
                    if s.is_empty() {
                        return Ok(Value::EOF);
                    }
                    if let Some(p) = vm.heap.as_port_mut(pv) {
                        p.backing = PortBacking::StringInput {
                            buf: s.clone(),
                            byte_offset: 0,
                        };
                    }
                    s
                }
            };

            let mut lexer = Lexer::new(&snapshot_text, "<read>");
            let tokens = lexer.tokenize()?;
            let mut parser = Parser::new(tokens);
            let Some(datum) = parser.parse_next_datum()? else {
                return Ok(Value::EOF);
            };
            if let Some(p) = vm.heap.as_port_mut(pv)
                && let PortBacking::StringInput { byte_offset, .. } = &mut p.backing
            {
                *byte_offset += datum.span.end.offset;
            }
            Compiler::datum_to_value(&mut vm.heap, &mut vm.interner, &datum)
        },
    );
}

fn open_input_file(vm: &mut VM, path: &str, is_binary: bool, context: &str) -> SchemeResult<Value> {
    vm.require_file_read(path, context)?;
    let canon = FilesystemPolicy::canonicalize_path(path);
    let file = File::open(&canon)
        .map_err(|e| vm.runtime_error(format!("{context}: failed to open '{path}': {e}")))?;
    vm.heap.allocate(HeapObject::Port(Box::new(PortObject {
        direction: PortDirection::Input,
        backing: PortBacking::FileInput {
            file,
            path: path.to_string(),
            buf: Vec::new(),
            pos: 0,
        },
        is_binary,
        is_closed: false,
    })))
}

fn open_output_file(
    vm: &mut VM,
    path: &str,
    is_binary: bool,
    context: &str,
) -> SchemeResult<Value> {
    vm.require_file_write(path, context)?;
    let canon = FilesystemPolicy::canonicalize_path(path);
    let file = File::create(&canon)
        .map_err(|e| vm.runtime_error(format!("{context}: failed to create '{path}': {e}")))?;
    vm.heap.allocate(HeapObject::Port(Box::new(PortObject {
        direction: PortDirection::Output,
        backing: PortBacking::FileOutput {
            file,
            path: path.to_string(),
        },
        is_binary,
        is_closed: false,
    })))
}

fn install_file_and_memory_ports(vm: &mut VM) {
    vm.register_native(
        "open-output-string",
        NativeArity::Exact(0),
        ControlPrimitiveKind::None,
        None,
        |vm, _| {
            vm.alloc_heap_object(HeapObject::Port(Box::new(PortObject {
                direction: PortDirection::Output,
                backing: PortBacking::StringOutput(String::new()),
                is_binary: false,
                is_closed: false,
            })))
        },
    );
    vm.register_native(
        "get-output-string",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let Some(PortBacking::StringOutput(buf)) = vm.heap.as_port(args[0]).map(|p| &p.backing)
            else {
                return Err(SchemeError::type_err(
                    "output string port",
                    vm.type_name(args[0]),
                    Some("get-output-string"),
                    vm.current_span(),
                ));
            };
            let s = buf.clone();
            vm.alloc_string(s)
        },
    );
    vm.register_native(
        "open-input-string",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let s = vm.expect_string(args[0], "open-input-string")?;
            vm.alloc_heap_object(HeapObject::Port(Box::new(PortObject {
                direction: PortDirection::Input,
                backing: PortBacking::StringInput {
                    buf: s,
                    byte_offset: 0,
                },
                is_binary: false,
                is_closed: false,
            })))
        },
    );
    vm.register_native(
        "open-output-bytevector",
        NativeArity::Exact(0),
        ControlPrimitiveKind::None,
        None,
        |vm, _| {
            vm.alloc_heap_object(HeapObject::Port(Box::new(PortObject {
                direction: PortDirection::Output,
                backing: PortBacking::BytevectorOutput(Vec::new()),
                is_binary: true,
                is_closed: false,
            })))
        },
    );
    vm.register_native(
        "get-output-bytevector",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let Some(PortBacking::BytevectorOutput(bytes)) =
                vm.heap.as_port(args[0]).map(|p| &p.backing)
            else {
                return Err(SchemeError::type_err(
                    "output bytevector port",
                    vm.type_name(args[0]),
                    Some("get-output-bytevector"),
                    vm.current_span(),
                ));
            };
            let copy = bytes.clone();
            vm.alloc_bytevector(copy)
        },
    );
    vm.register_native(
        "open-input-bytevector",
        NativeArity::Exact(1),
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
                        Some("open-input-bytevector"),
                        vm.current_span(),
                    )
                })?
                .clone();
            vm.alloc_heap_object(HeapObject::Port(Box::new(PortObject {
                direction: PortDirection::Input,
                backing: PortBacking::BytevectorInput { bytes, pos: 0 },
                is_binary: true,
                is_closed: false,
            })))
        },
    );

    vm.register_native(
        "open-input-file",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let path = vm.expect_string(args[0], "open-input-file")?;
            open_input_file(vm, &path, false, "open-input-file")
        },
    );
    vm.register_native(
        "open-binary-input-file",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let path = vm.expect_string(args[0], "open-binary-input-file")?;
            open_input_file(vm, &path, true, "open-binary-input-file")
        },
    );
    vm.register_native(
        "open-output-file",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let path = vm.expect_string(args[0], "open-output-file")?;
            open_output_file(vm, &path, false, "open-output-file")
        },
    );
    vm.register_native(
        "open-binary-output-file",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let path = vm.expect_string(args[0], "open-binary-output-file")?;
            open_output_file(vm, &path, true, "open-binary-output-file")
        },
    );

    for &name in &["close-port", "close-input-port", "close-output-port"] {
        vm.register_native(
            name,
            NativeArity::Exact(1),
            ControlPrimitiveKind::None,
            None,
            move |vm, args| {
                let actual = vm.type_name(args[0]);
                let span = vm.current_span();
                let Some(p) = vm.heap.as_port_mut(args[0]) else {
                    return Err(SchemeError::type_err("port", actual, Some(name), span));
                };
                p.close();
                Ok(Value::VOID)
            },
        );
    }

    vm.register_native(
        "call-with-port",
        NativeArity::Exact(2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            if vm.heap.as_port(args[0]).is_none() {
                return Err(SchemeError::type_err(
                    "port",
                    vm.type_name(args[0]),
                    Some("call-with-port"),
                    vm.current_span(),
                ));
            }
            let res = vm.call_function(args[1], &[args[0]]);
            if let Some(p) = vm.heap.as_port_mut(args[0]) {
                p.close();
            }
            res
        },
    );
    vm.register_native(
        "call-with-input-file",
        NativeArity::Exact(2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let path = vm.expect_string(args[0], "call-with-input-file")?;
            let port_val = open_input_file(vm, &path, false, "call-with-input-file")?;
            let res = vm.call_function(args[1], &[port_val]);
            if let Some(p) = vm.heap.as_port_mut(port_val) {
                p.close();
            }
            res
        },
    );
    vm.register_native(
        "call-with-output-file",
        NativeArity::Exact(2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let path = vm.expect_string(args[0], "call-with-output-file")?;
            let port_val = open_output_file(vm, &path, false, "call-with-output-file")?;
            let res = vm.call_function(args[1], &[port_val]);
            if let Some(p) = vm.heap.as_port_mut(port_val) {
                p.close();
            }
            res
        },
    );
}
