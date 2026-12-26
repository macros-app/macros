//! Native OS spell & grammar checking — the engine behind `scheme/spell.scm`'s
//! `'native` backend.
//!
//! On macOS this wraps AppKit's `NSSpellChecker`: the system dictionaries,
//! grammar checker, user's learned words, and automatic language identification,
//! with no external tools to install.
//!
//! The synchronous `NSSpellChecker` calls wedge permanently inside a running
//! `NSApplication` — their XPC wait spins in a dispatch_semaphore_timedwait
//! plus reconnectOnError loop and the reply never arrives (observed live via
//! `sample`; the same calls work fine in this binary before the app starts,
//! and the async candidates API never invokes its completion handler
//! either). So:
//! * checking uses the asynchronous `requestCheckingOfString` API (requesting
//!   both `Spelling` and `Grammar`), which does complete in-app;
//! * spelling suggestions and learn re-exec this binary in a helper mode
//!   (`--spell-suggest` / `--spell-learn`, see `main`), where the
//!   synchronous calls work — on a worker thread, results delivered via a
//!   callback;
//! * grammar descriptions and suggestions arrive inline in the async
//!   `NSTextCheckingResult::grammarDetails` payload;
//! * session "ignore" is implemented in Scheme (an ignore-list filter in
//!   spell.scm), not via the OS.
//!
//! On other platforms every function is a stub — Scheme probes
//! `spell-native-available?` and falls back to an `aspell -a` pipe.
//!
//! `NSSpellChecker` speaks UTF-16 ranges; the public API here speaks UTF-8
//! byte offsets (the editor's native unit), converting at the boundary.

/// One issue returned by the native OS checker (UTF-8 byte offsets into the
/// checked text).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpellIssue {
    Spelling {
        start: usize,
        end: usize,
        word: String,
    },
    Grammar {
        start: usize,
        end: usize,
        text: String,
        description: String,
        suggestions: Vec<String>,
    },
}

/// Sanitize a single TSV field so embedded tabs or line breaks cannot corrupt
/// the wire format delivered to Scheme.
fn sanitize_field(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '\t' | '\r' | '\n' => ' ',
            _ => c,
        })
        .collect()
}

/// Format issues for `spell--native-apply`:
/// - Spelling: `start\tend\tword` (3 columns — backwards compatible)
/// - Grammar:  `start\tend\ttext\tgrammar\tdescription[\tsug1\tsug2...]`
pub fn format_issues(issues: &[SpellIssue]) -> String {
    let rows: Vec<String> = issues
        .iter()
        .map(|issue| match issue {
            SpellIssue::Spelling { start, end, word } => {
                format!("{start}\t{end}\t{}", sanitize_field(word))
            }
            SpellIssue::Grammar {
                start,
                end,
                text,
                description,
                suggestions,
            } => {
                let mut row = format!(
                    "{start}\t{end}\t{}\tgrammar\t{}",
                    sanitize_field(text),
                    sanitize_field(description),
                );
                for sug in suggestions {
                    let clean = sanitize_field(sug);
                    if !clean.is_empty() {
                        row.push('\t');
                        row.push_str(&clean);
                    }
                }
                row
            }
        })
        .collect();
    rows.join("\n")
}

/// Mask `region` (covering buffer bytes `[region_start, region_start + region.len())`)
/// down to only the syntax comment spans in `comment_ranges`, replacing every
/// non-comment byte with ASCII space while preserving `\n`, `\r`, and exact
/// UTF-8 byte offsets. Inline backtick code spans (`` `...` ``) and URLs inside
/// comments are also masked so identifiers and links in doc comments don't
/// trigger false-positive misspellings.
///
/// Returns an empty string when `comment_ranges` has no overlap with `region`
/// so callers can skip invoking the spell checker altogether.
pub fn mask_to_comment_ranges(
    region: &str,
    region_start: usize,
    comment_ranges: &[(usize, usize)],
) -> String {
    if region.is_empty() || comment_ranges.is_empty() {
        return String::new();
    }
    let region_bytes = region.as_bytes();
    let region_end = region_start.saturating_add(region_bytes.len());
    let mut out = vec![b' '; region_bytes.len()];
    for (i, &b) in region_bytes.iter().enumerate() {
        if b == b'\n' || b == b'\r' {
            out[i] = b;
        }
    }
    let mut copied_any = false;
    for &(s, e) in comment_ranges {
        let clamped_s = s.max(region_start).min(region_end);
        let clamped_e = e.max(region_start).min(region_end);
        if clamped_s >= clamped_e {
            continue;
        }
        let mut rel_s = clamped_s - region_start;
        let mut rel_e = clamped_e - region_start;
        // Snap inward to UTF-8 char boundaries in case a caller passed an
        // unaligned range.
        while rel_s < rel_e && !region.is_char_boundary(rel_s) {
            rel_s += 1;
        }
        while rel_e > rel_s && !region.is_char_boundary(rel_e) {
            rel_e -= 1;
        }
        if rel_s >= rel_e {
            continue;
        }
        out[rel_s..rel_e].copy_from_slice(&region_bytes[rel_s..rel_e]);
        mask_comment_noise(&mut out[rel_s..rel_e]);
        copied_any = true;
    }
    if !copied_any {
        return String::new();
    }
    // SAFETY: `out` starts as pure ASCII (`' '`, `\n`, `\r`), every copied
    // comment slice is valid UTF-8 from `region`, and `mask_comment_noise`
    // only overwrites ASCII-delimited spans with ASCII spaces.
    String::from_utf8(out).unwrap_or_default()
}

