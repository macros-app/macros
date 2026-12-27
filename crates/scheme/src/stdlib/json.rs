use std::collections::HashMap;

use crate::frontend::{SchemeError, SchemeResult};
use crate::runtime::VM;
use crate::value::Value;
use crate::value::heap_objects::{ControlPrimitiveKind, HashMapObject, HeapObject, NativeArity};

/// Pure-Rust RFC 8259 JSON DOM used by both `(json-parse)`/`(json-stringify)` and `SandboxConfig`.
#[derive(Debug, Clone, PartialEq)]
pub enum JsonValue {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    String(String),
    Array(Vec<JsonValue>),
    Object(Vec<(String, JsonValue)>),
}

pub fn parse_json(input: &str) -> Result<JsonValue, String> {
    let mut parser = JsonParser {
        bytes: input.as_bytes(),
        pos: 0,
    };
    let val = parser.parse_value(0)?;
    parser.skip_ws();
    if parser.pos < parser.bytes.len() {
        return Err(format!("trailing characters at byte {}", parser.pos));
    }
    Ok(val)
}

pub fn stringify_json(value: &JsonValue, pretty: bool) -> String {
    let mut out = String::new();
    write_json(value, &mut out, pretty, 0);
    out
}

fn escape_json_string(s: &str, out: &mut String) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\x08' => out.push_str("\\b"),
            '\x0C' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn write_json(value: &JsonValue, out: &mut String, pretty: bool, indent: usize) {
    match value {
        JsonValue::Null => out.push_str("null"),
        JsonValue::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        JsonValue::Int(i) => out.push_str(&i.to_string()),
        JsonValue::Float(f) => {
            if f.is_finite() {
                out.push_str(&f.to_string());
            } else {
                out.push_str("null");
            }
        }
        JsonValue::String(s) => escape_json_string(s, out),
        JsonValue::Array(items) => {
            if items.is_empty() {
                out.push_str("[]");
                return;
            }
            out.push('[');
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                if pretty {
                    out.push('\n');
                    for _ in 0..=(indent) {
                        out.push_str("  ");
                    }
                }
                write_json(item, out, pretty, indent + 1);
            }
            if pretty {
                out.push('\n');
                for _ in 0..indent {
                    out.push_str("  ");
                }
            }
            out.push(']');
        }
        JsonValue::Object(pairs) => {
            if pairs.is_empty() {
                out.push_str("{}");
                return;
            }
            out.push('{');
            for (idx, (k, v)) in pairs.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                if pretty {
                    out.push('\n');
                    for _ in 0..=(indent) {
                        out.push_str("  ");
                    }
                }
                escape_json_string(k, out);
                out.push_str(if pretty { ": " } else { ":" });
                write_json(v, out, pretty, indent + 1);
            }
            if pretty {
                out.push('\n');
                for _ in 0..indent {
                    out.push_str("  ");
                }
            }
            out.push('}');
        }
    }
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len()
            && matches!(self.bytes[self.pos], b' ' | b'\t' | b'\n' | b'\r')
        {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn parse_value(&mut self, depth: usize) -> Result<JsonValue, String> {
        if depth > 128 {
            return Err("maximum JSON nesting depth exceeded".to_string());
        }
        self.skip_ws();
        let b = self
            .peek()
            .ok_or_else(|| "unexpected end of JSON input".to_string())?;
        match b {
            b'n' => {
                if self.bytes[self.pos..].starts_with(b"null") {
                    self.pos += 4;
                    Ok(JsonValue::Null)
                } else {
                    Err(format!("invalid literal at byte {}", self.pos))
                }
            }
            b't' => {
                if self.bytes[self.pos..].starts_with(b"true") {
                    self.pos += 4;
                    Ok(JsonValue::Bool(true))
                } else {
                    Err(format!("invalid literal at byte {}", self.pos))
                }
            }
            b'f' => {
                if self.bytes[self.pos..].starts_with(b"false") {
                    self.pos += 5;
                    Ok(JsonValue::Bool(false))
                } else {
                    Err(format!("invalid literal at byte {}", self.pos))
                }
            }
            b'"' => Ok(JsonValue::String(self.parse_string()?)),
            b'[' => self.parse_array(depth),
            b'{' => self.parse_object(depth),
            b'-' | b'0'..=b'9' => self.parse_number(),
            _ => Err(format!("unexpected byte '{}' at {}", b as char, self.pos)),
        }
    }

    fn parse_string(&mut self) -> Result<String, String> {
        self.pos += 1; // '"'
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == b'"' {
                self.pos += 1;
                return Ok(out);
            }
            if b == b'\\' {
                self.pos += 1;
                if self.pos >= self.bytes.len() {
                    return Err("unterminated escape in JSON string".to_string());
                }
                let esc = self.bytes[self.pos];
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\x08'),
                    b'f' => out.push('\x0C'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let code = self.parse_hex4()?;
                        if (0xD800..=0xDBFF).contains(&code) {
                            if self.pos + 2 > self.bytes.len()
                                || self.bytes[self.pos] != b'\\'
                                || self.bytes[self.pos + 1] != b'u'
                            {
                                return Err("missing low surrogate in JSON string".to_string());
                            }
                            self.pos += 2;
                            let low = self.parse_hex4()?;
                            if !(0xDC00..=0xDFFF).contains(&low) {
                                return Err("invalid low surrogate in JSON string".to_string());
                            }
                            let cp =
                                0x10000 + (((code as u32 - 0xD800) << 10) | (low as u32 - 0xDC00));
                            let ch = char::from_u32(cp)
                                .ok_or_else(|| "invalid unicode scalar".to_string())?;
                            out.push(ch);
                        } else {
                            let ch = char::from_u32(code as u32)
                                .ok_or_else(|| "invalid unicode scalar".to_string())?;
                            out.push(ch);
                        }
                    }
                    _ => return Err(format!("invalid JSON escape '\\{}'", esc as char)),
                }
            } else if b < 0x20 {
                return Err("unescaped control character in JSON string".to_string());
            } else {
                let rest = std::str::from_utf8(&self.bytes[self.pos..])
                    .map_err(|_| "invalid UTF-8 in JSON string".to_string())?;
                let ch = rest.chars().next().unwrap();
                out.push(ch);
                self.pos += ch.len_utf8();
            }
        }
        Err("unterminated JSON string".to_string())
    }

    fn parse_hex4(&mut self) -> Result<u16, String> {
        if self.pos + 4 > self.bytes.len() {
            return Err("truncated \\uXXXX escape".to_string());
        }
        let hex = std::str::from_utf8(&self.bytes[self.pos..self.pos + 4])
            .map_err(|_| "invalid UTF-8 in \\u escape".to_string())?;
        self.pos += 4;
        u16::from_str_radix(hex, 16).map_err(|_| format!("invalid hex escape '{hex}'"))
    }

    fn parse_number(&mut self) -> Result<JsonValue, String> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        if self.peek() == Some(b'0') {
            self.pos += 1;
        } else if self.peek().is_some_and(|b| b.is_ascii_digit()) {
            while self.peek().is_some_and(|b| b.is_ascii_digit()) {
                self.pos += 1;
            }
        } else {
            return Err(format!("invalid number at byte {start}"));
        }
        let mut is_float = false;
        if self.peek() == Some(b'.') {
            is_float = true;
            self.pos += 1;
            if !self.peek().is_some_and(|b| b.is_ascii_digit()) {
                return Err(format!("invalid fraction at byte {}", self.pos));
            }
            while self.peek().is_some_and(|b| b.is_ascii_digit()) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            is_float = true;
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !self.peek().is_some_and(|b| b.is_ascii_digit()) {
                return Err(format!("invalid exponent at byte {}", self.pos));
            }
            while self.peek().is_some_and(|b| b.is_ascii_digit()) {
                self.pos += 1;
            }
        }
        let slice = std::str::from_utf8(&self.bytes[start..self.pos]).unwrap();
        if !is_float && let Ok(i) = slice.parse::<i64>() {
            return Ok(JsonValue::Int(i));
        }
        let f = slice
            .parse::<f64>()
            .map_err(|_| format!("invalid float '{slice}'"))?;
        if !f.is_finite() {
            return Err(format!("number out of finite f64 range '{slice}'"));
        }
        Ok(JsonValue::Float(f))
    }

    fn parse_array(&mut self, depth: usize) -> Result<JsonValue, String> {
        self.pos += 1; // '['
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JsonValue::Array(items));
        }
        loop {
            items.push(self.parse_value(depth + 1)?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JsonValue::Array(items));
                }
                _ => return Err(format!("expected ',' or ']' at byte {}", self.pos)),
            }
        }
    }

    fn parse_object(&mut self, depth: usize) -> Result<JsonValue, String> {
        self.pos += 1; // '{'
        let mut pairs = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JsonValue::Object(pairs));
        }
        loop {
            self.skip_ws();
            if self.peek() != Some(b'"') {
                return Err(format!("expected string key at byte {}", self.pos));
            }
            let key = self.parse_string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(format!("expected ':' at byte {}", self.pos));
            }
            self.pos += 1;
            let val = self.parse_value(depth + 1)?;
            pairs.push((key, val));
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JsonValue::Object(pairs));
                }
                _ => return Err(format!("expected ',' or '}}' at byte {}", self.pos)),
            }
        }
    }
}

