//! Pure-Rust Unicode-aware regular expression engine (zero external dependencies).
//!
//! Supports literals, `.`, `^`, `$`, `\b`, `\B`, `\d`, `\D`, `\w`, `\W`, `\s`, `\S`,
//! character classes `[a-z0-9]`, negated classes `[^...]`, quantifiers `*`, `+`, `?`,
//! lazy quantifiers `*?`, `+?`, `??`, counted repetitions `{n}`, `{n,}`, `{n,m}`,
//! alternation `|`, capturing groups `(...)`, non-capturing `(?:...)`, and `(?i)` flag.

#[derive(Debug, Clone)]
pub struct Regex {
    ast: Node,
    group_count: usize,
    case_insensitive: bool,
}

#[derive(Debug, Clone)]
enum ClassItem {
    Single(char),
    Range(char, char),
    Digit,
    NotDigit,
    Word,
    NotWord,
    Space,
    NotSpace,
}

#[derive(Debug, Clone)]
struct CharClass {
    negated: bool,
    items: Vec<ClassItem>,
}

impl CharClass {
    fn matches(&self, ch: char, ci: bool) -> bool {
        let matched = self.items.iter().any(|item| match item {
            ClassItem::Single(c) => chars_eq(ch, *c, ci),
            ClassItem::Range(a, b) => {
                if ci {
                    let lc = ch.to_lowercase().next().unwrap_or(ch);
                    let la = a.to_lowercase().next().unwrap_or(*a);
                    let lb = b.to_lowercase().next().unwrap_or(*b);
                    lc >= la && lc <= lb
                } else {
                    ch >= *a && ch <= *b
                }
            }
            ClassItem::Digit => ch.is_ascii_digit(),
            ClassItem::NotDigit => !ch.is_ascii_digit(),
            ClassItem::Word => is_word_char(ch),
            ClassItem::NotWord => !is_word_char(ch),
            ClassItem::Space => ch.is_whitespace(),
            ClassItem::NotSpace => !ch.is_whitespace(),
        });
        if self.negated { !matched } else { matched }
    }
}

#[inline]
fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

#[inline]
fn chars_eq(a: char, b: char, ci: bool) -> bool {
    if ci {
        a.to_lowercase().eq(b.to_lowercase())
    } else {
        a == b
    }
}

#[derive(Debug, Clone)]
enum Node {
    Empty,
    Literal(char),
    Any,
    Class(CharClass),
    AnchorStart,
    AnchorEnd,
    WordBoundary(bool),
    Seq(Vec<Node>),
    Alt(Vec<Node>),
    Repeat {
        inner: Box<Node>,
        min: usize,
        max: Option<usize>,
        greedy: bool,
    },
    Group {
        index: Option<usize>,
        inner: Box<Node>,
    },
}

type CaptureSlots = Vec<Option<(usize, usize)>>;
type CandidateList = Vec<(usize, CaptureSlots)>;

#[derive(Debug, Clone)]
pub struct Match {
    /// Char index spans `(start, end)` for group 0 (whole match) and capturing groups 1..=N.
    pub groups: Vec<Option<(usize, usize)>>,
}

impl Regex {
    pub fn compile(pattern: &str) -> Result<Self, String> {
        let chars: Vec<char> = pattern.chars().collect();
        let mut p = RegexParser {
            chars: &chars,
            pos: 0,
            group_count: 0,
            case_insensitive: false,
        };
        let ast = p.parse_alt()?;
        if p.pos < p.chars.len() {
            return Err(format!(
                "unexpected '{}' at position {}",
                p.chars[p.pos], p.pos
            ));
        }
        Ok(Self {
            ast,
            group_count: p.group_count,
            case_insensitive: p.case_insensitive,
        })
    }

    pub fn is_match(&self, text: &str) -> bool {
        self.find(text).is_some()
    }

    pub fn find(&self, text: &str) -> Option<Match> {
        let chars: Vec<char> = text.chars().collect();
        self.find_at(&chars, 0)
    }

    pub fn find_all(&self, text: &str) -> Vec<Match> {
        let chars: Vec<char> = text.chars().collect();
        let mut out = Vec::new();
        let mut pos = 0;
        while pos <= chars.len() {
            let Some(m) = self.find_at(&chars, pos) else {
                break;
            };
            let (start, end) = m.groups[0].unwrap();
            out.push(m);
            if end == start {
                pos = end + 1;
            } else {
                pos = end;
            }
        }
        out
    }

