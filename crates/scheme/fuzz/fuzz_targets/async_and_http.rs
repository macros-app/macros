#![no_main]

use std::future::Future;
use std::io::{self, BufReader, Cursor, Read};
use std::pin::Pin;
use std::task::{Context, Poll, RawWaker, RawWakerVTable, Waker};

use arbitrary::Arbitrary;
use libfuzzer_sys::fuzz_target;
use macros_scheme::stdlib::network::{parse_http_url, read_http1_response, resolve_redirect_url};
use macros_scheme::{
    AsyncEngine, CancellationToken, JITTieringConfig, NetworkPolicy, SandboxCapabilities,
    SandboxConfig, SchemeError, SchemeValue,
};

struct TrickleReader<'a> {
    data: &'a [u8],
    pos: usize,
    step: usize,
}

impl Read for TrickleReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.data.len() || buf.is_empty() {
            return Ok(0);
        }
        self.step = (self.step % 5) + 1;
        let n = self.step.min(buf.len()).min(self.data.len() - self.pos);
        buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

fn noop_waker() -> Waker {
    fn clone(_: *const ()) -> RawWaker {
        RawWaker::new(std::ptr::null(), &VTABLE)
    }
    fn wake(_: *const ()) {}
    fn wake_by_ref(_: *const ()) {}
    fn drop(_: *const ()) {}

    static VTABLE: RawWakerVTable = RawWakerVTable::new(clone, wake, wake_by_ref, drop);
    // SAFETY: No-op vtable with null data pointer satisfies all `RawWaker` contracts.
    unsafe { Waker::from_raw(RawWaker::new(std::ptr::null(), &VTABLE)) }
}

/// Single-threaded bounded future poller that optionally triggers `CancellationToken`
/// mid-execution (across cooperative yields and async host suspensions).
fn poll_bounded<F: Future>(
    fut: F,
    max_polls: usize,
    cancel_at: Option<usize>,
    token: &CancellationToken,
) -> Option<F::Output> {
    let waker = noop_waker();
    let mut cx = Context::from_waker(&waker);
    let mut fut = std::pin::pin!(fut);

    for poll_idx in 0..max_polls {
        if cancel_at == Some(poll_idx) {
            token.cancel();
        }
        match Pin::as_mut(&mut fut).poll(&mut cx) {
            Poll::Ready(out) => return Some(out),
            Poll::Pending => continue,
        }
    }
    None
}

#[derive(Arbitrary, Debug)]
struct FuzzInput {
    http_bytes: Vec<u8>,
    url_a: String,
    url_b: String,
    allow_hosts_restricted: bool,
    allowed_host: String,
    yield_interval: u8,
    cancel_poll: Option<u8>,
    async_mode: u8,
    loop_iters: u8,
    raw_scheme: String,
}

fuzz_target!(|input: FuzzInput| {
    // 1. HTTP/1.1 response & chunked body decoder (bulk + trickle reads, bounded 64 KiB).
    let http_slice = &input.http_bytes[..input.http_bytes.len().min(8192)];
    let mut cur = Cursor::new(http_slice);
    if let Ok(resp) = read_http1_response(&mut cur, Some(64 * 1024)) {
        assert!(resp.body.len() <= 64 * 1024);
    }

    let mut trickle = BufReader::new(TrickleReader {
        data: http_slice,
        pos: 0,
        step: 0,
    });
    if let Ok(resp) = read_http1_response(&mut trickle, Some(64 * 1024)) {
        assert!(resp.body.len() <= 64 * 1024);
    }

    // 2. URL parsing, redirect resolution, and NetworkPolicy SSRF validation.
    let url_a: String = input.url_a.chars().take(256).collect();
    let url_b: String = input.url_b.chars().take(256).collect();
    let host_allow: String = input.allowed_host.chars().take(64).collect();

    if let Ok(parsed) = parse_http_url(&url_a) {
        let resolved = resolve_redirect_url(&parsed, &url_b);
        let _ = parse_http_url(&resolved);
    }
    if let Ok(base) = parse_http_url("https://example.com:8443/dir/page?q=1") {
        let resolved = resolve_redirect_url(&base, &url_b);
        let _ = parse_http_url(&resolved);
    }

    let policy = NetworkPolicy {
        allow_hosts: if input.allow_hosts_restricted {
            Some(if host_allow.is_empty() {
                vec!["api.example.com".into()]
            } else {
                vec![host_allow]
            })
        } else {
            None
        },
        allow_schemes: vec!["https".into(), "http".into()],
        max_response_bytes: Some(64 * 1024),
        timeout_seconds: 5.0,
    };
    let _ = policy.allows_url(&url_a);
    let _ = policy.allows_url(&url_b);
    assert!(
        !policy.allows_url("file:///etc/passwd"),
        "NetworkPolicy allowed disallowed file:// scheme"
    );
    let strict_policy = NetworkPolicy {
        allow_hosts: Some(vec!["api.example.com".into()]),
        allow_schemes: vec!["https".into()],
        max_response_bytes: Some(64 * 1024),
        timeout_seconds: 5.0,
    };
    assert!(!strict_policy.allows_url("http://api.example.com/"));
    assert!(!strict_policy.allows_url("https://api.example.com.evil.com/"));
    assert!(!strict_policy.allows_url("https://api.example.com@evil.com/"));

    // 3. AsyncEngine cooperative time-slicing, async host suspension, & mid-run cancellation.
    let sandbox = SandboxConfig::strict(15_000, 2 * 1024 * 1024, 64, SandboxCapabilities::NONE);
    let mut engine = AsyncEngine::with_config(sandbox, JITTieringConfig::DISABLED);
    let interval = 5 + usize::from(input.yield_interval % 60);
    engine.set_yield_interval(Some(interval));

    engine.register_async_fn("async-add", None, |args| async move {
        let sum: i64 = args
            .iter()
            .filter_map(|v| match v {
                SchemeValue::Int(n) => Some(*n),
                _ => None,
            })
            .fold(0i64, i64::saturating_add);
        Ok(SchemeValue::Int(sum))
    });
    engine.register_async_fn("async-fail", None, |_args| async move {
        Err(SchemeError::runtime("fuzz async error", None))
    });

    let iters = 1 + (input.loop_iters % 25) as i64;
    let src = match input.async_mode % 4 {
        0 => format!(
            "(let loop ((i 0) (acc 0)) \
               (if (>= i {iters}) acc (loop (+ i 1) (async-add acc i))))"
        ),
        1 => format!(
            "(guard (e (else (async-add 10 {iters}))) \
               (begin (async-add 1 2) (async-fail)))"
        ),
        2 => format!(
            "(let ((url (url-encode \"hello world?a=1&b=2\"))) \
               (list url (url-decode url) \
                 (do ((i 0 (+ i 1)) (s 0 (+ s (async-add i 1)))) ((>= i {iters}) s))))"
        ),
        _ => input.raw_scheme.chars().take(512).collect(),
    };

    let token = engine.cancellation_token();
    let cancel_at = input.cancel_poll.map(|n| usize::from(n % 12));
    let outcome = poll_bounded(
        engine.eval_async_named(&src, "fuzz_async.scm"),
        128,
        cancel_at,
        &token,
    );

    if let Some(Err(SchemeError::Cancelled)) = &outcome {
        assert!(token.is_cancelled());
    }

    // Engine must recover cleanly for subsequent evaluations (eval resets cancel token).
    assert_eq!(engine.eval("42").ok(), Some(SchemeValue::Int(42)));
});
