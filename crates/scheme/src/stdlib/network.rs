use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::Duration;

use crate::frontend::{SchemeError, SchemeResult};
use crate::runtime::VM;
#[cfg(feature = "async")]
use crate::runtime::VMAsyncResult;
use crate::runtime::sandbox::NetworkPolicy;
use crate::value::Value;
use crate::value::heap_objects::{
    ControlPrimitiveKind, HashMapKey, HashMapObject, HeapObject, NativeArity,
};

/// Request passed to an `HttpTransport`.
#[derive(Debug, Clone)]
pub struct HttpRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    pub timeout_seconds: f64,
}

/// Raw HTTP response returned by an `HttpTransport`.
#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// Pluggable HTTP/HTTPS transport trait.
///
/// Ships with pure-Rust `Http1Transport` (zero dependencies, HTTP/1.1 + chunked decoding +
/// redirect SSRF validation). Host applications (like the Macros editor with its `net` crate,
/// or test suites with mock servers) can inject a custom `HttpTransport` via `engine.set_http_transport(...)`.
pub trait HttpTransport: Send + Sync {
    fn execute(
        &self,
        request: &HttpRequest,
        policy: &NetworkPolicy,
    ) -> Result<HttpResponse, String>;
}

/// Pure-Rust HTTP/1.1 client over `std::net::TcpStream` with redirect validation,
/// chunked transfer decoding, timeouts, and `max_response_bytes` enforcement.
pub struct Http1Transport;

impl HttpTransport for Http1Transport {
    fn execute(
        &self,
        request: &HttpRequest,
        policy: &NetworkPolicy,
    ) -> Result<HttpResponse, String> {
        let mut current_url = request.url.clone();
        let mut current_method = request.method.clone();
        let mut current_body = request.body.clone();
        let max_redirects = 10;

        for _hop in 0..=max_redirects {
            if !policy.allows_url(&current_url) {
                return Err(format!("REDIRECT_DENIED:{current_url}"));
            }
            let parsed = parse_http_url(&current_url)?;
            if parsed.scheme != "http" {
                return Err(format!(
                    "scheme '{}' requires a TLS-capable HttpTransport configured on the engine",
                    parsed.scheme
                ));
            }
            let resp = execute_single_http1(
                &parsed,
                &current_method,
                &request.headers,
                current_body.as_deref(),
                request.timeout_seconds,
                policy.max_response_bytes,
            )?;

            if matches!(resp.status, 301 | 302 | 303 | 307 | 308)
                && let Some((_, loc)) = resp
                    .headers
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("location"))
            {
                let next_url = resolve_redirect_url(&parsed, loc);
                if !policy.allows_url(&next_url) {
                    return Err(format!("REDIRECT_DENIED:{next_url}"));
                }
                if resp.status == 303 {
                    current_method = "GET".to_string();
                    current_body = None;
                }
                current_url = next_url;
                continue;
            }
            return Ok(resp);
        }
        Err("too many HTTP redirects".to_string())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedUrl {
    pub scheme: String,
    pub host: String,
    pub port: u16,
    pub path_and_query: String,
}

pub fn parse_http_url(url: &str) -> Result<ParsedUrl, String> {
    let (scheme, rest) = url
        .split_once("://")
        .ok_or_else(|| format!("invalid URL '{url}'"))?;
    let scheme_lc = scheme.to_ascii_lowercase();
    let (authority, path_and_query) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    let default_port = if scheme_lc == "https" { 443 } else { 80 };
    let (host, port) = if let Some(stripped) = host_port.strip_prefix('[') {
        let (h, after) = stripped
            .split_once(']')
            .ok_or_else(|| format!("invalid IPv6 host in '{url}'"))?;
        let p = if let Some(p_str) = after.strip_prefix(':') {
            p_str
                .parse::<u16>()
                .map_err(|_| format!("invalid port in '{url}'"))?
        } else {
            default_port
        };
        (h.to_string(), p)
    } else if let Some((h, p_str)) = host_port.rsplit_once(':') {
        let p = p_str
            .parse::<u16>()
            .map_err(|_| format!("invalid port in '{url}'"))?;
        (h.to_string(), p)
    } else {
        (host_port.to_string(), default_port)
    };
    if host.is_empty() {
        return Err(format!("missing host in URL '{url}'"));
    }
    Ok(ParsedUrl {
        scheme: scheme_lc,
        host,
        port,
        path_and_query: path_and_query.to_string(),
    })
}

pub fn resolve_redirect_url(base: &ParsedUrl, location: &str) -> String {
    if location.contains("://") {
        location.to_string()
    } else if location.starts_with('/') {
        let port_part = if (base.scheme == "http" && base.port == 80)
            || (base.scheme == "https" && base.port == 443)
        {
            String::new()
        } else {
            format!(":{}", base.port)
        };
        format!("{}://{}{}{}", base.scheme, base.host, port_part, location)
    } else {
        format!("{}://{}:{}/{}", base.scheme, base.host, base.port, location)
    }
}

fn execute_single_http1(
    url: &ParsedUrl,
    method: &str,
    headers: &[(String, String)],
    body: Option<&[u8]>,
    timeout_secs: f64,
    max_response_bytes: Option<usize>,
) -> Result<HttpResponse, String> {
    let timeout = Duration::from_secs_f64(timeout_secs.max(0.05));
    let addr = format!("{}:{}", url.host, url.port)
        .to_socket_addrs()
        .map_err(|e| format!("DNS resolution failed: {e}"))?
        .next()
        .ok_or_else(|| "no socket addresses resolved".to_string())?;

    let mut stream =
        TcpStream::connect_timeout(&addr, timeout).map_err(|e| format!("connect failed: {e}"))?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));

    let mut req = format!("{method} {} HTTP/1.1\r\n", url.path_and_query);
    let has_host = headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("host"));
    if !has_host {
        if url.port == 80 {
            req.push_str(&format!("Host: {}\r\n", url.host));
        } else {
            req.push_str(&format!("Host: {}:{}\r\n", url.host, url.port));
        }
    }
    req.push_str("Connection: close\r\n");
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    if let Some(b) = body {
        let has_cl = headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("content-length"));
        if !has_cl {
            req.push_str(&format!("Content-Length: {}\r\n", b.len()));
        }
    }
    req.push_str("\r\n");
    stream
        .write_all(req.as_bytes())
        .map_err(|e| format!("write headers failed: {e}"))?;
    if let Some(b) = body {
        stream
            .write_all(b)
            .map_err(|e| format!("write body failed: {e}"))?;
    }
    let _ = stream.flush();

    let mut reader = BufReader::new(stream);
    read_http1_response(&mut reader, max_response_bytes)
}