pub fn install(vm: &mut VM) {
    vm.register_native(
        "json-parse",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let text = if let Some(s) = vm.heap.as_string(args[0]) {
                s.to_string()
            } else if let Some(bv) = vm.heap.as_bytevector(args[0]) {
                String::from_utf8(bv.clone())
                    .map_err(|_| vm.runtime_error("json-parse: invalid UTF-8 bytevector"))?
            } else {
                return Err(SchemeError::type_err(
                    "string or bytevector",
                    vm.type_name(args[0]),
                    Some("json-parse"),
                    vm.current_span(),
                ));
            };
            let parsed = parse_json(&text)
                .map_err(|e| vm.runtime_error(format!("json-parse: invalid JSON: {e}")))?;
            vm.heap.disable_gc();
            let res = json_to_scheme(&parsed, vm, false);
            vm.heap.enable_gc();
            res
        },
    );

    vm.register_native(
        "string->jsexpr",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let text = vm.expect_str(args[0], "string->jsexpr")?.to_string();
            let parsed = parse_json(&text)
                .map_err(|e| vm.runtime_error(format!("string->jsexpr: invalid JSON: {e}")))?;
            vm.heap.disable_gc();
            let res = json_to_scheme(&parsed, vm, true);
            vm.heap.enable_gc();
            res
        },
    );

    for &name in &["json-stringify", "value->jsexpr-string"] {
        vm.register_native(
            name,
            NativeArity::Range(1, 2),
            ControlPrimitiveKind::None,
            None,
            |vm, args| {
                let pretty = args.get(1).is_some_and(|v| v.is_truthy());
                let jv = scheme_to_json(args[0], vm, 0)?;
                let s = stringify_json(&jv, pretty);
                vm.alloc_with_gc(|h| h.make_string(s.clone()))
            },
        );
    }
}

