//! Hand-rolled UDP DNS resolver.

// --- DNS ---------------------------------------------------------------------

/// The `nameserver`s in /etc/resolv.conf, in order, else Google public DNS.
/// macOS keeps a usable resolv.conf for the primary resolver even though
/// scutil is the system-of-record; the 8.8.8.8 fallback covers the rare empty
/// case. Unparseable entries (e.g. a link-local `fe80::1%en0`) are skipped.
fn dns_nameservers() -> Vec<std::net::IpAddr> {
    let conf = std::fs::read_to_string("/etc/resolv.conf").unwrap_or_default();
    let mut servers = parse_resolv_conf_nameservers(&conf);
    if servers.is_empty() {
        servers.push(std::net::IpAddr::from([8, 8, 8, 8]));
    }
    servers
}

/// The parseable `nameserver` addresses in resolv.conf text, in order.
pub(crate) fn parse_resolv_conf_nameservers(conf: &str) -> Vec<std::net::IpAddr> {
    conf.lines()
        .filter_map(|line| line.trim().strip_prefix("nameserver"))
        .filter_map(|rest| rest.split_whitespace().next()?.parse().ok())
        .collect()
}

/// One query/response round trip to nameserver `ns`, from a socket of the
/// matching address family (an IPv4 socket can't reach an IPv6 server).
fn dns_query(ns: std::net::IpAddr, msg: &[u8]) -> Result<Vec<u8>, String> {
    let bind = if ns.is_ipv6() { "[::]:0" } else { "0.0.0.0:0" };
    let socket = std::net::UdpSocket::bind(bind).map_err(|e| e.to_string())?;
    socket
        .set_read_timeout(Some(std::time::Duration::from_secs(5)))
        .ok();
    // `connect` filters out datagrams from anyone but the nameserver.
    socket
        .connect((ns, 53))
        .map_err(|e| format!("connect to {ns}: {e}"))?;
    socket.send(msg).map_err(|e| format!("send to {ns}: {e}"))?;
    let mut resp = vec![0u8; 4096];
    let n = socket
        .recv(&mut resp)
        .map_err(|e| format!("recv from {ns}: {e}"))?;
    resp.truncate(n);
    Ok(resp)
}

/// A hand-rolled DNS resolver over UDP (one query, one datagram). Builds the
/// query packet, sends it to the system nameserver, and parses the answer
/// section — including name compression — for the requested record type.
pub(crate) fn dns_resolve_impl(host: &str, rtype: &str) -> Result<Vec<String>, String> {
    let qtype: u16 = match rtype.to_ascii_uppercase().as_str() {
        "A" => 1,
        "NS" => 2,
        "CNAME" => 5,
        "MX" => 15,
        "TXT" => 16,
        "AAAA" => 28,
        "SRV" => 33,
        other => return Err(format!("unknown record type {other}")),
    };
    // --- build the query -------------------------------------------------
    let mut msg: Vec<u8> = Vec::with_capacity(64);
    let id: u16 = 0x4d41; // "MA" — a fixed id is fine for one blocking round trip
    msg.extend_from_slice(&id.to_be_bytes());
    msg.extend_from_slice(&0x0100u16.to_be_bytes()); // flags: standard query, RD
    msg.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT
    msg.extend_from_slice(&[0, 0, 0, 0, 0, 0]); // AN/NS/AR counts = 0
    for label in host.trim_end_matches('.').split('.') {
        if label.is_empty() || label.len() > 63 {
            return Err("bad hostname label".into());
        }
        msg.push(label.len() as u8);
        msg.extend_from_slice(label.as_bytes());
    }
    msg.push(0); // root label
    msg.extend_from_slice(&qtype.to_be_bytes());
    msg.extend_from_slice(&1u16.to_be_bytes()); // QCLASS = IN
    // --- send + receive: each nameserver in turn until one answers ---------
    let mut last_err = String::from("no nameservers");
    for ns in dns_nameservers() {
        match dns_query(ns, &msg).and_then(|resp| dns_parse_answers(&resp, qtype)) {
            Ok(records) => return Ok(records),
            Err(e) => last_err = e,
        }
    }
    Err(last_err)
}