/// Overwrite single-line inline code spans (`` `...` ``) and `http(s)://` URLs
/// inside a comment slice with ASCII spaces of the exact same byte length.
fn mask_comment_noise(slice: &mut [u8]) {
    let mut i = 0;
    while i < slice.len() {
        if slice[i] == b'`' {
            // Find a matching closing backtick on the same line.
            let mut j = i + 1;
            while j < slice.len() && slice[j] != b'`' && slice[j] != b'\n' && slice[j] != b'\r' {
                j += 1;
            }
            if j < slice.len() && slice[j] == b'`' {
                slice[i..=j].fill(b' ');
                i = j + 1;
                continue;
            }
        }
        if slice[i..].starts_with(b"https://") || slice[i..].starts_with(b"http://") {
            let mut j = i;
            while j < slice.len()
                && !matches!(
                    slice[j],
                    b' ' | b'\t' | b'\n' | b'\r' | b')' | b']' | b'>' | b'"' | b'\'' | b'`'
                )
            {
                j += 1;
            }
            slice[i..j].fill(b' ');
            i = j;
            continue;
        }
        i += 1;
    }
}

/// Whether the native backend exists on this platform.
pub fn available() -> bool {
    cfg!(target_os = "macos")
}

/// Map a UTF-16 code-unit range into UTF-8 byte offsets in `text`.
/// Returns `None` when the range doesn't land on char boundaries (it always
/// does for ranges produced by the OS over the same string).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn utf16_range_to_bytes(text: &str, start16: usize, len16: usize) -> Option<(usize, usize)> {
    let end16 = start16.checked_add(len16)?; // NSNotFound locations overflow
    let (mut u16pos, mut start, mut end) = (0usize, None, None);
    for (bpos, ch) in text.char_indices() {
        if u16pos == start16 {
            start = start.or(Some(bpos));
        }
        if u16pos == end16 {
            end = end.or(Some(bpos));
            break;
        }
        u16pos += ch.len_utf16();
    }
    if u16pos == start16 {
        start = start.or(Some(text.len()));
    }
    if u16pos == end16 {
        end = end.or(Some(text.len()));
    }
    Some((start?, end?))
}

#[cfg(target_os = "macos")]
mod native {
    use std::ptr::NonNull;

    use block2::RcBlock;
    use objc2_app_kit::NSSpellChecker;
    use objc2_foundation::{
        NSArray, NSInteger, NSOrthography, NSRange, NSString, NSTextCheckingResult,
        NSTextCheckingType, NSValue,
    };

    use super::SpellIssue;

    /// Session-wide spell-document tag: scopes `ignoreWord` entries so they
    /// last for this run of the editor without touching the learned-word list.
    fn document_tag() -> isize {
        use std::sync::OnceLock;
        static TAG: OnceLock<isize> = OnceLock::new();
        *TAG.get_or_init(NSSpellChecker::uniqueSpellDocumentTag)
    }

