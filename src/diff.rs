//! Linear-space Myers diff engine for lines and words (replaces the `similar` crate).

use std::ops::Range;

/// Operation tag matching `similar::DiffTag`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DiffTag {
    Equal,
    Delete,
    Insert,
    Replace,
}

/// Per-element change tag matching `similar::ChangeTag`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChangeTag {
    Equal,
    Delete,
    Insert,
}

/// One contiguous diff operation between ranges in `old` and `new`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DiffOp {
    tag: DiffTag,
    old_range: Range<usize>,
    new_range: Range<usize>,
}

impl DiffOp {
    pub(crate) fn as_tag_tuple(&self) -> (DiffTag, Range<usize>, Range<usize>) {
        (self.tag, self.old_range.clone(), self.new_range.clone())
    }
}

/// A single token change emitted by [`TextDiff::iter_all_changes`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Change<'a> {
    tag: ChangeTag,
    value: &'a str,
}

impl<'a> Change<'a> {
    pub(crate) fn tag(&self) -> ChangeTag {
        self.tag
    }

    pub(crate) fn value(&self) -> &'a str {
        self.value
    }
}

/// Line- or word-level diff between two strings.
pub(crate) struct TextDiff<'a> {
    old_slices: Vec<&'a str>,
    new_slices: Vec<&'a str>,
    ops: Vec<DiffOp>,
}

impl<'a> TextDiff<'a> {
    /// Diff `old` and `new` line by line, keeping each line's trailing `\n` / `\r\n`.
    pub(crate) fn from_lines(old: &'a str, new: &'a str) -> Self {
        let old_slices = split_lines_keep_ending(old);
        let new_slices = split_lines_keep_ending(new);
        let ops = compute_diff_ops(&old_slices, &new_slices);
        Self {
            old_slices,
            new_slices,
            ops,
        }
    }

    /// Diff `old` and `new` word by word (word runs, whitespace runs, punctuation tokens).
    pub(crate) fn from_words(old: &'a str, new: &'a str) -> Self {
        let old_slices = split_words(old);
        let new_slices = split_words(new);
        let ops = compute_diff_ops(&old_slices, &new_slices);
        Self {
            old_slices,
            new_slices,
            ops,
        }
    }

    pub(crate) fn ops(&self) -> &[DiffOp] {
        &self.ops
    }

    pub(crate) fn iter_all_changes(&self) -> Vec<Change<'a>> {
        let mut out = Vec::with_capacity(self.old_slices.len().max(self.new_slices.len()));
        for op in &self.ops {
            match op.tag {
                DiffTag::Equal => {
                    for &s in &self.old_slices[op.old_range.clone()] {
                        out.push(Change {
                            tag: ChangeTag::Equal,
                            value: s,
                        });
                    }
                }
                DiffTag::Delete => {
                    for &s in &self.old_slices[op.old_range.clone()] {
                        out.push(Change {
                            tag: ChangeTag::Delete,
                            value: s,
                        });
                    }
                }
                DiffTag::Insert => {
                    for &s in &self.new_slices[op.new_range.clone()] {
                        out.push(Change {
                            tag: ChangeTag::Insert,
                            value: s,
                        });
                    }
                }
                DiffTag::Replace => {
                    for &s in &self.old_slices[op.old_range.clone()] {
                        out.push(Change {
                            tag: ChangeTag::Delete,
                            value: s,
                        });
                    }
                    for &s in &self.new_slices[op.new_range.clone()] {
                        out.push(Change {
                            tag: ChangeTag::Insert,
                            value: s,
                        });
                    }
                }
            }
        }
        out
    }
}

fn split_lines_keep_ending(s: &str) -> Vec<&str> {
    if s.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut start = 0;
    for (idx, b) in s.bytes().enumerate() {
        if b == b'\n' {
            out.push(&s[start..=idx]);
            start = idx + 1;
        }
    }
    if start < s.len() {
        out.push(&s[start..]);
    }
    out
}

fn split_words(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut chars = s.char_indices().peekable();
    while let Some(&(start, ch)) = chars.peek() {
        if ch == '\r' {
            chars.next();
            if let Some(&(_, '\n')) = chars.peek() {
                chars.next();
            }
            let end = chars.peek().map_or(s.len(), |&(i, _)| i);
            out.push(&s[start..end]);
        } else if ch == '\n' {
            chars.next();
            out.push(&s[start..start + 1]);
        } else if ch.is_whitespace() {
            chars.next();
            while let Some(&(_, c)) = chars.peek() {
                if c.is_whitespace() && c != '\n' && c != '\r' {
                    chars.next();
                } else {
                    break;
                }
            }
            let end = chars.peek().map_or(s.len(), |&(i, _)| i);
            out.push(&s[start..end]);
        } else if ch.is_alphanumeric() || ch == '_' {
            chars.next();
            while let Some(&(_, c)) = chars.peek() {
                if c.is_alphanumeric() || c == '_' {
                    chars.next();
                } else {
                    break;
                }
            }
            let end = chars.peek().map_or(s.len(), |&(i, _)| i);
            out.push(&s[start..end]);
        } else {
            chars.next();
            let end = chars.peek().map_or(s.len(), |&(i, _)| i);
            out.push(&s[start..end]);
        }
    }
    out
}