fn json_to_scheme(jv: &JsonValue, vm: &mut VM, symbol_keys: bool) -> SchemeResult<Value> {
    match jv {
        JsonValue::Null => Ok(vm.interner.symbol_value("null")),
        JsonValue::Bool(b) => Ok(Value::from_bool(*b)),
        JsonValue::Int(i) => vm.heap.make_int(*i),
        JsonValue::Float(f) => Ok(Value::from_float(*f)),
        JsonValue::String(s) => vm.heap.make_string(s.clone()),
        JsonValue::Array(items) => {
            let mut vals = Vec::with_capacity(items.len());
            for item in items {
                vals.push(json_to_scheme(item, vm, symbol_keys)?);
            }
            vm.heap.make_list(&vals)
        }
        JsonValue::Object(pairs) => {
            let mut entries = HashMap::with_capacity(pairs.len());
            for (k, v) in pairs {
                let kv = if symbol_keys {
                    vm.interner.symbol_value(k)
                } else {
                    vm.heap.make_string(k.clone())?
                };
                let vv = json_to_scheme(v, vm, symbol_keys)?;
                entries.insert(vm.heap.hash_key(kv), (kv, vv));
            }
            vm.heap
                .allocate(HeapObject::HashMap(Box::new(HashMapObject { entries })))
        }
    }
}

