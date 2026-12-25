//! Socket primitives: blocking TCP / TLS / UDP and DNS over the handle
//! tables in `net`, plus the async socket and WebSocket families.

use super::*;
use net::{
    CONNS, Conn, LISTENERS, Sock, UDP, dns_resolve_impl, last_error, or_report, set_last_error,
    socket_recv_bytes_impl, socket_recv_line_impl, socket_send_impl, tcp_connect_impl, tls_wrap,
};

pub(in crate::script) fn register(reg: &mut Registrar, ctx: &EngineShared) {
    let EngineShared { queue, .. } = ctx;
    let async_ids = &ctx.ids;
    reg.section(Section::Sockets);
    // --- client sockets (blocking, engine thread) ------------------------
    // Synchronous TCP/TLS/UDP for Scheme protocol code (IMAP, SMTP, NNTP,
    // Redis, DNS …). Blocking is deliberate: protocol scripts read like prose,
    // and the engine thread already hosts blocking primitives
    // (call-process-full, grep-files) — the UI thread never waits on these. A
    // long-lived or push-driven connection (IMAP IDLE, a chat gateway) should
    // instead use the async `socket-connect-async` / `ws-connect` families,
    // which deliver inbound data to a callback off-thread.
    //
    // Received bytes come back as a byte-preserving latin-1 string
    // (char->integer = the raw byte), so binary payloads survive the boundary
    // and Scheme re-decodes text with `decode-charset` once the charset is
    // known. Outbound strings are sent as their UTF-8 bytes.
    //
    //   (tcp-connect host port connect-ms read-ms) → conn id, 0 on failure
    //   (tls-connect host port connect-ms read-ms) → conn id, 0 on failure
    //     (0 for either timeout picks a sane default; see socket-last-error)
    //   (tls-upgrade id host)     → #t once a plain conn is wrapped in TLS
    //                               (STARTTLS; `host` is the cert/SNI name)
    //   (socket-set-timeout id ms)→ #t; ms=0 blocks forever (IMAP IDLE)
    //   (socket-send id text)     → #t on full write
    //   (socket-recv-line id)     → one line incl. terminator, "" on EOF/error
    //   (socket-recv-bytes id n)  → exactly n bytes, "" on error
    //   (socket-close id)         → #t if the id existed
    //   (socket-last-error)       → the most recent failure, for messages
    //   `tls-send`/`tls-recv-*`/`tls-close` remain as aliases (compatibility).
    //
    // TCP servers:
    //   (tcp-listen host port)    → listener id, 0 on failure (port 0 = OS pick)
    //   (tcp-listener-port id)    → the bound port
    //   (tcp-accept id)           → an inbound conn id (blocks), 0 on error
    //   (tcp-listener-close id)   → #t if the id existed
    //
    // UDP datagrams:
    //   (udp-open)                → socket id bound to an ephemeral port, 0 fail
    //   (udp-send id host port hex) → #t; payload is HEX (binary-clean)
    //   (udp-recv id max)         → "host:port\n<hex>" of one datagram, "" fail
    //   (udp-close id)            → #t if the id existed
    reg.register_fn(
        "tcp-connect",
        |host: String,
         Port(port): Port,
         NonNeg(connect_ms): NonNeg,
         NonNeg(read_ms): NonNeg|
         -> usize {
            let tcp = tcp_connect_impl(&host, port, connect_ms as u64, read_ms as u64);
            or_report(tcp.map(|tcp| CONNS.insert(Conn::new(Sock::Plain(tcp)))), 0)
        },
    );
    reg.register_fn(
        "tls-connect",
        |host: String,
         Port(port): Port,
         NonNeg(connect_ms): NonNeg,
         NonNeg(read_ms): NonNeg|
         -> usize {
            let tls = tcp_connect_impl(&host, port, connect_ms as u64, read_ms as u64)
                .and_then(|tcp| tls_wrap(tcp, &host));
            or_report(
                tls.map(|tls| CONNS.insert(Conn::new(Sock::Tls(Box::new(tls))))),
                0,
            )
        },
    );
    // STARTTLS: pull the plain socket out of the table and wrap it. Any bytes
    // already buffered by prior recv calls are dropped — after a STARTTLS "OK"
    // the client must not have read past it, so a non-empty buffer here would
    // be a plaintext-injection attempt; refusing it is correct.
    reg.register_fn("tls-upgrade", |NonNeg(id): NonNeg, host: String| -> bool {
        let (tcp, pending) = {
            let mut conns = CONNS.lock();
            let Some(conn) = conns.remove(&id) else {
                set_last_error(format!("tls-upgrade: no connection {id}"));
                return false;
            };
            if !conn.reader.buffer().is_empty() || !conn.pending.is_empty() {
                conns.insert(id, conn);
                set_last_error("tls-upgrade: buffered data before TLS (injection?)".into());
                return false;
            }
            let Conn { reader, pending } = conn;
            match reader.into_inner() {
                Sock::Tls(tls) => {
                    conns.insert(
                        id,
                        Conn {
                            reader: std::io::BufReader::new(Sock::Tls(tls)),
                            pending,
                        },
                    );
                    set_last_error(format!("tls-upgrade: {id} is already TLS"));
                    return false;
                }
                Sock::Plain(tcp) => (tcp, pending),
            }
        };
        // Run the blocking TLS handshake outside `CONNS.lock()` so other
        // connections aren't stalled while the peer handshakes.
        match tls_wrap(tcp, &host) {
            Ok(tls) => {
                CONNS.lock().insert(
                    id,
                    Conn {
                        reader: std::io::BufReader::new(Sock::Tls(Box::new(tls))),
                        pending,
                    },
                );
                true
            }
            Err(e) => {
                set_last_error(e);
                false
            }
        }
    });
    reg.register_fn(
        "socket-set-timeout",
        |NonNeg(id): NonNeg, NonNeg(ms): NonNeg| -> bool {
            let conns = CONNS.lock();
            let Some(conn) = conns.get(&id) else {
                set_last_error(format!("socket-set-timeout: no connection {id}"));
                return false;
            };
            let dur = if ms == 0 {
                None
            } else {
                Some(std::time::Duration::from_millis(ms as u64))
            };
            or_report(
                conn.reader
                    .get_ref()
                    .tcp()
                    .set_read_timeout(dur)
                    .map(|()| true)
                    .map_err(|e| format!("socket-set-timeout: {e}")),
                false,
            )
        },
    );
    // `(socket-send id text)` / `(tls-send id text)` → #t when all UTF-8 bytes
    // of `text` were written and flushed to connection `id`.
    for name in ["socket-send", "tls-send"] {
        reg.register_fn(name, |NonNeg(id): NonNeg, text: String| -> bool {
            socket_send_impl(id, text.as_bytes())
        });
    }
    // `(socket-recv-line id)` / `(tls-recv-line id)` → one CRLF/LF line from
    // connection `id`, or "" on EOF/timeout/error.
    for name in ["socket-recv-line", "tls-recv-line"] {
        reg.register_fn(name, |NonNeg(id): NonNeg| -> String {
            socket_recv_line_impl(id)
        });
    }
    // `(socket-recv-bytes id n)` / `(tls-recv-bytes id n)` → up to `n` bytes
    // from connection `id` as UTF-8 (lossy), or "" on EOF/error.
    for name in ["socket-recv-bytes", "tls-recv-bytes"] {
        reg.register_fn(name, |NonNeg(id): NonNeg, NonNeg(n): NonNeg| -> String {
            socket_recv_bytes_impl(id, n)
        });
    }
    // `(socket-close id)` / `(tls-close id)` → #t if connection `id` existed
    // and was closed.
    for name in ["socket-close", "tls-close"] {
        reg.register_fn(name, |NonNeg(id): NonNeg| -> bool { CONNS.remove(id) });
    }
    // `(socket-last-error)` / `(tls-last-error)` → most recent socket/TLS error text.
    reg.register_fn("socket-last-error", last_error);
    // Alias for `socket-last-error`.
    reg.register_fn("tls-last-error", last_error);
    // TCP server.
    reg.register_fn("tcp-listen", |host: String, Port(port): Port| -> usize {
        let listener = std::net::TcpListener::bind((host.as_str(), port))
            .map_err(|e| format!("tcp-listen {host}:{port}: {e}"));
        or_report(listener.map(|l| LISTENERS.insert(l)), 0)
    });
    reg.register_fn("tcp-listener-port", |NonNeg(id): NonNeg| -> usize {
        LISTENERS
            .lock()
            .get(&id)
            .and_then(|l| l.local_addr().ok())
            .map(|a| a.port() as usize)
            .unwrap_or(0)
    });
    reg.register_fn("tcp-accept", |NonNeg(id): NonNeg| -> usize {
        // Clone the listener handle out so the accept doesn't hold the table
        // lock (which would deadlock a concurrent close or another accept).
        let listener = match LISTENERS.lock().get(&id) {
            Some(l) => l.try_clone().map_err(|e| format!("tcp-accept: {e}")),
            None => Err(format!("tcp-accept: no listener {id}")),
        };
        let accepted = listener.and_then(|l| l.accept().map_err(|e| format!("tcp-accept: {e}")));
        or_report(
            accepted.map(|(tcp, _)| CONNS.insert(Conn::new(Sock::Plain(tcp)))),
            0,
        )
    });
    reg.register_fn("tcp-listener-close", |NonNeg(id): NonNeg| -> bool {
        LISTENERS.remove(id)
    });
    // UDP.
    reg.register_fn("udp-open", || -> usize {
        let sock = std::net::UdpSocket::bind("0.0.0.0:0").map_err(|e| format!("udp-open: {e}"));
        or_report(
            sock.map(|s| {
                let _ = s.set_read_timeout(Some(std::time::Duration::from_secs(10)));
                UDP.insert(s)
            }),
            0,
        )
    });
    reg.register_fn(
        "udp-send",
        |NonNeg(id): NonNeg, host: String, Port(port): Port, hex_data: String| -> bool {
            let Ok(bytes) = crate::util::hex_decode(hex_data.trim()) else {
                set_last_error("udp-send: bad hex".into());
                return false;
            };
            // Clone the fd handle so blocking I/O never holds `UDP.lock()`.
            let sock = {
                let socks = UDP.lock();
                let Some(s) = socks.get(&id) else {
                    set_last_error(format!("udp-send: no socket {id}"));
                    return false;
                };
                match s.try_clone() {
                    Ok(c) => c,
                    Err(e) => {
                        set_last_error(format!("udp-send: {e}"));
                        return false;
                    }
                }
            };
            let sent = sock
                .send_to(&bytes, (host.as_str(), port))
                .map_err(|e| format!("udp-send: {e}"));
            or_report(sent.map(|_| true), false)
        },
    );
    reg.register_fn(
        "udp-recv",
        |NonNeg(id): NonNeg, NonNeg(max): NonNeg| -> String {
            // Clone the fd handle so up to 10s blocking `recv_from` never holds `UDP.lock()`.
            let sock = {
                let socks = UDP.lock();
                let Some(s) = socks.get(&id) else {
                    set_last_error(format!("udp-recv: no socket {id}"));
                    return String::new();
                };
                match s.try_clone() {
                    Ok(c) => c,
                    Err(e) => {
                        set_last_error(format!("udp-recv: {e}"));
                        return String::new();
                    }
                }
            };
            // A UDP datagram can't exceed ~64 KiB; clamp so a huge `max` can't
            // pre-allocate unboundedly (and 1 is the floor so recv has room).
            let mut buf = vec![0u8; max.clamp(1, 65535)];
            let received = sock
                .recv_from(&mut buf)
                .map(|(n, from)| format!("{from}\n{}", crate::util::hex_encode(&buf[..n])))
                .map_err(|e| format!("udp-recv: {e}"));
            or_report(received, String::new())
        },
    );
    reg.register_fn("udp-close", |NonNeg(id): NonNeg| -> bool { UDP.remove(id) });
    // DNS: resolve `host` for a record `type` ("A" "AAAA" "MX" "TXT" "SRV"
    // "CNAME" "NS"). Returns newline-separated records ("" = none/failure);
    // MX/SRV keep their priority/weight fields space-separated. Hand-rolled
    // over UDP to the system resolver, so no async DNS dependency.
    reg.register_fn("dns-resolve", |host: String, rtype: String| -> String {
        let records = dns_resolve_impl(&host, &rtype)
            .map(|records| records.join("\n"))
            .map_err(|e| format!("dns-resolve: {e}"));
        or_report(records, String::new())
    });
    // --- async sockets + WebSockets (off-thread, callback-driven) ---------
    // For long-lived or push-driven connections where blocking recv is wrong:
    // IMAP IDLE, chat gateways, CDP, market feeds. A worker thread owns the
    // connection and delivers inbound data to a named callback (the socket
    // analogue of `make-process`); outbound sends and close are queued to it.
    //
    //   (socket-connect-async host port tls? on-data on-close) → id, 0 on queue
    //     on-data  called with each inbound chunk, HEX-encoded (binary-clean)
    //     on-close called with the id (as a string) when the peer/we close
    //   (socket-async-send id hex)  → #t once queued; payload is HEX
    //   (socket-async-close id)     → #t once queued
    //
    //   (ws-connect url on-message on-close) → id  (url is ws:// or wss://)
    //     on-message called with each inbound TEXT message (binary decoded lossy)
    //     on-close   called with the id when the socket closes
    //   (ws-send id text)  → #t once queued
    //   (ws-close id)      → #t once queued
    {
        let q = queue.clone();
        let ids = async_ids.clone();
        reg.register_fn(
            "socket-connect-async",
            move |host: String,
                  Port(port): Port,
                  tls: bool,
                  on_data: Callback,
                  on_close: Callback|
                  -> usize {
                let id = ids.next();
                let Callback(on_data) = on_data;
                let Callback(on_close) = on_close;
                q.push(EditorCommand::SocketConnectAsync {
                    id,
                    host,
                    port,
                    tls,
                    on_data,
                    on_close,
                });
                id as usize
            },
        );
    }
    {
        let q = queue.clone();
        reg.register_fn(
            "socket-async-send",
            move |NonNeg64(id): NonNeg64, hex_data: String| -> bool {
                q.push(EditorCommand::SocketAsyncSend { id, hex: hex_data });
                true
            },
        );
    }
    {
        let q = queue.clone();
        reg.register_fn(
            "socket-async-close",
            move |NonNeg64(id): NonNeg64| -> bool {
                q.push(EditorCommand::SocketAsyncClose { id });
                true
            },
        );
    }
    register_id_cmd!(
        reg,
        queue,
        async_ids,
        "ws-connect",
        (id, url: String, Callback(on_message): Callback, Callback(on_close): Callback) => {
            EditorCommand::WsConnect {
                id,
                url,
                on_message,
                on_close,
            }
        }
    );
    {
        let q = queue.clone();
        reg.register_fn(
            "ws-send",
            move |NonNeg64(id): NonNeg64, text: String| -> bool {
                q.push(EditorCommand::WsSend { id, text });
                true
            },
        );
    }
    {
        let q = queue.clone();
        reg.register_fn("ws-close", move |NonNeg64(id): NonNeg64| -> bool {
            q.push(EditorCommand::WsClose { id });
            true
        });
    }
}