/// Parses an HTTP/1.1 response (status line, headers, and fixed-length / chunked / EOF body)
/// from `reader`, enforcing `max_response_bytes` without pre-allocating untrusted lengths.
pub fn read_http1_response<R: BufRead>(
    reader: &mut R,
    max_response_bytes: Option<usize>,
) -> Result<HttpResponse, String> {
    let mut status_line = String::new();
    reader
        .read_line(&mut status_line)
        .map_err(|e| format!("read status failed: {e}"))?;
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| format!("malformed HTTP status line: '{}'", status_line.trim()))?;

    let mut resp_headers = Vec::new();
    let mut content_length: Option<usize> = None;
    let mut is_chunked = false;
    loop {
        let mut line = String::new();
        let n = reader
            .read_line(&mut line)
            .map_err(|e| format!("read header failed: {e}"))?;
        if n == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if resp_headers.len() >= 1024 {
            return Err("too many HTTP response headers".to_string());
        }
        if let Some((k, v)) = line.split_once(':') {
            let klc = k.trim().to_ascii_lowercase();
            let val = v.trim().to_string();
            if klc == "content-length" {
                content_length = val.parse().ok();
            } else if klc == "transfer-encoding" && val.to_ascii_lowercase().contains("chunked") {
                is_chunked = true;
            }
            resp_headers.push((klc, val));
        }
    }

    let limit = max_response_bytes.unwrap_or(usize::MAX);
    let mut resp_body = Vec::new();

    if is_chunked {
        let mut buf = [0u8; 4096];
        loop {
            let mut size_line = String::new();
            let n = reader
                .read_line(&mut size_line)
                .map_err(|e| format!("read chunk size failed: {e}"))?;
            if n == 0 {
                return Err("unexpected EOF reading chunk size".to_string());
            }
            let hex = size_line.split(';').next().unwrap_or("").trim();
            let chunk_size = usize::from_str_radix(hex, 16)
                .map_err(|_| format!("invalid chunk size '{hex}'"))?;
            if chunk_size == 0 {
                break;
            }
            if resp_body.len().saturating_add(chunk_size) > limit {
                return Err(format!("RESPONSE_TOO_LARGE:{limit}"));
            }
            let mut remaining = chunk_size;
            while remaining > 0 {
                let want = remaining.min(buf.len());
                let got = reader
                    .read(&mut buf[..want])
                    .map_err(|e| format!("read chunk body failed: {e}"))?;
                if got == 0 {
                    return Err("unexpected EOF reading chunk body".to_string());
                }
                resp_body.extend_from_slice(&buf[..got]);
                remaining -= got;
            }
            let mut crlf = [0u8; 2];
            let _ = reader.read_exact(&mut crlf);
        }
    } else if let Some(cl) = content_length {
        if cl > limit {
            return Err(format!("RESPONSE_TOO_LARGE:{limit}"));
        }
        let mut buf = [0u8; 4096];
        let mut remaining = cl;
        while remaining > 0 {
            let want = remaining.min(buf.len());
            let got = reader
                .read(&mut buf[..want])
                .map_err(|e| format!("read body failed: {e}"))?;
            if got == 0 {
                return Err("unexpected EOF reading response body".to_string());
            }
            resp_body.extend_from_slice(&buf[..got]);
            remaining -= got;
        }
    } else {
        let mut buf = [0u8; 4096];
        loop {
            let n = reader
                .read(&mut buf)
                .map_err(|e| format!("read body failed: {e}"))?;
            if n == 0 {
                break;
            }
            if resp_body.len().saturating_add(n) > limit {
                return Err(format!("RESPONSE_TOO_LARGE:{limit}"));
            }
            resp_body.extend_from_slice(&buf[..n]);
        }
    }

    Ok(HttpResponse {
        status,
        headers: resp_headers,
        body: resp_body,
    })
}