    /// Spell- and grammar-check `text` asynchronously: `deliver` is called once
    /// — from an arbitrary thread — with every spelling and grammar issue as
    /// UTF-8 byte ranges. Non-blocking; safe to call from the main thread.
    pub fn request_check<F>(text: String, deliver: F)
    where
        F: Fn(Vec<SpellIssue>) + Send + Sync + 'static,
    {
        // `NSSpellChecker` is main-thread-affine and talks to AppKit XPC,
        // which is unavailable on `cargo test` worker threads.
        if cfg!(test) {
            deliver(Vec::new());
            return;
        }
        let checker = NSSpellChecker::sharedSpellChecker();
        let ns = NSString::from_str(&text);
        let range = NSRange::new(0, ns.length());
        let block = RcBlock::new(
            move |_seq: NSInteger,
                  results: NonNull<NSArray<NSTextCheckingResult>>,
                  _orthography: NonNull<NSOrthography>,
                  _word_count: NSInteger| {
                let mut out = Vec::new();
                let key_range = NSString::from_str("NSGrammarRange");
                let key_desc = NSString::from_str("NSGrammarUserDescription");
                let key_corr = NSString::from_str("NSGrammarCorrections");
                // SAFETY: AppKit hands the completion handler a valid, non-null
                // NSArray that it keeps alive for the duration of the call.
                for result in unsafe { results.as_ref() } {
                    let rtype = result.resultType();
                    if rtype.contains(NSTextCheckingType::Spelling) {
                        let r = result.range();
                        if let Some((s, e)) =
                            super::utf16_range_to_bytes(&text, r.location, r.length)
                            && e > s
                        {
                            out.push(SpellIssue::Spelling {
                                start: s,
                                end: e,
                                word: text[s..e].to_string(),
                            });
                        }
                    }
                    if rtype.contains(NSTextCheckingType::Grammar) {
                        let base = result.range();
                        let mut emitted_detail = false;
                        if let Some(details) = result.grammarDetails() {
                            for detail in details.iter() {
                                // `NSGrammarRange` is relative to `result.range()`.
                                let (loc, len) = detail
                                    .objectForKey(&key_range)
                                    .and_then(|v| {
                                        v.downcast_ref::<NSValue>().map(|nv| {
                                            // SAFETY: AppKit defines `NSGrammarRange`
                                            // values as `NSValue` wrapping an `NSRange`.
                                            unsafe { nv.rangeValue() }
                                        })
                                    })
                                    .map(|dr| {
                                        (base.location.saturating_add(dr.location), dr.length)
                                    })
                                    .unwrap_or((base.location, base.length));
                                let description = detail
                                    .objectForKey(&key_desc)
                                    .and_then(|v| {
                                        v.downcast_ref::<NSString>().map(|s| s.to_string())
                                    })
                                    .unwrap_or_default();
                                let suggestions = detail
                                    .objectForKey(&key_corr)
                                    .and_then(|v| {
                                        v.downcast_ref::<NSArray>().map(|arr| {
                                            arr.iter()
                                                .filter_map(|elem| {
                                                    elem.downcast_ref::<NSString>()
                                                        .map(|s| s.to_string())
                                                })
                                                .collect::<Vec<String>>()
                                        })
                                    })
                                    .unwrap_or_default();
                                if let Some((s, e)) = super::utf16_range_to_bytes(&text, loc, len)
                                    && e > s
                                {
                                    out.push(SpellIssue::Grammar {
                                        start: s,
                                        end: e,
                                        text: text[s..e].to_string(),
                                        description,
                                        suggestions,
                                    });
                                    emitted_detail = true;
                                }
                            }
                        }
                        if !emitted_detail
                            && let Some((s, e)) =
                                super::utf16_range_to_bytes(&text, base.location, base.length)
                            && e > s
                        {
                            out.push(SpellIssue::Grammar {
                                start: s,
                                end: e,
                                text: text[s..e].to_string(),
                                description: String::new(),
                                suggestions: Vec::new(),
                            });
                        }
                    }
                }
                deliver(out);
            },
        );
        // SAFETY: every argument is a live, correctly typed Objective-C object or
        // plain value; AppKit retains `block` (an `RcBlock`) until it has run.
        unsafe {
            checker.requestCheckingOfString_range_types_options_inSpellDocumentWithTag_completionHandler(
                &ns,
                range,
                NSTextCheckingType::Spelling.0 | NSTextCheckingType::Grammar.0,
                None,
                document_tag(),
                Some(&block),
            )
        };
    }

    /// Correction candidates for a (whole) misspelled word. Synchronous —
    /// only safe in a plain process (the `--spell-suggest` helper mode), it
    /// never returns inside the running app.
    pub fn guesses(word: &str) -> Vec<String> {
        let checker = NSSpellChecker::sharedSpellChecker();
        let ns = NSString::from_str(word);
        let range = NSRange::new(0, ns.length());
        checker
            .guessesForWordRange_inString_language_inSpellDocumentWithTag(
                range,
                &ns,
                None,
                document_tag(),
            )
            .map(|list| list.iter().map(|s| s.to_string()).collect())
            .unwrap_or_default()
    }

    /// Add `word` to the user's permanent learned-word dictionary.
    /// Synchronous — only safe in the `--spell-learn` helper process.
    pub fn learn(word: &str) {
        NSSpellChecker::sharedSpellChecker().learnWord(&NSString::from_str(word));
    }
}

#[cfg(target_os = "macos")]
pub use native::{guesses, learn, request_check};

#[cfg(not(target_os = "macos"))]
mod stub {
    use super::SpellIssue;

