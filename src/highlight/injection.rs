//! Injected-language highlighting (e.g. fenced code blocks inside Markdown/Org).

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;

use ropey::Rope;
use streaming_iterator::StreamingIterator;
use tree_sitter::{Node, Query, QueryCursor};

use super::faces::Face;
use super::languages::injection_lang_id;
use super::{Highlighter, rope_text};

/// Detection + sub-highlighter cache for language injection.
pub(super) struct Injection {
    pub(super) query: Query,
    pub(super) lang_capture: u32,
    pub(super) content_capture: u32,
    pub(super) cache: RefCell<HashMap<String, Option<Box<Highlighter>>>>,
    /// Highlighted spans of each injected block, keyed by its content, so a
    /// paint doesn't reparse every visible block from scratch.
    pub(super) spans: RefCell<HashMap<InjectionKey, InjectedSpans>>,
}

/// `(language id, content hash, content length)` of one injected block.
type InjectionKey = (&'static str, u64, usize);

/// A block's spans relative to its content start, plus whether a paint used
/// it since the last buffer change (unused entries are pruned on the next).
pub(super) struct InjectedSpans {
    spans: Vec<(Range<usize>, Face)>,
    used: bool,
}

impl Injection {
    /// The buffer changed: drop cached blocks no paint has asked for since the
    /// previous change (edited blocks hash to a new key, so their old entry is
    /// garbage), keeping on-screen untouched blocks warm.
    pub(super) fn prune_spans(&self) {
        self.spans
            .borrow_mut()
            .retain(|_, e| std::mem::take(&mut e.used));
    }
}

/// Hash `range` of `rope` without copying it out.
fn hash_rope_range(rope: &Rope, range: Range<usize>) -> u64 {
    use std::hash::Hasher;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for chunk in rope.byte_slice(range).chunks() {
        h.write(chunk.as_bytes());
    }
    h.finish()
}

impl Highlighter {
    /// For each injected region (fenced code block) intersecting `range`, run the
    /// embedded language's highlighter over its content and push the resulting
    /// spans (offset into the buffer, clipped to `range`) onto `captures`. No-op
    /// unless this grammar injects. Only visible regions are parsed, so the cost
    /// scales with the viewport, not the whole file.
    pub(super) fn append_injected_spans(
        &self,
        rope: &Rope,
        range: &Range<usize>,
        captures: &mut Vec<(usize, usize, Face)>,
    ) {
        let (Some(inj), Some(tree)) = (self.injection.as_ref(), self.tree.as_ref()) else {
            return;
        };
        let mut cursor = QueryCursor::new();
        cursor.set_byte_range(range.clone());
        let provider = rope_text(rope);
        let mut cache = inj.cache.borrow_mut();
        let mut spans_cache = inj.spans.borrow_mut();
        let mut matches = cursor.matches(&inj.query, tree.root_node(), provider);
        while let Some(m) = matches.next() {
            let mut tag: Option<String> = None;
            let mut content: Option<Node> = None;
            for cap in m.captures() {
                if cap.index == inj.lang_capture {
                    tag = Some(rope.byte_slice(cap.node.byte_range()).to_string());
                } else if cap.index == inj.content_capture {
                    content = Some(cap.node);
                }
            }
            let (Some(tag), Some(content)) = (tag, content) else {
                continue;
            };
            let Some(lang_id) = injection_lang_id(&tag) else {
                continue;
            };
            let cr = content.byte_range();
            let cs = cr.start;
            let key = (lang_id, hash_rope_range(rope, cr.clone()), cr.len());
            let entry = match spans_cache.entry(key) {
                std::collections::hash_map::Entry::Occupied(o) => o.into_mut(),
                std::collections::hash_map::Entry::Vacant(v) => {
                    // Lazily build (and cache) the sub-highlighter for this language.
                    let sub = cache
                        .entry(lang_id.to_string())
                        .or_insert_with(|| Highlighter::for_language(lang_id).map(Box::new));
                    let Some(sub) = sub.as_mut() else {
                        continue;
                    };
                    // Parse the whole block as a standalone document (so the
                    // sub-grammar never sees a truncated fragment); spans are
                    // stored relative to the block and reused until it changes.
                    let text: String = rope.byte_slice(cr.clone()).to_string();
                    let sub_rope = Rope::from_str(&text);
                    sub.set_text(&sub_rope);
                    let spans = sub
                        .spans_in(&sub_rope, 0..text.len())
                        .into_iter()
                        .filter_map(|s| s.face.map(|f| (s.range, f)))
                        .collect();
                    v.insert(InjectedSpans { spans, used: false })
                }
            };
            entry.used = true;
            // Shift to absolute offsets and clip to the requested range.
            // `set_byte_range` above already limited us to blocks intersecting
            // the viewport.
            for (r, face) in &entry.spans {
                let start = (r.start + cs).max(range.start);
                let end = (r.end + cs).min(range.end);
                if end > start {
                    captures.push((start, end, *face));
                }
            }
        }
    }
}