pub fn install(vm: &mut VM) {
    install_url_helpers(vm);
    install_http(vm);
}

fn install_url_helpers(vm: &mut VM) {
    vm.register_native(
        "url-encode",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let s = vm.expect_string(args[0], "url-encode")?;
            let mut out = String::with_capacity(s.len());
            for &b in s.as_bytes() {
                if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
                    out.push(b as char);
                } else {
                    out.push_str(&format!("%{b:02X}"));
                }
            }
            vm.alloc_with_gc(|h| h.make_string(out.clone()))
        },
    );

    vm.register_native(
        "url-decode",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let s = vm.expect_string(args[0], "url-decode")?;
            let bytes = s.as_bytes();
            let mut out = Vec::with_capacity(bytes.len());
            let mut i = 0;
            while i < bytes.len() {
                if bytes[i] == b'+' {
                    out.push(b' ');
                    i += 1;
                } else if bytes[i] == b'%' && i + 2 < bytes.len() {
                    if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                        out.push((hi << 4) | lo);
                        i += 3;
                    } else {
                        out.push(bytes[i]);
                        i += 1;
                    }
                } else {
                    out.push(bytes[i]);
                    i += 1;
                }
            }
            let decoded = String::from_utf8_lossy(&out).into_owned();
            vm.alloc_with_gc(|h| h.make_string(decoded.clone()))
        },
    );
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn install_http(vm: &mut VM) {
    vm.register_native(
        "http-get",
        NativeArity::Range(1, 2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let url = vm.expect_string(args[0], "http-get")?;
            let headers = if args.len() == 2 {
                extract_headers(args[1], vm, "http-get")?
            } else {
                Vec::new()
            };
            perform_http_request(vm, "GET", &url, headers, None, None, "http-get")
        },
    );

    vm.register_native(
        "http-post",
        NativeArity::Range(2, 3),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let url = vm.expect_string(args[0], "http-post")?;
            let body = extract_optional_body(args[1], vm, "http-post")?;
            let headers = if args.len() == 3 {
                extract_headers(args[2], vm, "http-post")?
            } else {
                Vec::new()
            };
            perform_http_request(vm, "POST", &url, headers, body, None, "http-post")
        },
    );

    vm.register_native(
        "http-request",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let opts = vm
                .heap
                .as_hash_map(args[0])
                .ok_or_else(|| {
                    SchemeError::type_err(
                        "hash-map options",
                        vm.type_name(args[0]),
                        Some("http-request"),
                        vm.current_span(),
                    )
                })?
                .entries
                .clone();

            let lookup = |vm: &mut VM, key_name: &str| -> Option<Value> {
                let sym_v = vm.interner.symbol_value(key_name);
                if let Some(&(_, v)) = opts.get(&vm.heap.hash_key(sym_v)) {
                    return Some(v);
                }
                opts.get(&HashMapKey::String(key_name.to_string()))
                    .map(|&(_, v)| v)
            };

            let Some(url_val) = lookup(vm, "url") else {
                return Err(
                    vm.runtime_error("http-request: options hash-map must contain a 'url string")
                );
            };
            let url = vm.expect_string(url_val, "http-request")?;

            let method = if let Some(m_val) = lookup(vm, "method") {
                if let Some(s) = vm.heap.as_string(m_val) {
                    s.to_ascii_uppercase()
                } else if let Some(id) = m_val.as_symbol_id() {
                    vm.interner.name(id).to_ascii_uppercase()
                } else {
                    return Err(SchemeError::type_err(
                        "string or symbol",
                        vm.type_name(m_val),
                        Some("http-request method"),
                        vm.current_span(),
                    ));
                }
            } else {
                "GET".to_string()
            };

            let headers = if let Some(h_val) = lookup(vm, "headers") {
                extract_headers(h_val, vm, "http-request")?
            } else {
                Vec::new()
            };
            let body = if let Some(b_val) = lookup(vm, "body") {
                extract_optional_body(b_val, vm, "http-request")?
            } else {
                None
            };
            let timeout = lookup(vm, "timeout").and_then(|v| vm.heap.double_value(v));

            perform_http_request(vm, &method, &url, headers, body, timeout, "http-request")
        },
    );
}

