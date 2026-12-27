use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use crate::runtime::VM;
use crate::runtime::sandbox::SandboxCapabilities;
use crate::value::heap_objects::{ControlPrimitiveKind, HashMapObject, HeapObject, NativeArity};
use crate::value::{BigInt, Value};

#[cfg(feature = "regex")]
use super::regex::Regex;

static PROCESS_START: OnceLock<Instant> = OnceLock::new();

pub fn install(vm: &mut VM) {
    let _ = PROCESS_START.get_or_init(Instant::now);
    #[cfg(feature = "regex")]
    install_regex(vm);
    install_datetime(vm);
}

#[cfg(feature = "regex")]
fn install_regex(vm: &mut VM) {
    vm.register_native(
        "regex-match?",
        NativeArity::Exact(2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let pattern = vm.expect_str(args[0], "regex-match?")?;
            let text = vm.expect_str(args[1], "regex-match?")?;
            let re = Regex::compile(pattern).map_err(|e| {
                vm.runtime_error(format!("regex-match?: invalid regex '{pattern}': {e}"))
            })?;
            Ok(Value::from_bool(re.is_match(text)))
        },
    );

    vm.register_native(
        "regex-find",
        NativeArity::Exact(2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let pattern = vm.expect_string(args[0], "regex-find")?;
            let text = vm.expect_string(args[1], "regex-find")?;
            let re = Regex::compile(&pattern).map_err(|e| {
                vm.runtime_error(format!("regex-find: invalid regex '{pattern}': {e}"))
            })?;
            let Some(m) = re.find(&text) else {
                return Ok(Value::FALSE);
            };
            let chars: Vec<char> = text.chars().collect();
            vm.heap.disable_gc();
            let res = (|| {
                let mut vals = Vec::with_capacity(m.groups.len());
                for grp in &m.groups {
                    if let Some((s, e)) = grp {
                        let sub: String = chars[*s..*e].iter().collect();
                        vals.push(vm.heap.make_string(sub)?);
                    } else {
                        vals.push(Value::FALSE);
                    }
                }
                vm.heap.make_list(&vals)
            })();
            vm.heap.enable_gc();
            res
        },
    );

    vm.register_native(
        "regex-find-all",
        NativeArity::Exact(2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let pattern = vm.expect_string(args[0], "regex-find-all")?;
            let text = vm.expect_string(args[1], "regex-find-all")?;
            let re = Regex::compile(&pattern).map_err(|e| {
                vm.runtime_error(format!("regex-find-all: invalid regex '{pattern}': {e}"))
            })?;
            let chars: Vec<char> = text.chars().collect();
            let matches = re.find_all(&text);
            vm.heap.disable_gc();
            let res = (|| {
                let mut vals = Vec::with_capacity(matches.len());
                for m in &matches {
                    if let Some((s, e)) = m.groups[0] {
                        let sub: String = chars[s..e].iter().collect();
                        vals.push(vm.heap.make_string(sub)?);
                    }
                }
                vm.heap.make_list(&vals)
            })();
            vm.heap.enable_gc();
            res
        },
    );

    vm.register_native(
        "regex-replace",
        NativeArity::Exact(3),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let out = {
                let pattern = vm.expect_str(args[0], "regex-replace")?;
                let text = vm.expect_str(args[1], "regex-replace")?;
                let replacement = vm.expect_str(args[2], "regex-replace")?;
                let re = Regex::compile(pattern).map_err(|e| {
                    vm.runtime_error(format!("regex-replace: invalid regex '{pattern}': {e}"))
                })?;
                re.replace_first(text, replacement)
            };
            vm.alloc_string(out)
        },
    );

    vm.register_native(
        "regex-replace-all",
        NativeArity::Exact(3),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let out = {
                let pattern = vm.expect_str(args[0], "regex-replace-all")?;
                let text = vm.expect_str(args[1], "regex-replace-all")?;
                let replacement = vm.expect_str(args[2], "regex-replace-all")?;
                let re = Regex::compile(pattern).map_err(|e| {
                    vm.runtime_error(format!("regex-replace-all: invalid regex '{pattern}': {e}"))
                })?;
                re.replace_all(text, replacement)
            };
            vm.alloc_string(out)
        },
    );

    vm.register_native(
        "regex-split",
        NativeArity::Exact(2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let pattern = vm.expect_string(args[0], "regex-split")?;
            let text = vm.expect_string(args[1], "regex-split")?;
            let re = Regex::compile(&pattern).map_err(|e| {
                vm.runtime_error(format!("regex-split: invalid regex '{pattern}': {e}"))
            })?;
            let pieces = re.split(&text);
            vm.heap.disable_gc();
            let res = (|| {
                let mut vals = Vec::with_capacity(pieces.len());
                for p in &pieces {
                    vals.push(vm.heap.make_string(p.clone())?);
                }
                vm.heap.make_list(&vals)
            })();
            vm.heap.enable_gc();
            res
        },
    );
}