/// Read a (possibly compression-pointer-following) domain name starting at
/// `pos`; returns the dotted name and the offset just past the name *in the
/// original stream* (pointers don't advance the outer cursor past the pointer).
fn dns_read_name(msg: &[u8], mut pos: usize) -> Result<(String, usize), String> {
    let mut labels = Vec::new();
    let mut jumped = false;
    let mut next = pos;
    let mut guard = 0;
    loop {
        guard += 1;
        if guard > 128 || pos >= msg.len() {
            return Err("malformed name".into());
        }
        let len = msg[pos] as usize;
        if len & 0xc0 == 0xc0 {
            // Compression pointer: two bytes, offset in the low 14 bits.
            if pos + 1 >= msg.len() {
                return Err("truncated pointer".into());
            }
            let ptr = (((len & 0x3f) << 8) | msg[pos + 1] as usize) & 0x3fff;
            if !jumped {
                next = pos + 2;
            }
            jumped = true;
            pos = ptr;
        } else if len == 0 {
            pos += 1;
            if !jumped {
                next = pos;
            }
            break;
        } else {
            pos += 1;
            if pos + len > msg.len() {
                return Err("truncated label".into());
            }
            labels.push(String::from_utf8_lossy(&msg[pos..pos + len]).into_owned());
            pos += len;
        }
    }
    Ok((labels.join("."), next))
}

/// Parse the answer section, returning the records matching `qtype` formatted
/// as text (A/AAAA as addresses; CNAME/NS/PTR as names; MX/SRV keep their
/// numeric fields; TXT concatenates its character-strings).
fn dns_parse_answers(msg: &[u8], qtype: u16) -> Result<Vec<String>, String> {
    if msg.len() < 12 {
        return Err("short response".into());
    }
    let qd = u16::from_be_bytes([msg[4], msg[5]]) as usize;
    let an = u16::from_be_bytes([msg[6], msg[7]]) as usize;
    let mut pos = 12;
    // Skip the question section.
    for _ in 0..qd {
        let (_, p) = dns_read_name(msg, pos)?;
        pos = p + 4; // QTYPE + QCLASS
    }
    let mut out = Vec::new();
    for _ in 0..an {
        let (_, p) = dns_read_name(msg, pos)?;
        pos = p;
        if pos + 10 > msg.len() {
            return Err("truncated RR header".into());
        }
        let rtype = u16::from_be_bytes([msg[pos], msg[pos + 1]]);
        let rdlen = u16::from_be_bytes([msg[pos + 8], msg[pos + 9]]) as usize;
        pos += 10;
        if pos + rdlen > msg.len() {
            return Err("truncated rdata".into());
        }
        let rdata = &msg[pos..pos + rdlen];
        if rtype == qtype {
            match qtype {
                1 if rdlen == 4 => {
                    out.push(format!(
                        "{}.{}.{}.{}",
                        rdata[0], rdata[1], rdata[2], rdata[3]
                    ));
                }
                28 if rdlen == 16 => {
                    let segs: Vec<String> = (0..8)
                        .map(|i| {
                            format!("{:x}", u16::from_be_bytes([rdata[i * 2], rdata[i * 2 + 1]]))
                        })
                        .collect();
                    out.push(segs.join(":"));
                }
                5 | 2 => {
                    if let Ok((name, _)) = dns_read_name(msg, pos) {
                        out.push(name);
                    }
                }
                // rdlen guards: a truncated/hostile MX (<2) or SRV (<6) rdata
                // would otherwise index a too-short `rdata` slice and panic.
                // The trailing name is read via the bounds-checked
                // `dns_read_name`, so only the fixed fields need guarding.
                15 if rdlen >= 2 => {
                    let pref = u16::from_be_bytes([rdata[0], rdata[1]]);
                    if let Ok((name, _)) = dns_read_name(msg, pos + 2) {
                        out.push(format!("{pref} {name}"));
                    }
                }
                33 if rdlen >= 6 => {
                    let prio = u16::from_be_bytes([rdata[0], rdata[1]]);
                    let weight = u16::from_be_bytes([rdata[2], rdata[3]]);
                    let port = u16::from_be_bytes([rdata[4], rdata[5]]);
                    if let Ok((name, _)) = dns_read_name(msg, pos + 6) {
                        out.push(format!("{prio} {weight} {port} {name}"));
                    }
                }
                16 => {
                    let mut text = String::new();
                    let mut i = 0;
                    while i < rdata.len() {
                        let l = rdata[i] as usize;
                        i += 1;
                        if i + l <= rdata.len() {
                            text.push_str(&String::from_utf8_lossy(&rdata[i..i + l]));
                            i += l;
                        } else {
                            break;
                        }
                    }
                    out.push(text);
                }
                _ => {}
            }
        }
        pos += rdlen;
    }
    Ok(out)
}