fn extract_headers(value: Value, vm: &VM, context: &str) -> SchemeResult<Vec<(String, String)>> {
    let hm = vm.heap.as_hash_map(value).ok_or_else(|| {
        SchemeError::type_err(
            "hash-map",
            vm.type_name(value),
            Some(format!("{context} headers")),
            vm.current_span(),
        )
    })?;
    let mut out = Vec::with_capacity(hm.entries.len());
    for &(k, v) in hm.entries.values() {
        out.push((vm.format_value(k, false), vm.format_value(v, false)));
    }
    Ok(out)
}

fn extract_optional_body(value: Value, vm: &VM, context: &str) -> SchemeResult<Option<Vec<u8>>> {
    if value.is_nil() || value.as_bool() == Some(false) {
        return Ok(None);
    }
    if let Some(s) = vm.heap.as_string(value) {
        return Ok(Some(s.as_bytes().to_vec()));
    }
    if let Some(bv) = vm.heap.as_bytevector(value) {
        return Ok(Some(bv.clone()));
    }
    Err(SchemeError::type_err(
        "string, bytevector, or #f",
        vm.type_name(value),
        Some(format!("{context} body")),
        vm.current_span(),
    ))
}

fn map_transport_error(err: String, operation: &str) -> SchemeError {
    if let Some(url) = err.strip_prefix("REDIRECT_DENIED:") {
        return SchemeError::capability_denied(format!("network(redirect:{url})"), operation);
    }
    if let Some(limit) = err.strip_prefix("RESPONSE_TOO_LARGE:") {
        return SchemeError::runtime(
            format!("{operation}: response size exceeds sandbox maxResponseBytes ({limit})"),
            None,
        );
    }
    SchemeError::runtime(format!("{operation}: request failed: {err}"), None)
}

