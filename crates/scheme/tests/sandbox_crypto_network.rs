use std::sync::Arc;

use macros_scheme::{
    Engine, HttpRequest, HttpResponse, HttpTransport, JITTieringConfig, NetworkPolicy,
    SandboxCapabilities, SandboxConfig, SchemeError,
};

struct MockTransport;

impl HttpTransport for MockTransport {
    fn execute(
        &self,
        request: &HttpRequest,
        policy: &NetworkPolicy,
    ) -> Result<HttpResponse, String> {
        if request.url.contains("redirect-evil") {
            let target = "http://evil.internal/secret";
            if !policy.allows_url(target) {
                return Err(format!("REDIRECT_DENIED:{target}"));
            }
        }
        if request.url.contains("huge") {
            return Ok(HttpResponse {
                status: 200,
                headers: vec![("content-type".to_string(), "text/plain".to_string())],
                body: vec![b'x'; 2048],
            });
        }
        let body = format!(
            r#"{{"method":"{}","url":"{}","body_len":{}}}"#,
            request.method,
            request.url,
            request.body.as_ref().map_or(0, Vec::len)
        );
        Ok(HttpResponse {
            status: 200,
            headers: vec![("content-type".to_string(), "application/json".to_string())],
            body: body.into_bytes(),
        })
    }
}