// --- Pure-Rust Gregorian Civil Calendar Math (Howard Hinnant's exact algorithms) ---

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    (year, m as u32, d as u32)
}

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = y - if m <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m64 = m as u64;
    let doy = (153 * (if m64 > 2 { m64 - 3 } else { m64 + 9 }) + 2) / 5 + d as u64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

/// 1 = Sunday .. 7 = Saturday (matching Gregorian Calendar weekday convention).
fn weekday_from_days(days: i64) -> u32 {
    // 1970-01-01 was Thursday (weekday 5)
    let rem = (days + 4).rem_euclid(7) as u32;
    rem + 1
}

fn format_iso8601(ts: f64, force_fractional: bool) -> String {
    let whole_secs = ts.floor() as i64;
    let frac = ts - (whole_secs as f64);
    let millis = (frac * 1000.0).round() as i64;
    let (adj_secs, adj_ms) = if millis >= 1000 {
        (whole_secs + 1, millis - 1000)
    } else {
        (whole_secs, millis.max(0))
    };

    let days = adj_secs.div_euclid(86_400);
    let sod = adj_secs.rem_euclid(86_400);
    let hour = sod / 3600;
    let minute = (sod % 3600) / 60;
    let second = sod % 60;
    let (year, month, day) = civil_from_days(days);

    if force_fractional || adj_ms != 0 {
        format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{adj_ms:03}Z")
    } else {
        format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
    }
}

fn parse_iso8601(s: &str) -> Option<f64> {
    let s = s.trim();
    let (date_part, rest) = s.split_once('T').or_else(|| s.split_once('t'))?;
    let mut d_iter = date_part.split('-');
    let year: i64 = d_iter.next()?.parse().ok()?;
    let month: u32 = d_iter.next()?.parse().ok()?;
    let day: u32 = d_iter.next()?.parse().ok()?;
    if d_iter.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }

    let (time_part, tz_offset_secs): (&str, i64) =
        if let Some(t) = rest.strip_suffix('Z').or_else(|| rest.strip_suffix('z')) {
            (t, 0)
        } else {
            let idx = rest.rfind(['+', '-'])?;
            let sign = if &rest[idx..idx + 1] == "+" {
                1i64
            } else {
                -1i64
            };
            let tz = &rest[idx + 1..];
            let (th, tm) = tz.split_once(':')?;
            let h: i64 = th.parse().ok()?;
            let m: i64 = tm.parse().ok()?;
            if !(0..24).contains(&h) || !(0..60).contains(&m) {
                return None;
            }
            (&rest[..idx], sign * (h * 3600 + m * 60))
        };

    let mut t_iter = time_part.split(':');
    let hour: i64 = t_iter.next()?.parse().ok()?;
    let minute: i64 = t_iter.next()?.parse().ok()?;
    let sec_str = t_iter.next()?;
    if t_iter.next().is_some() || !(0..24).contains(&hour) || !(0..60).contains(&minute) {
        return None;
    }

    let (sec_whole, sec_frac): (i64, f64) = if let Some((w, f)) = sec_str.split_once('.') {
        if f.is_empty() || !f.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let whole: i64 = w.parse().ok()?;
        let frac: f64 = format!("0.{f}").parse().ok()?;
        (whole, frac)
    } else {
        (sec_str.parse().ok()?, 0.0)
    };
    if !(0..=60).contains(&sec_whole) {
        return None;
    }

    let days = days_from_civil(year, month, day);
    // Reject impossible calendar dates (e.g. 2025-02-29, 2026-04-31).
    if civil_from_days(days) != (year, month, day) {
        return None;
    }
    let total_secs = days * 86_400 + hour * 3600 + minute * 60 + sec_whole - tz_offset_secs;
    Some(total_secs as f64 + sec_frac)
}