fn perform_http_request(
    vm: &mut VM,
    method: &str,
    url: &str,
    headers: Vec<(String, String)>,
    body: Option<Vec<u8>>,
    timeout_override: Option<f64>,
    operation: &str,
) -> SchemeResult<Value> {
    if !url.contains("://") {
        return Err(vm.runtime_error(format!("{operation}: invalid URL '{url}'")));
    }
    vm.require_network_url(url, operation)?;

    let policy = vm.sandbox.network.clone();
    let timeout = timeout_override
        .unwrap_or(policy.timeout_seconds)
        .min(policy.timeout_seconds);
    let req = HttpRequest {
        method: method.to_string(),
        url: url.to_string(),
        headers,
        body,
        timeout_seconds: timeout,
    };
    let transport: Arc<dyn HttpTransport> = Arc::clone(&vm.http_transport);
    #[cfg(feature = "async")]
    if vm.allow_async_suspension && vm.call_function_depth == 0 {
        let op_name = operation.to_string();
        vm.pending_async_suspension = Some(Box::pin(async move {
            let resp = transport
                .execute(&req, &policy)
                .map_err(|e| map_transport_error(e, &op_name))?;
            if let Some(max_b) = policy.max_response_bytes
                && resp.body.len() > max_b
            {
                return Err(SchemeError::runtime(
                    format!(
                        "{op_name}: response size {} bytes exceeds sandbox maxResponseBytes ({max_b})",
                        resp.body.len()
                    ),
                    None,
                ));
            }
            Ok(VMAsyncResult::HttpResponse {
                status: resp.status,
                headers: resp.headers,
                body: resp.body,
            })
        }));
        return Ok(Value::VOID);
    }

    let resp = transport
        .execute(&req, &policy)
        .map_err(|e| map_transport_error(e, operation))?;
    if let Some(max_b) = policy.max_response_bytes
        && resp.body.len() > max_b
    {
        return Err(vm.runtime_error(format!(
            "{operation}: response size {} bytes exceeds sandbox maxResponseBytes ({max_b})",
            resp.body.len()
        )));
    }
    build_http_response_value(vm, resp.status, &resp.headers, &resp.body)
}

pub fn build_http_response_value(
    vm: &mut VM,
    status: u16,
    headers: &[(String, String)],
    body: &[u8],
) -> SchemeResult<Value> {
    vm.heap.disable_gc();
    let res = (|| {
        let status_val = vm.heap.make_int(status as i64)?;
        let body_str = String::from_utf8_lossy(body).into_owned();
        let body_val = vm.heap.make_string(body_str)?;
        let bytes_val = vm.heap.make_bytevector(body.to_vec())?;

        let mut resp_headers = HashMap::with_capacity(headers.len());
        for (k, v) in headers {
            let ks = vm.heap.make_string(k.to_ascii_lowercase())?;
            let vs = vm.heap.make_string(v.clone())?;
            resp_headers.insert(vm.heap.hash_key(ks), (ks, vs));
        }
        let headers_val = vm
            .heap
            .allocate(HeapObject::HashMap(Box::new(HashMapObject {
                entries: resp_headers,
            })))?;

        let mut out = HashMap::with_capacity(4);
        let k_status = vm.interner.symbol_value("status");
        let k_headers = vm.interner.symbol_value("headers");
        let k_body = vm.interner.symbol_value("body");
        let k_bytes = vm.interner.symbol_value("bytes");
        out.insert(vm.heap.hash_key(k_status), (k_status, status_val));
        out.insert(vm.heap.hash_key(k_headers), (k_headers, headers_val));
        out.insert(vm.heap.hash_key(k_body), (k_body, body_val));
        out.insert(vm.heap.hash_key(k_bytes), (k_bytes, bytes_val));
        vm.heap
            .allocate(HeapObject::HashMap(Box::new(HashMapObject {
                entries: out,
            })))
    })();
    vm.heap.enable_gc();
    res
}