    pub fn replace_first(&self, text: &str, replacement: &str) -> String {
        let chars: Vec<char> = text.chars().collect();
        let Some(m) = self.find_at(&chars, 0) else {
            return text.to_string();
        };
        let (start, end) = m.groups[0].unwrap();
        let mut out = String::new();
        out.extend(&chars[..start]);
        out.push_str(&expand_template(replacement, &chars, &m));
        out.extend(&chars[end..]);
        out
    }

    pub fn replace_all(&self, text: &str, replacement: &str) -> String {
        let chars: Vec<char> = text.chars().collect();
        let matches = self.find_all(text);
        if matches.is_empty() {
            return text.to_string();
        }
        let mut out = String::new();
        let mut cursor = 0;
        for m in matches {
            let (start, end) = m.groups[0].unwrap();
            out.extend(&chars[cursor..start]);
            out.push_str(&expand_template(replacement, &chars, &m));
            cursor = end;
        }
        out.extend(&chars[cursor..]);
        out
    }

    pub fn split(&self, text: &str) -> Vec<String> {
        let chars: Vec<char> = text.chars().collect();
        let matches = self.find_all(text);
        let mut out = Vec::new();
        let mut cursor = 0;
        for m in matches {
            let (start, end) = m.groups[0].unwrap();
            out.push(chars[cursor..start].iter().collect());
            cursor = end;
        }
        out.push(chars[cursor..].iter().collect());
        out
    }

    fn find_at(&self, chars: &[char], from: usize) -> Option<Match> {
        for start in from..=chars.len() {
            let mut groups = vec![None; self.group_count + 1];
            let mut steps = 0usize;
            if let Some(end) = self.exec_node(&self.ast, chars, start, &mut groups, &mut steps) {
                groups[0] = Some((start, end));
                return Some(Match { groups });
            }
        }
        None
    }

    fn exec_node(
        &self,
        node: &Node,
        chars: &[char],
        pos: usize,
        groups: &mut Vec<Option<(usize, usize)>>,
        steps: &mut usize,
    ) -> Option<usize> {
        self.exec_seq(std::slice::from_ref(node), chars, pos, groups, steps)
    }