// --- Linear-space Myers diff (Hirschberg divide-and-conquer) -----------------

#[derive(Debug, Clone, Copy)]
enum RawOp {
    Equal(usize, usize, usize), // old_start, new_start, len
    Delete(usize),              // len
    Insert(usize),              // len
}

fn compute_diff_ops<T: PartialEq>(old: &[T], new: &[T]) -> Vec<DiffOp> {
    let mut raw = Vec::new();
    let mut vf = Vec::new();
    let mut vb = Vec::new();
    myers_conquer(
        old,
        0..old.len(),
        new,
        0..new.len(),
        &mut vf,
        &mut vb,
        &mut raw,
    );
    coalesce_ops(raw)
}

fn myers_conquer<T: PartialEq>(
    old: &[T],
    old_range: Range<usize>,
    new: &[T],
    new_range: Range<usize>,
    vf: &mut Vec<isize>,
    vb: &mut Vec<isize>,
    out: &mut Vec<RawOp>,
) {
    let mut o_start = old_range.start;
    let mut o_end = old_range.end;
    let mut n_start = new_range.start;
    let mut n_end = new_range.end;

    // Trim common prefix.
    let mut pre = 0;
    while o_start + pre < o_end && n_start + pre < n_end && old[o_start + pre] == new[n_start + pre]
    {
        pre += 1;
    }
    if pre > 0 {
        out.push(RawOp::Equal(o_start, n_start, pre));
        o_start += pre;
        n_start += pre;
    }

    // Trim common suffix.
    let mut suf = 0;
    while o_end > o_start && n_end > n_start && old[o_end - 1] == new[n_end - 1] {
        o_end -= 1;
        n_end -= 1;
        suf += 1;
    }

    let n = o_end - o_start;
    let m = n_end - n_start;

    if n == 0 && m > 0 {
        out.push(RawOp::Insert(m));
    } else if m == 0 && n > 0 {
        out.push(RawOp::Delete(n));
    } else if n > 0 && m > 0 {
        if let Some((mid_x, mid_y, snake_len)) =
            find_middle_snake(&old[o_start..o_end], &new[n_start..n_end], vf, vb)
        {
            myers_conquer(
                old,
                o_start..(o_start + mid_x),
                new,
                n_start..(n_start + mid_y),
                vf,
                vb,
                out,
            );
            if snake_len > 0 {
                out.push(RawOp::Equal(o_start + mid_x, n_start + mid_y, snake_len));
            }
            myers_conquer(
                old,
                (o_start + mid_x + snake_len)..o_end,
                new,
                (n_start + mid_y + snake_len)..n_end,
                vf,
                vb,
                out,
            );
        } else {
            out.push(RawOp::Delete(n));
            out.push(RawOp::Insert(m));
        }
    }

    if suf > 0 {
        out.push(RawOp::Equal(o_end, n_end, suf));
    }
}