fn scheme_to_json(value: Value, vm: &VM, depth: usize) -> SchemeResult<JsonValue> {
    if depth >= 128 {
        return Err(vm.runtime_error("json-stringify: maximum nesting depth exceeded"));
    }
    if value.is_nil() {
        return Ok(JsonValue::Array(Vec::new()));
    }
    if let Some(b) = value.as_bool() {
        return Ok(JsonValue::Bool(b));
    }
    if let Some(i) = vm.heap.int_value(value) {
        return Ok(JsonValue::Int(i));
    }
    if let Some(b) = vm.heap.as_bigint(value) {
        let f = b.to_f64();
        if !f.is_finite() {
            return Err(vm.runtime_error(format!(
                "json-stringify: integer too large for JSON number: {b}"
            )));
        }
        return Ok(JsonValue::Float(f));
    }
    if let Some(r) = vm.heap.as_rational(value) {
        let f = r.to_f64();
        if !f.is_finite() {
            return Err(vm.runtime_error(format!(
                "json-stringify: cannot encode non-finite rational {r}"
            )));
        }
        return Ok(JsonValue::Float(f));
    }
    if let Some(f) = value.as_float() {
        if !f.is_finite() {
            return Err(vm.runtime_error(format!(
                "json-stringify: cannot encode non-finite float {f}"
            )));
        }
        return Ok(JsonValue::Float(f));
    }
    if let Some(id) = value.as_symbol_id() {
        let name = vm.interner.name(id);
        return if name == "null" {
            Ok(JsonValue::Null)
        } else {
            Ok(JsonValue::String(name.to_string()))
        };
    }
    if let Some(s) = vm.heap.as_string(value) {
        return Ok(JsonValue::String(s.to_string()));
    }
    if value.is_pair() {
        let items = vm.list_to_vec(value, "json-stringify")?;
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            out.push(scheme_to_json(item, vm, depth + 1)?);
        }
        return Ok(JsonValue::Array(out));
    }
    if let Some(vec) = vm.heap.as_vector(value) {
        let mut out = Vec::with_capacity(vec.len());
        for &item in vec {
            out.push(scheme_to_json(item, vm, depth + 1)?);
        }
        return Ok(JsonValue::Array(out));
    }
    if let Some(hm) = vm.heap.as_hash_map(value) {
        let mut pairs = Vec::with_capacity(hm.entries.len());
        for &(k, v) in hm.entries.values() {
            let key_str = if let Some(s) = vm.heap.as_string(k) {
                s.to_string()
            } else if let Some(id) = k.as_symbol_id() {
                vm.interner.name(id).to_string()
            } else {
                return Err(SchemeError::type_err(
                    "string or symbol JSON key",
                    vm.type_name(k),
                    Some("json-stringify"),
                    vm.current_span(),
                ));
            };
            pairs.push((key_str, scheme_to_json(v, vm, depth + 1)?));
        }
        pairs.sort_by(|a, b| a.0.cmp(&b.0));
        return Ok(JsonValue::Object(pairs));
    }
    Err(SchemeError::type_err(
        "JSON-encodable value",
        vm.type_name(value),
        Some("json-stringify"),
        vm.current_span(),
    ))
}
