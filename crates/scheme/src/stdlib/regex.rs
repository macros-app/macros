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

#[derive(Clone, Copy)]
enum Step<'a> {
    Node(&'a Node),
    CloseGroup {
        idx: usize,
        start: usize,
    },
    Repeat {
        inner: &'a Node,
        min: usize,
        max: Option<usize>,
        greedy: bool,
        count: usize,
        prev_pos: Option<usize>,
    },
}

#[derive(Debug, Clone)]
pub struct Match {
    /// Char index spans `(start, end)` for group 0 (whole match) and capturing groups 1..=N.
    pub groups: Vec<Option<(usize, usize)>>,
}

const MAX_REGEX_PARSE_DEPTH: usize = 64;
const MAX_REGEX_EXEC_DEPTH: usize = 256;
const MAX_REGEX_STEPS: usize = 50_000;
const MAX_REPEAT_BOUND: usize = 10_000;

impl Regex {
    pub fn compile(pattern: &str) -> Result<Self, String> {
        let chars: Vec<char> = pattern.chars().collect();
        let mut p = RegexParser {
            chars: &chars,
            pos: 0,
            group_count: 0,
            case_insensitive: false,
            depth: 0,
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
        let mut steps = 0usize;
        self.find_at(&chars, 0, &mut steps)
    }

    pub fn find_all(&self, text: &str) -> Vec<Match> {
        let chars: Vec<char> = text.chars().collect();
        let mut out = Vec::new();
        let mut pos = 0;
        let mut steps = 0usize;
        while pos <= chars.len() && steps <= MAX_REGEX_STEPS {
            let Some(m) = self.find_at(&chars, pos, &mut steps) else {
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
        let mut steps = 0usize;
        let Some(m) = self.find_at(&chars, 0, &mut steps) else {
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

    fn find_at(&self, chars: &[char], from: usize, steps: &mut usize) -> Option<Match> {
        let mut groups = vec![None; self.group_count + 1];
        let mut stack = Vec::with_capacity(32);
        for start in from..=chars.len() {
            if *steps > MAX_REGEX_STEPS {
                return None;
            }
            groups.fill(None);
            stack.clear();
            stack.push(Step::Node(&self.ast));
            if let Some(end) = self.exec_stack(&mut stack, chars, start, &mut groups, steps, 0) {
                groups[0] = Some((start, end));
                return Some(Match { groups });
            }
        }
        None
    }

    #[inline]
    fn match_single_char_node(&self, node: &Node, ch: char) -> Option<bool> {
        match node {
            Node::Literal(c) => Some(chars_eq(ch, *c, self.case_insensitive)),
            Node::Any => Some(ch != '\n'),
            Node::Class(cc) => Some(cc.matches(ch, self.case_insensitive)),
            _ => None,
        }
    }

    fn exec_stack<'a>(
        &self,
        stack: &mut Vec<Step<'a>>,
        chars: &[char],
        pos: usize,
        groups: &mut [Option<(usize, usize)>],
        steps: &mut usize,
        depth: usize,
    ) -> Option<usize> {
        *steps += 1;
        if *steps > MAX_REGEX_STEPS || depth > MAX_REGEX_EXEC_DEPTH {
            return None;
        }
        let Some(top) = stack.pop() else {
            return Some(pos);
        };
        let base_len = stack.len();
        let res = match top {
            Step::CloseGroup { idx, start } => {
                let prev = groups[idx];
                groups[idx] = Some((start, pos));
                let r = self.exec_stack(stack, chars, pos, groups, steps, depth + 1);
                if r.is_none() {
                    groups[idx] = prev;
                }
                r
            }
            Step::Repeat {
                inner,
                min,
                max,
                greedy,
                count,
                prev_pos,
            } => {
                if prev_pos == Some(pos) && count > min {
                    None
                } else {
                    let can_stop = count >= min;
                    let can_more = max.is_none_or(|m| count < m);
                    let mut found = None;
                    if !greedy && can_stop {
                        found = self.exec_stack(stack, chars, pos, groups, steps, depth + 1);
                    }
                    if found.is_none() && can_more && *steps <= MAX_REGEX_STEPS {
                        stack.push(Step::Repeat {
                            inner,
                            min,
                            max,
                            greedy,
                            count: count + 1,
                            prev_pos: Some(pos),
                        });
                        stack.push(Step::Node(inner));
                        found = self.exec_stack(stack, chars, pos, groups, steps, depth + 1);
                        if found.is_none() {
                            stack.truncate(base_len);
                        }
                    }
                    if found.is_none() && greedy && can_stop && *steps <= MAX_REGEX_STEPS {
                        found = self.exec_stack(stack, chars, pos, groups, steps, depth + 1);
                    }
                    found
                }
            }
            Step::Node(node) => match node {
                Node::Empty => self.exec_stack(stack, chars, pos, groups, steps, depth + 1),
                Node::Literal(c) => {
                    if pos < chars.len() && chars_eq(chars[pos], *c, self.case_insensitive) {
                        self.exec_stack(stack, chars, pos + 1, groups, steps, depth + 1)
                    } else {
                        None
                    }
                }
                Node::Any => {
                    if pos < chars.len() && chars[pos] != '\n' {
                        self.exec_stack(stack, chars, pos + 1, groups, steps, depth + 1)
                    } else {
                        None
                    }
                }
                Node::Class(cc) => {
                    if pos < chars.len() && cc.matches(chars[pos], self.case_insensitive) {
                        self.exec_stack(stack, chars, pos + 1, groups, steps, depth + 1)
                    } else {
                        None
                    }
                }
                Node::AnchorStart => {
                    if pos == 0 {
                        self.exec_stack(stack, chars, pos, groups, steps, depth + 1)
                    } else {
                        None
                    }
                }
                Node::AnchorEnd => {
                    if pos == chars.len() {
                        self.exec_stack(stack, chars, pos, groups, steps, depth + 1)
                    } else {
                        None
                    }
                }
                Node::WordBoundary(is_boundary) => {
                    let left = pos > 0 && is_word_char(chars[pos - 1]);
                    let right = pos < chars.len() && is_word_char(chars[pos]);
                    if (left != right) == *is_boundary {
                        self.exec_stack(stack, chars, pos, groups, steps, depth + 1)
                    } else {
                        None
                    }
                }
                Node::Seq(sub) => {
                    for n in sub.iter().rev() {
                        stack.push(Step::Node(n));
                    }
                    self.exec_stack(stack, chars, pos, groups, steps, depth + 1)
                }
                Node::Alt(branches) => {
                    let mut found = None;
                    for branch in branches {
                        if *steps > MAX_REGEX_STEPS {
                            break;
                        }
                        stack.push(Step::Node(branch));
                        found = self.exec_stack(stack, chars, pos, groups, steps, depth + 1);
                        if found.is_some() {
                            break;
                        }
                        stack.truncate(base_len);
                    }
                    found
                }
                Node::Group { index, inner } => {
                    if let Some(idx) = *index {
                        stack.push(Step::CloseGroup { idx, start: pos });
                    }
                    stack.push(Step::Node(inner));
                    self.exec_stack(stack, chars, pos, groups, steps, depth + 1)
                }
                Node::Repeat {
                    inner,
                    min,
                    max,
                    greedy,
                } => {
                    if matches!(
                        inner.as_ref(),
                        Node::Literal(_) | Node::Any | Node::Class(_)
                    ) {
                        let max_rep = max.unwrap_or(usize::MAX).min(chars.len() - pos);
                        let mut matched = 0usize;
                        while matched < max_rep {
                            if self.match_single_char_node(inner, chars[pos + matched])
                                == Some(true)
                            {
                                matched += 1;
                            } else {
                                break;
                            }
                        }
                        if matched < *min {
                            None
                        } else if *greedy {
                            let mut found = None;
                            for n in (*min..=matched).rev() {
                                if *steps > MAX_REGEX_STEPS {
                                    break;
                                }
                                found = self.exec_stack(
                                    stack,
                                    chars,
                                    pos + n,
                                    groups,
                                    steps,
                                    depth + 1,
                                );
                                if found.is_some() {
                                    break;
                                }
                            }
                            found
                        } else {
                            let mut found = None;
                            for n in *min..=matched {
                                if *steps > MAX_REGEX_STEPS {
                                    break;
                                }
                                found = self.exec_stack(
                                    stack,
                                    chars,
                                    pos + n,
                                    groups,
                                    steps,
                                    depth + 1,
                                );
                                if found.is_some() {
                                    break;
                                }
                            }
                            found
                        }
                    } else {
                        stack.push(Step::Repeat {
                            inner,
                            min: *min,
                            max: *max,
                            greedy: *greedy,
                            count: 0,
                            prev_pos: None,
                        });
                        self.exec_stack(stack, chars, pos, groups, steps, depth + 1)
                    }
                }
            },
        };
        if res.is_none() {
            stack.truncate(base_len);
            stack.push(top);
        }
        res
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
    depth: usize,
}

impl<'a> RegexParser<'a> {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn parse_alt(&mut self) -> Result<Node, String> {
        if self.depth >= MAX_REGEX_PARSE_DEPTH {
            return Err("regex nesting depth limit exceeded".to_string());
        }
        self.depth += 1;
        let result = (|| {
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
        })();
        self.depth -= 1;
        result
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
        if let Some(c) = self.peek() {
            let bounds = match c {
                '*' => {
                    self.pos += 1;
                    Some((0, None))
                }
                '+' => {
                    self.pos += 1;
                    Some((1, None))
                }
                '?' => {
                    self.pos += 1;
                    Some((0, Some(1)))
                }
                '{' => self.try_parse_brace_quantifier()?,
                _ => None,
            };
            if let Some((min, max)) = bounds {
                let greedy = if self.peek() == Some('?') {
                    self.pos += 1;
                    false
                } else {
                    true
                };
                if matches!(self.peek(), Some('*' | '+' | '?')) {
                    return Err(format!(
                        "nested quantifier '{}' is not allowed",
                        self.peek().unwrap()
                    ));
                }
                node = Node::Repeat {
                    inner: Box::new(node),
                    min,
                    max,
                    greedy,
                };
            }
        }
        Ok(node)
    }

    fn try_parse_brace_quantifier(&mut self) -> Result<Option<(usize, Option<usize>)>, String> {
        let saved = self.pos;
        self.pos += 1; // '{'
        let Some(min) = self.parse_uint() else {
            self.pos = saved;
            return Ok(None);
        };
        let parsed = match self.peek() {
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
        };
        if let Some((lo, hi)) = parsed
            && (lo > MAX_REPEAT_BOUND || hi.is_some_and(|m| m > MAX_REPEAT_BOUND))
        {
            return Err("regex repetition count exceeds maximum limit".to_string());
        }
        Ok(parsed)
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
