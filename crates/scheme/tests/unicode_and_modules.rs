use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use macros_scheme::{
    Engine, FilesystemPolicy, JITTieringConfig, ModulePolicy, SandboxCapabilities, SandboxConfig,
    SchemeValue,
};

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("macros_scheme_{prefix}_{pid}_{id}"));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create temp test dir");
        Self { path }
    }

    fn write(&self, rel: &str, content: &str) -> PathBuf {
        let full = self.path.join(rel);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).expect("create parent dir");
        }
        std::fs::write(&full, content).expect("write test module");
        full
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

#[test]
fn unicode_identifiers_chars_strings_and_utf8_bytevectors() {
    let mut engine = Engine::new();

    // 1. UTF-8 identifiers: Greek, CJK, Cyrillic, emoji, and |...| escaped identifiers
    let val: i64 = engine
        .eval_as(
            r#"
            (let* ((λ (lambda (α β) (+ α β)))
                   (変数 10)
                   (число 20)
                   (🚀 12)
                   (|hello world!| 0))
              (+ (λ 変数 число) 🚀 |hello world!|))
            "#,
        )
        .unwrap();
    assert_eq!(val, 42);

    // 2. Unicode character literals, hex scalar escapes, and char predicates
    let char_checks = engine
        .eval(
            r#"
            (list
              (char=? #\λ #\x3BB)
              (char=? #\x1F680 #\🚀)
              (char-alphabetic? #\λ)
              (char-alphabetic? #\Д)
              (char-ci=? #\ä #\Ä)
              (char-upcase #\ß)
              (char->integer #\λ)
              (integer->char #x3BB))
            "#,
        )
        .unwrap();
    assert_eq!(
        char_checks,
        SchemeValue::List(vec![
            SchemeValue::Bool(true),
            SchemeValue::Bool(true),
            SchemeValue::Bool(true),
            SchemeValue::Bool(true),
            SchemeValue::Bool(true),
            SchemeValue::Char('ß'), // single-char to_uppercase fallback or unchanged
            SchemeValue::Int(0x3BB),
            SchemeValue::Char('λ'),
        ])
    );

    // 3. UTF-8 string indexing, substring, list round-trip, string escapes, and utf8 bytevectors
    let str_checks = engine
        .eval(
            r#"
            (let* ((s "héllo 世界 🚀")
                   (esc "\x3BB;=\x1F680;")
                   (bv (string->utf8 s))
                   (rt (utf8->string bv)))
              (list
                (string-length s)
                (string-ref s 1)
                (string-ref s 6)
                (string-ref s 9)
                (substring s 6 8)
                (string=? (list->string (string->list s)) s)
                (string=? rt s)
                (string=? esc "λ=🚀")
                (> (bytevector-length bv) (string-length s))
                (string-ci=? "cafÉ" "CAFé")))
            "#,
        )
        .unwrap();
    assert_eq!(
        str_checks,
        SchemeValue::List(vec![
            SchemeValue::Int(10),
            SchemeValue::Char('é'),
            SchemeValue::Char('世'),
            SchemeValue::Char('🚀'),
            SchemeValue::String("世界".to_string()),
            SchemeValue::Bool(true),
            SchemeValue::Bool(true),
            SchemeValue::Bool(true),
            SchemeValue::Bool(true),
            SchemeValue::Bool(true),
        ])
    );
}

#[test]
fn file_backed_modules_relative_imports_sld_and_cycle_detection() {
    let dir = TempDir::new("modules");

    // Nested helper imported via relative path
    dir.write(
        "util/math.scm",
        r#"
        (provide square cube)
        (define (square x) (* x x))
        (define (cube x) (* x (square x)))
        "#,
    );

    // Module using relative `./util/math` and private helper
    dir.write(
        "app.scm",
        r#"
        (require "./util/math")
        (provide sum-of-squares)
        (define secret-offset 2)
        (define (sum-of-squares a b)
          (+ (square a) (square b) secret-offset))
        "#,
    );

    // Module using `../util/math` from a sibling subdirectory
    dir.write(
        "sub/consumer.scm",
        r#"
        (require "../util/math")
        (provide cubed-plus-one)
        (define (cubed-plus-one x) (+ (cube x) 1))
        "#,
    );

    // R7RS `.sld` define-library file
    dir.write(
        "mylib/stats.sld",
        r#"
        (define-library (mylib stats)
          (export mean)
          (begin
            (define (mean a b) (/ (+ a b) 2))))
        "#,
    );

    // Cyclic modules: cycle_a -> cycle_b -> cycle_a
    dir.write(
        "cycle_a.scm",
        r#"
        (require "./cycle_b")
        (provide a-val)
        (define a-val 1)
        "#,
    );
    dir.write(
        "cycle_b.scm",
        r#"
        (require "./cycle_a")
        (provide b-val)
        (define b-val 2)
        "#,
    );

    // Trusted module-loading context: file-backed `require` needs FILE_READ.
    let mut engine = Engine::with_config(SandboxConfig::unrestricted(), JITTieringConfig::DISABLED);
    engine.add_module_search_path(dir.path.to_string_lossy().to_string());

    // Direct require + lexical privacy (secret-offset must not leak)
    let sum: i64 = engine
        .eval_as(
            r#"
            (require "app")
            (sum-of-squares 3 4)
            "#,
        )
        .unwrap();
    assert_eq!(sum, 27);
    assert!(engine.eval("secret-offset").is_err());

    // Parent relative import `../util/math`
    let cubed: i64 = engine
        .eval_as(
            r#"
            (require "sub/consumer")
            (cubed-plus-one 3)
            "#,
        )
        .unwrap();
    assert_eq!(cubed, 28);

    // `only-in` and `prefix-in` on file-backed module
    let filtered: i64 = engine
        .eval_as(
            r#"
            (require (only-in "util/math" square))
            (require (prefix-in "util/math" m:))
            (+ (square 5) (m:cube 2))
            "#,
        )
        .unwrap();
    assert_eq!(filtered, 33);

    // R7RS `.sld` file loaded by library name list `(mylib stats)`
    let avg: i64 = engine
        .eval_as(
            r#"
            (require (mylib stats))
            (mean 10 20)
            "#,
        )
        .unwrap();
    assert_eq!(avg, 15);

    // Cycle detection produces a clean error instead of infinite recursion
    let cycle_err = engine
        .eval("(require \"cycle_a\")")
        .expect_err("cyclic module import must fail");
    let msg = cycle_err.to_string();
    assert!(
        msg.contains("Cyclic") || msg.contains("cyclic"),
        "expected cycle error, got: {msg}"
    );
}

#[test]
fn file_backed_module_sandbox_policies() {
    let dir = TempDir::new("mod_sandbox");
    let allowed_dir = dir.path.join("allowed");
    let blocked_dir = dir.path.join("blocked");
    dir.write("allowed/good.scm", "(provide answer)\n(define answer 99)\n");
    dir.write(
        "blocked/secret.scm",
        "(provide secret)\n(define secret 0)\n",
    );

    // 1. Disallowing filesystem modules blocks file require even with FILE_READ
    let mut no_fs_cfg = SandboxConfig::default();
    no_fs_cfg.modules.allow_filesystem = false;
    no_fs_cfg.modules.search_paths = Some(vec![allowed_dir.to_string_lossy().to_string()]);
    let mut no_fs_engine = Engine::with_config(no_fs_cfg, JITTieringConfig::DISABLED);
    assert!(no_fs_engine.eval("(require \"good\")").is_err());

    // 2. Filesystem allowRead prefix + modules.allowed allowlist
    let restricted_cfg = SandboxConfig {
        instruction_limit: None,
        max_heap_bytes: None,
        max_call_depth: 512,
        capabilities: SandboxCapabilities::FILE_READ,
        filesystem: FilesystemPolicy {
            allow_read: Some(vec![allowed_dir.to_string_lossy().to_string()]),
            allow_write: None,
        },
        modules: ModulePolicy {
            allow_virtual: true,
            allow_filesystem: true,
            allowed: Some(vec!["good".to_string(), "secret".to_string()]),
            search_paths: Some(vec![
                allowed_dir.to_string_lossy().to_string(),
                blocked_dir.to_string_lossy().to_string(),
            ]),
        },
        ..SandboxConfig::default()
    };
    let mut restricted = Engine::with_config(restricted_cfg, JITTieringConfig::DISABLED);

    let answer: i64 = restricted.eval_as("(require \"good\") answer").unwrap();
    assert_eq!(answer, 99);

    // Reading from blocked_dir must be denied by FilesystemPolicy::allow_read
    assert!(restricted.eval("(require \"secret\")").is_err());

    // Module name not in `modules.allowed` must be denied
    assert!(restricted.eval("(require \"other\")").is_err());
}