/// Finds the middle snake `(x, y, snake_len)` in `a` × `b` using Myers' bidirectional linear-space
/// algorithm. Returns `None` only if `a` and `b` share no common elements at all.
fn find_middle_snake<T: PartialEq>(
    a: &[T],
    b: &[T],
    vf: &mut Vec<isize>,
    vb: &mut Vec<isize>,
) -> Option<(usize, usize, usize)> {
    let n = a.len() as isize;
    let m = b.len() as isize;
    let delta = n - m;
    let odd = (delta & 1) != 0;
    let max_d = (n + m + 1) / 2;
    let offset = max_d + 1;
    let size = (2 * max_d + 3) as usize;

    if vf.len() < size {
        vf.resize(size, 0);
        vb.resize(size, 0);
    }
    vf[(offset + 1) as usize] = 0;
    vb[(offset + 1) as usize] = 0;

    for d in 0..=max_d {
        // Forward pass.
        let mut k = -d;
        while k <= d {
            let idx = (offset + k) as usize;
            let mut x = if k == -d || (k != d && vf[idx - 1] < vf[idx + 1]) {
                vf[idx + 1]
            } else {
                vf[idx - 1] + 1
            };
            let mut y = x - k;
            let x0 = x;
            let y0 = y;
            while x < n && y < m && a[x as usize] == b[y as usize] {
                x += 1;
                y += 1;
            }
            vf[idx] = x;

            if odd && k >= delta - (d - 1) && k <= delta + (d - 1) {
                let rev_k = delta - k;
                let rev_x = n - vb[(offset + rev_k) as usize];
                if x >= rev_x {
                    return Some((x0 as usize, y0 as usize, (x - x0) as usize));
                }
            }
            k += 2;
        }

        // Backward pass.
        let mut k = -d;
        while k <= d {
            let idx = (offset + k) as usize;
            let mut u = if k == -d || (k != d && vb[idx - 1] < vb[idx + 1]) {
                vb[idx + 1]
            } else {
                vb[idx - 1] + 1
            };
            let mut v = u - k;
            let u0 = u;
            while u < n && v < m && a[(n - 1 - u) as usize] == b[(m - 1 - v) as usize] {
                u += 1;
                v += 1;
            }
            vb[idx] = u;

            if !odd && k >= delta - d && k <= delta + d {
                let fwd_k = delta - k;
                let fwd_x = vf[(offset + fwd_k) as usize];
                let rev_x = n - u;
                if fwd_x >= rev_x {
                    let snake_len = (u - u0) as usize;
                    let sx = (n - u) as usize;
                    let sy = (m - v) as usize;
                    return Some((sx, sy, snake_len));
                }
            }
            k += 2;
        }
    }
    None
}

fn coalesce_ops(raw: Vec<RawOp>) -> Vec<DiffOp> {
    let mut ops: Vec<DiffOp> = Vec::new();
    let mut o_pos = 0usize;
    let mut n_pos = 0usize;

    let mut i = 0;
    while i < raw.len() {
        match raw[i] {
            RawOp::Equal(os, ns, len) => {
                debug_assert_eq!(os, o_pos);
                debug_assert_eq!(ns, n_pos);
                if let Some(last) = ops.last_mut()
                    && last.tag == DiffTag::Equal
                {
                    last.old_range.end += len;
                    last.new_range.end += len;
                } else {
                    ops.push(DiffOp {
                        tag: DiffTag::Equal,
                        old_range: o_pos..(o_pos + len),
                        new_range: n_pos..(n_pos + len),
                    });
                }
                o_pos += len;
                n_pos += len;
                i += 1;
            }
            RawOp::Delete(_) | RawOp::Insert(_) => {
                let old_start = o_pos;
                let new_start = n_pos;
                while i < raw.len() {
                    match raw[i] {
                        RawOp::Delete(len) => {
                            o_pos += len;
                            i += 1;
                        }
                        RawOp::Insert(len) => {
                            n_pos += len;
                            i += 1;
                        }
                        RawOp::Equal(_, _, _) => break,
                    }
                }
                let tag = match (o_pos > old_start, n_pos > new_start) {
                    (true, true) => DiffTag::Replace,
                    (true, false) => DiffTag::Delete,
                    (false, true) => DiffTag::Insert,
                    (false, false) => continue,
                };
                ops.push(DiffOp {
                    tag,
                    old_range: old_start..o_pos,
                    new_range: new_start..n_pos,
                });
            }
        }
    }
    ops
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_diff_reconstructs_new_text() {
        let cases = [
            ("", ""),
            ("a\n", ""),
            ("", "a\n"),
            ("a\nb\nc\n", "a\nB\nc\nd\n"),
            ("one\ntwo\nthree\nfour\n", "one\nthree\nfive\n"),
            ("x\ny\nz", "a\nx\nb\nz\nc"),
        ];
        for (old, new) in cases {
            let diff = TextDiff::from_lines(old, new);
            let mut reconstructed_old = String::new();
            let mut reconstructed_new = String::new();
            for ch in diff.iter_all_changes() {
                match ch.tag() {
                    ChangeTag::Equal => {
                        reconstructed_old.push_str(ch.value());
                        reconstructed_new.push_str(ch.value());
                    }
                    ChangeTag::Delete => reconstructed_old.push_str(ch.value()),
                    ChangeTag::Insert => reconstructed_new.push_str(ch.value()),
                }
            }
            assert_eq!(reconstructed_old, old);
            assert_eq!(reconstructed_new, new);
        }
    }

    #[test]
    fn word_diff_highlights_intra_line_edit() {
        let diff = TextDiff::from_words("let x = foo(1);", "let x = bar(1);");
        let changes: Vec<(ChangeTag, &str)> = diff
            .iter_all_changes()
            .into_iter()
            .map(|c| (c.tag(), c.value()))
            .collect();
        assert!(changes.contains(&(ChangeTag::Delete, "foo")));
        assert!(changes.contains(&(ChangeTag::Insert, "bar")));
        assert!(changes.contains(&(ChangeTag::Equal, "let")));
    }
}