    pub fn request_check<F>(_text: String, deliver: F)
    where
        F: Fn(Vec<SpellIssue>) + Send + Sync + 'static,
    {
        deliver(Vec::new());
    }
    pub fn guesses(_word: &str) -> Vec<String> {
        Vec::new()
    }
    pub fn learn(_word: &str) {}
}

#[cfg(not(target_os = "macos"))]
pub use stub::{guesses, learn, request_check};

/// Correction candidates, asynchronously: re-exec this binary in
/// `--spell-suggest` helper mode on a worker thread (where the synchronous
/// checker works — see the module docs) and deliver its stdout lines.
pub fn request_suggestions<F>(word: String, deliver: F)
where
    F: Fn(Vec<String>) + Send + Sync + 'static,
{
    std::thread::spawn(move || {
        let suggestions = std::env::current_exe()
            .ok()
            .and_then(|exe| {
                std::process::Command::new(exe)
                    .args(["--spell-suggest", &word])
                    .output()
                    .ok()
            })
            .map(|out| {
                String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .filter(|l| !l.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        deliver(suggestions);
    });
}

/// Add a word to the OS user dictionary via the `--spell-learn` helper
/// process (fire-and-forget, off the UI thread).
pub fn learn_async(word: String) {
    std::thread::spawn(move || {
        if let Ok(exe) = std::env::current_exe() {
            let _ = std::process::Command::new(exe)
                .args(["--spell-learn", &word])
                .status();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::{SpellIssue, format_issues, utf16_range_to_bytes};

    #[test]
    fn utf16_offsets_map_to_bytes_across_multibyte_chars() {
        // "café wrld": é is 1 UTF-16 unit but 2 UTF-8 bytes.
        let text = "café wrld";
        // "wrld" is UTF-16 units [5, 9) but bytes [6, 10).
        assert_eq!(utf16_range_to_bytes(text, 5, 4), Some((6, 10)));
        assert_eq!(&text[6..10], "wrld");
        // Astral chars take 2 UTF-16 units and 4 bytes: "𝄞x" → x at u16 2, byte 4.
        let astral = "𝄞x";
        assert_eq!(utf16_range_to_bytes(astral, 2, 1), Some((4, 5)));
        // Range ending at end-of-string.
        assert_eq!(utf16_range_to_bytes("ab", 1, 1), Some((1, 2)));
    }

    #[test]
    fn format_issues_encodes_spelling_and_grammar_rows() {
        let out = format_issues(&[
            SpellIssue::Spelling {
                start: 0,
                end: 6,
                word: "helllo".into(),
            },
            SpellIssue::Grammar {
                start: 10,
                end: 17,
                text: "a apple".into(),
                description: "Use 'an'\tbefore\nvowels".into(),
                suggestions: vec!["an apple".into(), "the apple".into()],
            },
        ]);
        assert_eq!(
            out,
            "0\t6\thelllo\n10\t17\ta apple\tgrammar\tUse 'an' before vowels\tan apple\tthe apple"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn native_backend_reports_available() {
        // The checker itself is main-thread-affine (cargo test runs on worker
        // threads), so only the availability probe is exercised here; the
        // check/suggest paths are covered by using spell-mode in the editor.
        assert!(super::available());
    }

    #[test]
    fn mask_to_comment_ranges_preserves_utf8_byte_offsets_and_masks_code_noise() {
        // Multi-byte UTF-8 ("café") outside comments becomes spaces of equal
        // UTF-8 byte length so the trailing comment keeps its exact byte offset.
        let src = "let café = 1; // wrld `ident_name` https://example.com/foo ok\nlet y = 2;\n";
        let comment_start = src.find("// wrld").unwrap();
        let comment_end = src.find('\n').unwrap();
        let masked = super::mask_to_comment_ranges(src, 0, &[(comment_start, comment_end)]);
        assert_eq!(masked.len(), src.len());
        assert_eq!(masked.find("wrld"), src.find("wrld"));
        assert_eq!(masked.find("ok"), src.find("ok"));
        assert!(!masked.contains("café"));
        assert!(!masked.contains("let"));
        assert!(!masked.contains("ident_name"));
        assert!(!masked.contains("example.com"));
        // Newlines are preserved for line-oriented pipe checkers.
        assert_eq!(masked.matches('\n').count(), src.matches('\n').count());

        // No overlapping comments -> empty string (skip spell-check call).
        assert_eq!(super::mask_to_comment_ranges(src, 0, &[]), "");
        assert_eq!(
            super::mask_to_comment_ranges(
                "let y = 2;\n",
                comment_end + 1,
                &[(comment_start, comment_end)]
            ),
            ""
        );
    }
}