#[cfg(test)]
mod dns_tests {
    use super::{dns_parse_answers, dns_read_name};

    // Build a minimal DNS response: header (qd=1, an=1), a question for name
    // "a." of `qtype`, then one answer whose owner name is a compression
    // pointer back to the question, with the given `rtype`/`rdata`.
    fn response(qtype: u16, rtype: u16, rdata: &[u8]) -> Vec<u8> {
        let mut m = vec![
            0x00, 0x00, // id
            0x81, 0x80, // flags: response, RD, RA
            0x00, 0x01, // qdcount = 1
            0x00, 0x01, // ancount = 1
            0x00, 0x00, 0x00, 0x00, // ns/ar = 0
        ];
        // Question: "a." + qtype + IN
        m.extend_from_slice(&[0x01, b'a', 0x00]);
        m.extend_from_slice(&qtype.to_be_bytes());
        m.extend_from_slice(&1u16.to_be_bytes());
        // Answer: owner = pointer to offset 12 (the question name), type, IN,
        // ttl=0, rdlen, rdata.
        m.extend_from_slice(&[0xc0, 0x0c]);
        m.extend_from_slice(&rtype.to_be_bytes());
        m.extend_from_slice(&1u16.to_be_bytes());
        m.extend_from_slice(&[0, 0, 0, 0]); // ttl
        m.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
        m.extend_from_slice(rdata);
        m
    }

    #[test]
    fn short_mx_rdata_does_not_panic() {
        // MX with a 1-byte rdata (< the 2-byte preference) must be skipped,
        // not indexed — this panicked before the rdlen guard.
        let msg = response(15, 15, &[0x00]);
        let out = dns_parse_answers(&msg, 15).expect("parse");
        assert!(out.is_empty(), "short MX should yield no records: {out:?}");
    }

    #[test]
    fn short_srv_rdata_does_not_panic() {
        // SRV needs 6 fixed bytes; a 5-byte rdata must be skipped.
        let msg = response(33, 33, &[0, 0, 0, 0, 0]);
        let out = dns_parse_answers(&msg, 33).expect("parse");
        assert!(out.is_empty(), "short SRV should yield no records: {out:?}");
    }

    #[test]
    fn well_formed_mx_and_a_parse() {
        // A valid MX: preference 10 + name "mx.a." (label "mx" then pointer).
        let mut rdata = vec![0x00, 0x0a, 0x02, b'm', b'x', 0xc0, 0x0c];
        let msg = response(15, 15, &rdata);
        let out = dns_parse_answers(&msg, 15).expect("parse");
        assert_eq!(out, vec!["10 mx.a".to_string()]);
        // A record: 1.2.3.4
        rdata = vec![1, 2, 3, 4];
        let msg = response(1, 1, &rdata);
        assert_eq!(
            dns_parse_answers(&msg, 1).unwrap(),
            vec!["1.2.3.4".to_string()]
        );
    }

    #[test]
    fn compression_pointer_loop_terminates() {
        // A name that is a pointer to itself must error, not hang.
        let mut msg = vec![0u8; 14];
        msg[12] = 0xc0;
        msg[13] = 0x0c; // points at offset 12 == itself
        assert!(dns_read_name(&msg, 12).is_err());
    }
}