    fn exec_seq(
        &self,
        nodes: &[Node],
        chars: &[char],
        pos: usize,
        groups: &mut Vec<Option<(usize, usize)>>,
        steps: &mut usize,
    ) -> Option<usize> {
        *steps += 1;
        if *steps > 2_000_000 {
            return None;
        }
        let Some((first, rest)) = nodes.split_first() else {
            return Some(pos);
        };

        match first {
            Node::Empty => self.exec_seq(rest, chars, pos, groups, steps),
            Node::Literal(c) => {
                if pos < chars.len() && chars_eq(chars[pos], *c, self.case_insensitive) {
                    self.exec_seq(rest, chars, pos + 1, groups, steps)
                } else {
                    None
                }
            }
            Node::Any => {
                if pos < chars.len() && chars[pos] != '\n' {
                    self.exec_seq(rest, chars, pos + 1, groups, steps)
                } else {
                    None
                }
            }
            Node::Class(cc) => {
                if pos < chars.len() && cc.matches(chars[pos], self.case_insensitive) {
                    self.exec_seq(rest, chars, pos + 1, groups, steps)
                } else {
                    None
                }
            }
            Node::AnchorStart => {
                if pos == 0 {
                    self.exec_seq(rest, chars, pos, groups, steps)
                } else {
                    None
                }
            }
            Node::AnchorEnd => {
                if pos == chars.len() {
                    self.exec_seq(rest, chars, pos, groups, steps)
                } else {
                    None
                }
            }
            Node::WordBoundary(is_boundary) => {
                let left = pos > 0 && is_word_char(chars[pos - 1]);
                let right = pos < chars.len() && is_word_char(chars[pos]);
                if (left != right) == *is_boundary {
                    self.exec_seq(rest, chars, pos, groups, steps)
                } else {
                    None
                }
            }
            Node::Seq(sub) => {
                let mut combined = Vec::with_capacity(sub.len() + rest.len());
                combined.extend(sub.iter().cloned());
                combined.extend(rest.iter().cloned());
                self.exec_seq(&combined, chars, pos, groups, steps)
            }
            Node::Alt(branches) => {
                let saved = groups.clone();
                for branch in branches {
                    let mut combined = Vec::with_capacity(1 + rest.len());
                    combined.push(branch.clone());
                    combined.extend(rest.iter().cloned());
                    if let Some(end) = self.exec_seq(&combined, chars, pos, groups, steps) {
                        return Some(end);
                    }
                    *groups = saved.clone();
                }
                None
            }
            Node::Group { index, inner } => {
                if let Some(idx) = index {
                    // Use an end-marker helper by matching inner with continuation
                    self.exec_group(*idx, inner, rest, chars, pos, groups, steps)
                } else {
                    let mut combined = Vec::with_capacity(1 + rest.len());
                    combined.push((**inner).clone());
                    combined.extend(rest.iter().cloned());
                    self.exec_seq(&combined, chars, pos, groups, steps)
                }
            }
            Node::Repeat {
                inner,
                min,
                max,
                greedy,
            } => self.exec_repeat(
                inner, *min, *max, *greedy, 0, rest, chars, pos, groups, steps,
            ),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn exec_group(
        &self,
        idx: usize,
        inner: &Node,
        rest: &[Node],
        chars: &[char],
        start: usize,
        groups: &mut Vec<Option<(usize, usize)>>,
        steps: &mut usize,
    ) -> Option<usize> {
        // Collect candidate end positions of `inner` (ordered by preference)
        let saved = groups.clone();
        let mut candidates = Vec::new();
        self.collect_matches(inner, chars, start, groups, steps, &mut candidates);
        for (end_pos, mut cand_groups) in candidates {
            cand_groups[idx] = Some((start, end_pos));
            if let Some(final_end) = self.exec_seq(rest, chars, end_pos, &mut cand_groups, steps) {
                *groups = cand_groups;
                return Some(final_end);
            }
        }
        *groups = saved;
        None
    }

    fn collect_matches(
        &self,
        node: &Node,
        chars: &[char],
        pos: usize,
        groups: &mut CaptureSlots,
        steps: &mut usize,
        out: &mut CandidateList,
    ) {
        self.collect_seq(std::slice::from_ref(node), chars, pos, groups, steps, out);
    }

    fn collect_seq(
        &self,
        nodes: &[Node],
        chars: &[char],
        pos: usize,
        groups: &mut CaptureSlots,
        steps: &mut usize,
        out: &mut CandidateList,
    ) {
        *steps += 1;
        if *steps > 2_000_000 || out.len() >= 256 {
            return;
        }
        let Some((first, rest)) = nodes.split_first() else {
            out.push((pos, groups.clone()));
            return;
        };
        match first {
            Node::Empty => self.collect_seq(rest, chars, pos, groups, steps, out),
            Node::Literal(c) => {
                if pos < chars.len() && chars_eq(chars[pos], *c, self.case_insensitive) {
                    self.collect_seq(rest, chars, pos + 1, groups, steps, out);
                }
            }
            Node::Any => {
                if pos < chars.len() && chars[pos] != '\n' {
                    self.collect_seq(rest, chars, pos + 1, groups, steps, out);
                }
            }
            Node::Class(cc) => {
                if pos < chars.len() && cc.matches(chars[pos], self.case_insensitive) {
                    self.collect_seq(rest, chars, pos + 1, groups, steps, out);
                }
            }
            Node::AnchorStart => {
                if pos == 0 {
                    self.collect_seq(rest, chars, pos, groups, steps, out);
                }
            }
            Node::AnchorEnd => {
                if pos == chars.len() {
                    self.collect_seq(rest, chars, pos, groups, steps, out);
                }
            }
            Node::WordBoundary(is_boundary) => {
                let left = pos > 0 && is_word_char(chars[pos - 1]);
                let right = pos < chars.len() && is_word_char(chars[pos]);
                if (left != right) == *is_boundary {
                    self.collect_seq(rest, chars, pos, groups, steps, out);
                }
            }
            Node::Seq(sub) => {
                let mut combined = Vec::with_capacity(sub.len() + rest.len());
                combined.extend(sub.iter().cloned());
                combined.extend(rest.iter().cloned());
                self.collect_seq(&combined, chars, pos, groups, steps, out);
            }
            Node::Alt(branches) => {
                let saved = groups.clone();
                for branch in branches {
                    let mut combined = Vec::with_capacity(1 + rest.len());
                    combined.push(branch.clone());
                    combined.extend(rest.iter().cloned());
                    self.collect_seq(&combined, chars, pos, groups, steps, out);
                    *groups = saved.clone();
                }
            }
            Node::Group { index, inner } => {
                let saved = groups.clone();
                let mut inner_matches = Vec::new();
                self.collect_matches(inner, chars, pos, groups, steps, &mut inner_matches);
                for (end_pos, mut cand) in inner_matches {
                    if let Some(idx) = index {
                        cand[*idx] = Some((pos, end_pos));
                    }
                    self.collect_seq(rest, chars, end_pos, &mut cand, steps, out);
                }
                *groups = saved;
            }
            Node::Repeat {
                inner,
                min,
                max,
                greedy,
            } => {
                self.collect_repeat(
                    inner, *min, *max, *greedy, 0, rest, chars, pos, groups, steps, out,
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn collect_repeat(
        &self,
        inner: &Node,
        min: usize,
        max: Option<usize>,
        greedy: bool,
        count: usize,
        rest: &[Node],
        chars: &[char],
        pos: usize,
        groups: &mut CaptureSlots,
        steps: &mut usize,
        out: &mut CandidateList,
    ) {
        if *steps > 2_000_000 || out.len() >= 256 {
            return;
        }
        let can_stop = count >= min;
        let can_more = max.is_none_or(|m| count < m);

        if !greedy && can_stop {
            let saved = groups.clone();
            self.collect_seq(rest, chars, pos, groups, steps, out);
            *groups = saved;
        }
        if can_more {
            let saved = groups.clone();
            let mut one = Vec::new();
            self.collect_matches(inner, chars, pos, groups, steps, &mut one);
            for (next_pos, mut cand) in one {
                if next_pos == pos && count >= min {
                    continue; // Prevent zero-width infinite loop
                }
                self.collect_repeat(
                    inner,
                    min,
                    max,
                    greedy,
                    count + 1,
                    rest,
                    chars,
                    next_pos,
                    &mut cand,
                    steps,
                    out,
                );
            }
            *groups = saved;
        }
        if greedy && can_stop {
            let saved = groups.clone();
            self.collect_seq(rest, chars, pos, groups, steps, out);
            *groups = saved;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn exec_repeat(
        &self,
        inner: &Node,
        min: usize,
        max: Option<usize>,
        greedy: bool,
        count: usize,
        rest: &[Node],
        chars: &[char],
        pos: usize,
        groups: &mut Vec<Option<(usize, usize)>>,
        steps: &mut usize,
    ) -> Option<usize> {
        *steps += 1;
        if *steps > 2_000_000 {
            return None;
        }
        let can_stop = count >= min;
        let can_more = max.is_none_or(|m| count < m);

        if !greedy && can_stop {
            let saved = groups.clone();
            if let Some(end) = self.exec_seq(rest, chars, pos, groups, steps) {
                return Some(end);
            }
            *groups = saved;
        }

        if can_more {
            let saved = groups.clone();
            let mut one = Vec::new();
            self.collect_matches(inner, chars, pos, groups, steps, &mut one);
            for (next_pos, mut cand) in one {
                if next_pos == pos && count >= min {
                    continue;
                }
                if let Some(end) = self.exec_repeat(
                    inner,
                    min,
                    max,
                    greedy,
                    count + 1,
                    rest,
                    chars,
                    next_pos,
                    &mut cand,
                    steps,
                ) {
                    *groups = cand;
                    return Some(end);
                }
            }
            *groups = saved;
        }

        if greedy && can_stop {
            let saved = groups.clone();
            if let Some(end) = self.exec_seq(rest, chars, pos, groups, steps) {
                return Some(end);
            }
            *groups = saved;
        }

        None
    }
}

fn expand_template(template: &str, chars: &[char], m: &Match) -> String {
    let mut out = String::new();
    let tchars: Vec<char> = template.chars().collect();
    let mut i = 0;
    while i < tchars.len() {
        if tchars[i] == '$' && i + 1 < tchars.len() {
            if tchars[i + 1] == '$' {
                out.push('$');
                i += 2;
                continue;
            }
            if tchars[i + 1].is_ascii_digit() {
                let start = i + 1;
                let mut end = start;
                while end < tchars.len() && tchars[end].is_ascii_digit() {
                    end += 1;
                }
                let num_str: String = tchars[start..end].iter().collect();
                if let Ok(idx) = num_str.parse::<usize>()
                    && let Some(Some((gs, ge))) = m.groups.get(idx)
                {
                    out.extend(&chars[*gs..*ge]);
                }
                i = end;
                continue;
            }
        }
        out.push(tchars[i]);
        i += 1;
    }
    out
}

struct RegexParser<'a> {
    chars: &'a [char],
    pos: usize,
    group_count: usize,
    case_insensitive: bool,
}

impl<'a> RegexParser<'a> {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn parse_alt(&mut self) -> Result<Node, String> {
        let mut branches = vec![self.parse_seq()?];
        while self.peek() == Some('|') {
            self.pos += 1;
            branches.push(self.parse_seq()?);
        }
        if branches.len() == 1 {
            Ok(branches.pop().unwrap())
        } else {
            Ok(Node::Alt(branches))
        }
    }

    fn parse_seq(&mut self) -> Result<Node, String> {
        let mut items = Vec::new();
        while let Some(c) = self.peek() {
            if c == '|' || c == ')' {
                break;
            }
            let atom = self.parse_quantified()?;
            items.push(atom);
        }
        if items.is_empty() {
            Ok(Node::Empty)
        } else if items.len() == 1 {
            Ok(items.pop().unwrap())
        } else {
            Ok(Node::Seq(items))
        }
    }

    fn parse_quantified(&mut self) -> Result<Node, String> {
        let mut node = self.parse_atom()?;
        while let Some(c) = self.peek() {
            let (min, max) = match c {
                '*' => {
                    self.pos += 1;
                    (0, None)
                }
                '+' => {
                    self.pos += 1;
                    (1, None)
                }
                '?' => {
                    self.pos += 1;
                    (0, Some(1))
                }
                '{' => {
                    if let Some(bounds) = self.try_parse_brace_quantifier() {
                        bounds
                    } else {
                        break;
                    }
                }
                _ => break,
            };
            let greedy = if self.peek() == Some('?') {
                self.pos += 1;
                false
            } else {
                true
            };
            node = Node::Repeat {
                inner: Box::new(node),
                min,
                max,
                greedy,
            };
        }
        Ok(node)
    }

    fn try_parse_brace_quantifier(&mut self) -> Option<(usize, Option<usize>)> {
        let saved = self.pos;
        self.pos += 1; // '{'
        let min = self.parse_uint()?;
        match self.peek() {
            Some('}') => {
                self.pos += 1;
                Some((min, Some(min)))
            }
            Some(',') => {
                self.pos += 1;
                if self.peek() == Some('}') {
                    self.pos += 1;
                    Some((min, None))
                } else if let Some(max) = self.parse_uint()
                    && self.peek() == Some('}')
                    && max >= min
                {
                    self.pos += 1;
                    Some((min, Some(max)))
                } else {
                    self.pos = saved;
                    None
                }
            }
            _ => {
                self.pos = saved;
                None
            }
        }
    }

    fn parse_uint(&mut self) -> Option<usize> {
        let start = self.pos;
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.pos += 1;
        }
        if self.pos == start {
            return None;
        }
        let s: String = self.chars[start..self.pos].iter().collect();
        s.parse::<usize>().ok()
    }

    fn parse_atom(&mut self) -> Result<Node, String> {
        let c = self
            .peek()
            .ok_or_else(|| "unexpected end of regex".to_string())?;
        match c {
            '.' => {
                self.pos += 1;
                Ok(Node::Any)
            }
            '^' => {
                self.pos += 1;
                Ok(Node::AnchorStart)
            }
            '$' => {
                self.pos += 1;
                Ok(Node::AnchorEnd)
            }
            '\\' => self.parse_escape(),
            '[' => self.parse_class(),
            '(' => {
                self.pos += 1;
                if self.peek() == Some('?') {
                    self.pos += 1;
                    if self.peek() == Some(':') {
                        self.pos += 1;
                        let inner = self.parse_alt()?;
                        if self.peek() != Some(')') {
                            return Err("unclosed non-capturing group".to_string());
                        }
                        self.pos += 1;
                        return Ok(Node::Group {
                            index: None,
                            inner: Box::new(inner),
                        });
                    }
                    if self.peek() == Some('i') {
                        self.pos += 1;
                        if self.peek() == Some(')') {
                            self.pos += 1;
                            self.case_insensitive = true;
                            return Ok(Node::Empty);
                        }
                        if self.peek() == Some(':') {
                            self.pos += 1;
                            self.case_insensitive = true;
                            let inner = self.parse_alt()?;
                            if self.peek() != Some(')') {
                                return Err("unclosed group".to_string());
                            }
                            self.pos += 1;
                            return Ok(Node::Group {
                                index: None,
                                inner: Box::new(inner),
                            });
                        }
                    }
                    return Err("unsupported '(?...' group syntax".to_string());
                }
                self.group_count += 1;
                let idx = self.group_count;
                let inner = self.parse_alt()?;
                if self.peek() != Some(')') {
                    return Err("unclosed capturing group '('".to_string());
                }
                self.pos += 1;
                Ok(Node::Group {
                    index: Some(idx),
                    inner: Box::new(inner),
                })
            }
            '*' | '+' | '?' => Err(format!("nothing to repeat before '{c}'")),
            _ => {
                self.pos += 1;
                Ok(Node::Literal(c))
            }
        }
    }

    fn parse_escape(&mut self) -> Result<Node, String> {
        self.pos += 1; // '\\'
        let esc = self
            .peek()
            .ok_or_else(|| "trailing backslash in regex".to_string())?;
        self.pos += 1;
        match esc {
            'd' => Ok(Node::Class(CharClass {
                negated: false,
                items: vec![ClassItem::Digit],
            })),
            'D' => Ok(Node::Class(CharClass {
                negated: false,
                items: vec![ClassItem::NotDigit],
            })),
            'w' => Ok(Node::Class(CharClass {
                negated: false,
                items: vec![ClassItem::Word],
            })),
            'W' => Ok(Node::Class(CharClass {
                negated: false,
                items: vec![ClassItem::NotWord],
            })),
            's' => Ok(Node::Class(CharClass {
                negated: false,
                items: vec![ClassItem::Space],
            })),
            'S' => Ok(Node::Class(CharClass {
                negated: false,
                items: vec![ClassItem::NotSpace],
            })),
            'b' => Ok(Node::WordBoundary(true)),
            'B' => Ok(Node::WordBoundary(false)),
            'n' => Ok(Node::Literal('\n')),
            'r' => Ok(Node::Literal('\r')),
            't' => Ok(Node::Literal('\t')),
            other => Ok(Node::Literal(other)),
        }
    }

    fn parse_class(&mut self) -> Result<Node, String> {
        self.pos += 1; // '['
        let negated = if self.peek() == Some('^') {
            self.pos += 1;
            true
        } else {
            false
        };
        let mut items = Vec::new();
        let mut first = true;
        while let Some(c) = self.peek() {
            if c == ']' && !first {
                self.pos += 1;
                return Ok(Node::Class(CharClass { negated, items }));
            }
            first = false;
            let item = self.parse_class_item()?;
            if let ClassItem::Single(start_ch) = item
                && self.peek() == Some('-')
                && self.chars.get(self.pos + 1).is_some_and(|&n| n != ']')
            {
                self.pos += 1; // '-'
                let end_item = self.parse_class_item()?;
                if let ClassItem::Single(end_ch) = end_item {
                    if end_ch < start_ch {
                        return Err("invalid character range in [...]".to_string());
                    }
                    items.push(ClassItem::Range(start_ch, end_ch));
                } else {
                    items.push(ClassItem::Single(start_ch));
                    items.push(ClassItem::Single('-'));
                    items.push(end_item);
                }
            } else {
                items.push(item);
            }
        }
        Err("unclosed character class '['".to_string())
    }

    fn parse_class_item(&mut self) -> Result<ClassItem, String> {
        let c = self
            .peek()
            .ok_or_else(|| "unclosed character class '['".to_string())?;
        self.pos += 1;
        if c != '\\' {
            return Ok(ClassItem::Single(c));
        }
        let esc = self
            .peek()
            .ok_or_else(|| "trailing backslash in character class".to_string())?;
        self.pos += 1;
        match esc {
            'd' => Ok(ClassItem::Digit),
            'D' => Ok(ClassItem::NotDigit),
            'w' => Ok(ClassItem::Word),
            'W' => Ok(ClassItem::NotWord),
            's' => Ok(ClassItem::Space),
            'S' => Ok(ClassItem::NotSpace),
            'n' => Ok(ClassItem::Single('\n')),
            'r' => Ok(ClassItem::Single('\r')),
            't' => Ok(ClassItem::Single('\t')),
            other => Ok(ClassItem::Single(other)),
        }
    }
}