fn install_datetime(vm: &mut VM) {
    vm.register_native(
        "current-second",
        NativeArity::Exact(0),
        ControlPrimitiveKind::None,
        None,
        |vm, _| {
            vm.require_capability(SandboxCapabilities::CLOCK, "current-second")?;
            let dur = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default();
            Ok(Value::from_float(dur.as_secs_f64()))
        },
    );

    vm.register_native(
        "current-inexact-milliseconds",
        NativeArity::Exact(0),
        ControlPrimitiveKind::None,
        None,
        |vm, _| {
            vm.require_capability(SandboxCapabilities::CLOCK, "current-inexact-milliseconds")?;
            let dur = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default();
            Ok(Value::from_float(dur.as_secs_f64() * 1000.0))
        },
    );

    vm.register_native(
        "time/sleep-ms",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let ms = vm.expect_non_negative_int(args[0], "time/sleep-ms")? as u64;
            let deadline = Instant::now() + std::time::Duration::from_millis(ms);
            loop {
                if vm.cancel_token.is_cancelled() {
                    return Err(crate::frontend::SchemeError::Cancelled);
                }
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                let remaining = deadline.saturating_duration_since(now);
                std::thread::sleep(remaining.min(std::time::Duration::from_millis(25)));
            }
            Ok(Value::VOID)
        },
    );

    vm.register_native(
        "current-jiffy",
        NativeArity::Exact(0),
        ControlPrimitiveKind::None,
        None,
        |vm, _| {
            vm.require_capability(SandboxCapabilities::CLOCK, "current-jiffy")?;
            let start = PROCESS_START.get_or_init(Instant::now);
            let ns = start.elapsed().as_nanos();
            let big = BigInt::from_u128(ns);
            vm.alloc_bigint(big)
        },
    );

    vm.register_native(
        "jiffies-per-second",
        NativeArity::Exact(0),
        ControlPrimitiveKind::None,
        None,
        |_, _| Ok(Value::from_fixnum_unchecked(1_000_000_000)),
    );

    vm.register_native(
        "date-now-iso8601",
        NativeArity::Exact(0),
        ControlPrimitiveKind::None,
        None,
        |vm, _| {
            vm.require_capability(SandboxCapabilities::CLOCK, "date-now-iso8601")?;
            let ts = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs_f64();
            let s = format_iso8601(ts, true);
            vm.alloc_string(s)
        },
    );

    vm.register_native(
        "date-format-iso8601",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let ts = vm.expect_double(args[0], "date-format-iso8601")?;
            if !ts.is_finite() {
                return Err(vm.runtime_error("date-format-iso8601: timestamp must be finite"));
            }
            let has_frac = (ts % 1.0) != 0.0;
            let s = format_iso8601(ts, has_frac);
            vm.alloc_string(s)
        },
    );

    vm.register_native(
        "date-parse-iso8601",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let s = vm.expect_str(args[0], "date-parse-iso8601")?;
            match parse_iso8601(s) {
                Some(ts) => Ok(Value::from_float(ts)),
                None => Ok(Value::FALSE),
            }
        },
    );

    vm.register_native(
        "date-components",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let ts = vm.expect_double(args[0], "date-components")?;
            if !ts.is_finite() {
                return Err(vm.runtime_error("date-components: timestamp must be finite"));
            }
            let secs = ts.floor() as i64;
            let days = secs.div_euclid(86_400);
            let sod = secs.rem_euclid(86_400);
            let (year, month, day) = civil_from_days(days);
            let hour = sod / 3600;
            let minute = (sod % 3600) / 60;
            let second = sod % 60;
            let weekday = weekday_from_days(days) as i64;

            vm.heap.disable_gc();
            let res = (|| {
                let mut entries = HashMap::new();
                for (k, v) in [
                    ("year", year),
                    ("month", month as i64),
                    ("day", day as i64),
                    ("hour", hour),
                    ("minute", minute),
                    ("second", second),
                    ("weekday", weekday),
                ] {
                    let kv = vm.heap.make_string(k)?;
                    entries.insert(vm.heap.hash_key(kv), (kv, Value::from_fixnum_unchecked(v)));
                }
                vm.heap
                    .allocate(HeapObject::HashMap(Box::new(HashMapObject { entries })))
            })();
            vm.heap.enable_gc();
            res
        },
    );
}