#[test]
fn declarative_json_sandbox_enforces_all_policies() {
    // Omitted capabilities defaults to deny-by-default (`[]`)
    let json = r#"{
        "instructionLimit": 50000,
        "maxHeapBytes": 2097152,
        "maxCallDepth": 64
    }"#;
    let mut engine = Engine::from_sandbox_json(json, JITTieringConfig::DISABLED).unwrap();

    // Denied I/O, clock, env, network
    assert!(matches!(
        engine.eval(r#"(display "hi")"#),
        Err(SchemeError::CapabilityDenied { .. })
    ));
    assert!(matches!(
        engine.eval(r#"(current-second)"#),
        Err(SchemeError::CapabilityDenied { .. })
    ));
    assert!(matches!(
        engine.eval(r#"(get-environment-variable "HOME")"#),
        Err(SchemeError::CapabilityDenied { .. })
    ));
    assert!(matches!(
        engine.eval(r#"(http-get "https://example.com")"#),
        Err(SchemeError::CapabilityDenied { .. })
    ));

    // Fuel exhaustion on infinite loop
    assert!(matches!(
        engine.eval("(let loop () (loop))"),
        Err(SchemeError::FuelExhausted { limit: 50000 })
    ));

    // Stack overflow on non-tail recursion
    assert!(matches!(
        engine.eval("(define (f n) (+ 1 (f (+ n 1)))) (f 0)"),
        Err(SchemeError::StackOverflow { max_depth: 64 })
    ));

    // JSON round-trip preserves structure
    let serialized = engine.sandbox().to_json(true);
    let reparsed = SandboxConfig::from_json(&serialized).unwrap();
    assert_eq!(reparsed.instruction_limit, Some(50000));
    assert_eq!(reparsed.max_call_depth, 64);
    assert_eq!(reparsed.capabilities, SandboxCapabilities::NONE);
}

#[test]
fn sandbox_network_policy_and_mock_http() {
    let policy_json = r#"{
        "capabilities": ["network"],
        "network": {
            "allowHosts": ["api.example.com", "*.trusted.org"],
            "allowSchemes": ["https"],
            "maxResponseBytes": 1024,
            "timeoutSeconds": 5
        }
    }"#;
    let mut engine = Engine::from_sandbox_json(policy_json, JITTieringConfig::default()).unwrap();
    engine.set_http_transport(Arc::new(MockTransport));

    // Allowed wildcard subdomain + JSON parse of response
    let method: String = engine
        .eval_as(
            r#"
            (let* ((resp (http-post "https://sub.trusted.org/items" "payload" (hash "X-Test" "1")))
                   (parsed (json-parse (hash-ref resp 'body))))
              (hash-ref parsed "method"))
            "#,
        )
        .unwrap();
    assert_eq!(method, "POST");

    // Denied host
    assert!(matches!(
        engine.eval(r#"(http-get "https://untrusted.com/")"#),
        Err(SchemeError::CapabilityDenied { .. })
    ));
    // Denied scheme (http not in allowSchemes)
    assert!(matches!(
        engine.eval(r#"(http-get "http://api.example.com/")"#),
        Err(SchemeError::CapabilityDenied { .. })
    ));
    // Redirect SSRF denied
    assert!(matches!(
        engine.eval(r#"(http-get "https://api.example.com/redirect-evil")"#),
        Err(SchemeError::CapabilityDenied { .. })
    ));
    // Max response bytes enforced
    assert!(
        engine
            .eval(r#"(http-get "https://api.example.com/huge")"#)
            .is_err()
    );

    // URL encode/decode
    let enc: String = engine
        .eval_as(r#"(url-encode "hello world & a=b")"#)
        .unwrap();
    assert_eq!(enc, "hello%20world%20%26%20a%3Db");
    let dec: String = engine
        .eval_as(r#"(url-decode "hello+world%20%26%20a%3Db")"#)
        .unwrap();
    assert_eq!(dec, "hello world & a=b");
}

#[test]
fn crypto_rfc_vectors_aead_and_ed25519() {
    let mut engine = Engine::new();

    // FIPS 180-4 SHA-256("abc")
    let h256: String = engine.eval_as(r#"(sha256 "abc")"#).unwrap();
    assert_eq!(
        h256,
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );

    // FIPS 180-4 SHA-384("abc") & SHA-512("abc")
    let h384: String = engine.eval_as(r#"(sha384 "abc")"#).unwrap();
    assert_eq!(
        h384,
        "cb00753f45a35e8bb5a03d699ac65007272c32ab0eded1631a8b605a43ff5bed8086072ba1e7cc2358baeca134c825a7"
    );
    let h512: String = engine.eval_as(r#"(sha512 "abc")"#).unwrap();
    assert_eq!(
        h512,
        "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f"
    );

    // RFC 4231 HMAC-SHA256 Test Case 2: key="Jefe", data="what do ya want for nothing?"
    let mac: String = engine
        .eval_as(r#"(hmac-sha256 "Jefe" "what do ya want for nothing?")"#)
        .unwrap();
    assert_eq!(
        mac,
        "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
    );

    // AES-GCM round-trip + AAD + tamper rejection
    let aes_ok: bool = engine
        .eval_as(
            r#"
            (let* ((k (aes-gcm-keygen))
                   (ct (aes-gcm-encrypt k "secret message" "aad-header"))
                   (pt (utf8->string (aes-gcm-decrypt k ct "aad-header"))))
              (string=? pt "secret message"))
            "#,
        )
        .unwrap();
    assert!(aes_ok);
    assert!(
        engine
            .eval(
                r#"
            (let* ((k (aes-gcm-keygen))
                   (ct (aes-gcm-encrypt k "secret" "aad1")))
              (aes-gcm-decrypt k ct "wrong-aad"))
            "#
            )
            .is_err()
    );

    // ChaCha20-Poly1305 round-trip + AAD + tamper rejection
    let chacha_ok: bool = engine
        .eval_as(
            r#"
            (let* ((k (chacha20-keygen))
                   (ct (chacha20-encrypt k "hello chacha" "meta"))
                   (pt (utf8->string (chacha20-decrypt k ct "meta"))))
              (string=? pt "hello chacha"))
            "#,
        )
        .unwrap();
    assert!(chacha_ok);
    assert!(
        engine
            .eval(
                r#"
            (let* ((k (chacha20-keygen))
                   (ct (chacha20-encrypt k "hello chacha")))
              (bytevector-u8-set! ct 15 (modulo (+ (bytevector-u8-ref ct 15) 1) 256))
              (chacha20-decrypt k ct))
            "#
            )
            .is_err()
    );

    // RFC 8032 Ed25519 Test Vector 1 (empty message) + keygen roundtrip!
    let ed_vec1: String = engine
        .eval_as(
            r#"
            (let* ((seed (hex-decode "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60"))
                   (pub  (hex-decode "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"))
                   (sig  (ed25519-sign seed "")))
              (if (ed25519-verify pub "" sig)
                  (hex-encode sig)
                  "VERIFY_FAILED"))
            "#,
        )
        .unwrap();
    assert_eq!(
        ed_vec1,
        "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e065224901555fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b"
    );

    let ed_roundtrip: Vec<bool> = engine
        .eval_as(
            r#"
            (let* ((kp (ed25519-keygen))
                   (sig (ed25519-sign (hash-ref kp 'private) "macros-scheme")))
              (list (ed25519-verify (hash-ref kp 'public) "macros-scheme" sig)
                    (ed25519-verify (hash-ref kp 'public) "tampered" sig)))
            "#,
        )
        .unwrap();
    assert_eq!(ed_roundtrip, vec![true, false]);

    // Base64, Hex, CSPRNG, constant-time-equal?
    let enc_ok: bool = engine
        .eval_as(
            r#"
            (and (string=? (base64-encode "hello") "aGVsbG8=")
                 (string=? (utf8->string (base64-decode "aGVsbG8=")) "hello")
                 (= (bytevector-length (crypto-random-bytes 32)) 32)
                 (constant-time-equal? "abc" "abc")
                 (not (constant-time-equal? "abc" "abd")))
            "#,
        )
        .unwrap();
    assert!(enc_ok);
}

#[test]
fn json_regex_and_datetime_stdlib() {
    let mut engine = Engine::new();

    // JSON parse + stringify
    let json_rt: String = engine
        .eval_as(
            r#"
            (let ((obj (json-parse "{\"name\":\"Macros\",\"nums\":[1,2,3],\"ok\":true,\"empty\":null}")))
              (json-stringify obj))
            "#,
        )
        .unwrap();
    assert_eq!(
        json_rt,
        r#"{"empty":null,"name":"Macros","nums":[1,2,3],"ok":true}"#
    );

    // Regex primitives
    let rx_res = engine
        .eval(
            r#"
            (list (regex-match? "^[a-z]+-[0-9]+$" "foo-42")
                  (regex-find "([a-z]+)=([0-9]+)" "x=10 y=20")
                  (regex-find-all "[0-9]+" "a1 b22 c333")
                  (regex-replace "([0-9]+)" "v1 v2" "[$1]")
                  (regex-replace-all "([0-9]+)" "v1 v2" "[$1]")
                  (regex-split ",\\s*" "a, b,  c"))
            "#,
        )
        .unwrap();
    assert_eq!(
        rx_res.to_string(),
        "(#t (\"x=10\" \"x\" \"10\") (\"1\" \"22\" \"333\") \"v[1] v2\" \"v[1] v[2]\" (\"a\" \"b\" \"c\"))"
    );

    // Date/Time ISO-8601 & components
    let dt_res = engine
        .eval(
            r#"
            (let* ((ts (date-parse-iso8601 "2026-12-26T18:30:45Z"))
                   (fmt (date-format-iso8601 ts))
                   (comps (date-components ts)))
              (list fmt (hash-ref comps "year") (hash-ref comps "month") (hash-ref comps "day") (hash-ref comps "hour")))
            "#,
        )
        .unwrap();
    assert_eq!(
        dt_res.to_string(),
        "(\"2026-12-26T18:30:45Z\" 2026 12 26 18)"
    );

    // Reject impossible calendar dates, bad timezone offsets, and non-digit fractions;
    // accept valid leap day 2024-02-29.
    let dt_validation: Vec<bool> = engine
        .eval_as(
            r#"
            (list
              (number? (date-parse-iso8601 "2024-02-29T00:00:00Z"))
              (not (date-parse-iso8601 "2025-02-29T00:00:00Z"))
              (not (date-parse-iso8601 "2026-02-31T00:00:00Z"))
              (not (date-parse-iso8601 "2026-04-31T00:00:00Z"))
              (not (date-parse-iso8601 "2026-12-26T12:00:00+99:99"))
              (not (date-parse-iso8601 "2026-12-26T12:00:00.1e5Z")))
            "#,
        )
        .unwrap();
    assert_eq!(dt_validation, vec![true; 6]);
    assert!(engine.eval("(date-format-iso8601 (/ 1.0 0.0))").is_err());
    assert!(engine.eval("(date-components (/ 0.0 0.0))").is_err());
}

#[test]
fn prealloc_natives_respect_heap_budget_and_avoid_capacity_overflow() {
    let sandbox = SandboxConfig::strict(50_000, 2 * 1024 * 1024, 64, SandboxCapabilities::NONE);
    let mut engine = Engine::with_config(sandbox, JITTieringConfig::DISABLED);

    // Regression: fuzz crash `(make-vector 4555555555555555555)` previously panicked with
    // `capacity overflow` before Heap::check_memory_budget ran.
    assert!(matches!(
        engine.eval("(make-vector 4555555555555555555)"),
        Err(SchemeError::MemoryLimitExceeded { .. })
    ));
    assert!(matches!(
        engine.eval("(make-vector 1000000)"),
        Err(SchemeError::MemoryLimitExceeded { .. })
    ));
    assert!(matches!(
        engine.eval(r#"(make-string 4555555555555555555 #\a)"#),
        Err(SchemeError::MemoryLimitExceeded { .. })
    ));
    assert!(matches!(
        engine.eval(r#"(make-string 3000000 #\a)"#),
        Err(SchemeError::MemoryLimitExceeded { .. })
    ));
    // `string-append` and `string-replace` must also check heap budget before allocating.
    assert!(matches!(
        engine.eval(
            r#"
            (let ((chunk (make-string 600000 #\a)))
              (string-append chunk chunk chunk chunk))
            "#
        ),
        Err(SchemeError::MemoryLimitExceeded { .. })
    ));
    assert!(matches!(
        engine.eval(
            r#"
            (let ((chunk (make-string 5000 #\a)))
              (string-replace chunk "a" chunk))
            "#
        ),
        Err(SchemeError::MemoryLimitExceeded { .. })
    ));

    // Engine remains healthy and preserves GC-rooted fill values across triggered collections.
    let fill_ok: bool = engine
        .eval_as(
            r#"
            (let ((v (make-vector 1000 (string-append "hello" "-world"))))
              (and (= (vector-length v) 1000)
                   (string=? (vector-ref v 0) "hello-world")
                   (string=? (vector-ref v 999) "hello-world")))
            "#,
        )
        .unwrap();
    assert!(fill_ok);

    // Unsandboxed mode must still return a clean SchemeError instead of panicking on overflow.
    let mut unsandboxed = Engine::new();
    assert!(
        unsandboxed
            .eval("(make-vector 4555555555555555555)")
            .is_err()
    );
    assert!(
        unsandboxed
            .eval(r#"(make-string 4555555555555555555 #\a)"#)
            .is_err()
    );
}
