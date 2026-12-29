//! Zero-dependency `vtebench`-style throughput and latency benchmark harness for `rustty`.
//!
//! Run with: `cargo bench -p rustty`

use std::hint::black_box;
use std::time::{Duration, Instant};

use rustty::Terminal;

fn report_throughput(name: &str, bytes: usize, elapsed: Duration) {
    let secs = elapsed.as_secs_f64().max(1e-9);
    let mb_per_s = (bytes as f64 / (1024.0 * 1024.0)) / secs;
    println!(
        "{name:<32} {:8.2} ms  ({:8.1} MiB/s)",
        secs * 1000.0,
        mb_per_s
    );
}

fn report_latency(name: &str, iters: usize, elapsed: Duration) {
    let secs = elapsed.as_secs_f64().max(1e-9);
    let us_per_op = (secs * 1_000_000.0) / (iters.max(1) as f64);
    println!(
        "{name:<32} {:8.2} ms  ({:8.1} us/op, {iters} ops)",
        secs * 1000.0,
        us_per_op
    );
}

fn bench_ascii_flood() {
    let line = b"2026-12-28T23:59:59Z INFO rustty::bench processing request id=9876543210 status=200 ok\r\n";
    let mut payload = Vec::with_capacity(line.len() * 100_000);
    for _ in 0..100_000 {
        payload.extend_from_slice(line);
    }
    let mut term = Terminal::new(120, 40, 10_000);
    let start = Instant::now();
    for chunk in payload.chunks(65_536) {
        term.feed(chunk);
    }
    black_box(term.generation());
    report_throughput("ascii_flood (100k lines)", payload.len(), start.elapsed());
}

fn bench_utf8_cjk_emoji() {
    let line = "日本語テスト・한국어・🚀🔥✨ café naïve résumé 1234567890\r\n".as_bytes();
    let mut payload = Vec::with_capacity(line.len() * 40_000);
    for _ in 0..40_000 {
        payload.extend_from_slice(line);
    }
    let mut term = Terminal::new(120, 40, 10_000);
    let start = Instant::now();
    for chunk in payload.chunks(65_536) {
        term.feed(chunk);
    }
    black_box(term.generation());
    report_throughput("utf8_cjk_emoji (40k lines)", payload.len(), start.elapsed());
}

fn bench_sgr_truecolor_diff() {
    let mut payload = Vec::with_capacity(4 * 1024 * 1024);
    for i in 0..30_000u32 {
        let r = (i * 3) % 256;
        let g = (i * 7) % 256;
        let b = (i * 11) % 256;
        let line = format!(
            "\x1b[38:2::{r}:{g}:{b};4:3m+{i:05}\x1b[0m \x1b[1;32mfn\x1b[0m \x1b[38;5;141mcompute\x1b[0m(x: usize) -> usize {{ x + 1 }}\r\n"
        );
        payload.extend_from_slice(line.as_bytes());
    }
    let mut term = Terminal::new(120, 40, 10_000);
    let start = Instant::now();
    for chunk in payload.chunks(65_536) {
        term.feed(chunk);
    }
    black_box(term.generation());
    report_throughput(
        "sgr_truecolor_diff (30k lines)",
        payload.len(),
        start.elapsed(),
    );
}

fn bench_alt_screen_redraw() {
    let mut frame = String::with_capacity(8192);
    frame.push_str("\x1b[?2026h\x1b[H");
    for r in 0..40 {
        frame.push_str(&format!(
            "\x1b[{};1H\x1b[38;2;{};180;220mRow {:02} | CPU {:02}% | MEM 4.2GiB | [##########          ]\x1b[0m",
            r + 1,
            (r * 6) % 256,
            r,
            (r * 7) % 100
        ));
    }
    frame.push_str("\x1b[?2026l");
    let frame_bytes = frame.as_bytes();

    let mut term = Terminal::new(120, 40, 10_000);
    term.feed_str("\x1b[?1049h");
    let frames = 2_000usize;
    let start = Instant::now();
    for _ in 0..frames {
        term.feed(frame_bytes);
        black_box(term.take_snapshot(true).rows);
    }
    report_throughput(
        "alt_screen_redraw (2k frames)",
        frame_bytes.len() * frames,
        start.elapsed(),
    );
}

fn bench_resize_and_search() {
    let mut term = Terminal::new(120, 40, 50_000);
    let mut payload = String::with_capacity(3 * 1024 * 1024);
    for i in 0..50_000usize {
        if i == 25_000 {
            payload.push_str("needle-match-marker-42 found in middle of scrollback\r\n");
        } else {
            payload.push_str(&format!(
                "log line #{i:05}: routine background event ok\r\n"
            ));
        }
    }
    term.feed(payload.as_bytes());

    let start = Instant::now();
    for step in 0..100usize {
        let rows = if step % 2 == 0 { 35 } else { 40 };
        term.resize(120, rows, 0, 0);
    }
    report_latency("vertical_resize (50k sb)", 100, start.elapsed());

    let start = Instant::now();
    for _ in 0..20 {
        let hits = term.search_matches("needle-match-marker-42", false);
        black_box(hits.len());
    }
    report_latency("scrollback_search (50k sb)", 20, start.elapsed());
}

fn main() {
    println!("=== Rustty VT Benchmark Suite ===");
    bench_ascii_flood();
    bench_utf8_cjk_emoji();
    bench_sgr_truecolor_diff();
    bench_alt_screen_redraw();
    bench_resize_and_search();
}
