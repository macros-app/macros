use std::collections::{HashMap, HashSet};

use crate::frontend::datum::{Datum, DatumKind, SyntaxSymbol};
use crate::frontend::{SchemeError, SchemeResult, SourceSpan};

use super::expander::MacroExpander;

#[derive(Debug, Clone)]
pub struct SyntaxRule {
    pub pattern: Datum,
    pub template: Datum,
}

#[derive(Debug, Clone)]
pub struct SyntaxRulesMacro {
    pub name: String,
    pub ellipsis: String,
    pub literals: HashSet<String>,
    pub rules: Vec<SyntaxRule>,
}

#[derive(Debug, Clone)]
enum PatternBinding {
    Single(Datum),
    Repeated(Vec<PatternBinding>),
}

impl MacroExpander {
    pub fn parse_syntax_definition(
        &self,
        items: &[Datum],
        span: &SourceSpan,
    ) -> SchemeResult<(SyntaxSymbol, SyntaxRulesMacro)> {
        if items.len() != 3 {
            return Err(SchemeError::macro_err(
                "define-syntax expects (define-syntax name (syntax-rules ...))",
                span.clone(),
            ));
        }
        let Some(name_sym) = items[1].symbol_value().cloned() else {
            return Err(SchemeError::macro_err(
                "define-syntax expects (define-syntax name (syntax-rules ...))",
                span.clone(),
            ));
        };
        let DatumKind::List(sr) = &items[2].kind else {
            return Err(SchemeError::macro_err(
                "Expected (syntax-rules ...) transformer",
                items[2].span.clone(),
            ));
        };
        if sr.len() < 2 || sr[0].symbol_name() != Some("syntax-rules") {
            return Err(SchemeError::macro_err(
                "Expected (syntax-rules ...) transformer",
                items[2].span.clone(),
            ));
        }

        let mut idx = 1usize;
        let mut ellipsis = "...".to_string();
        if let Some(custom) = sr[idx].symbol_name() {
            ellipsis = custom.to_string();
            idx += 1;
        }
        let Some(DatumKind::List(lit_datums)) = sr.get(idx).map(|d| &d.kind) else {
            return Err(SchemeError::macro_err(
                "syntax-rules expects a list of literals",
                items[2].span.clone(),
            ));
        };
        let literals: HashSet<String> = lit_datums
            .iter()
            .filter_map(|d| d.symbol_name().map(str::to_string))
            .collect();
        idx += 1;

        let mut rules = Vec::new();
        for rule_datum in &sr[idx..] {
            let DatumKind::List(pair) = &rule_datum.kind else {
                return Err(SchemeError::macro_err(
                    "Each syntax-rules clause must be (pattern template)",
                    rule_datum.span.clone(),
                ));
            };
            if pair.len() != 2 {
                return Err(SchemeError::macro_err(
                    "Each syntax-rules clause must be (pattern template)",
                    rule_datum.span.clone(),
                ));
            }
            rules.push(SyntaxRule {
                pattern: pair[0].clone(),
                template: pair[1].clone(),
            });
        }

        let mac_name = name_sym.name.clone();
        Ok((
            name_sym,
            SyntaxRulesMacro {
                name: mac_name,
                ellipsis,
                literals,
                rules,
            },
        ))
    }

    pub fn apply_macro(
        &mut self,
        mac: &SyntaxRulesMacro,
        call_site: &Datum,
    ) -> SchemeResult<Datum> {
        let mark = self.fresh_mark();
        let marked_input = call_site.applying_mark(mark);

        for rule in &mac.rules {
            let mut bindings = HashMap::new();
            if Self::match_syntax_pattern(
                &rule.pattern,
                &marked_input,
                &mac.ellipsis,
                &mac.literals,
                true,
                &mut bindings,
            ) {
                let substituted = Self::substitute_syntax_template(
                    &rule.template,
                    &mac.ellipsis,
                    &bindings,
                    &call_site.span,
                )?;
                return Ok(substituted.applying_mark(mark));
            }
        }

        Err(SchemeError::macro_err(
            format!(
                "No syntax-rules pattern matched invocation of '{}'",
                mac.name
            ),
            call_site.span.clone(),
        ))
    }

    fn match_syntax_pattern(
        pattern: &Datum,
        input: &Datum,
        ellipsis: &str,
        literals: &HashSet<String>,
        is_top_level: bool,
        bindings: &mut HashMap<String, PatternBinding>,
    ) -> bool {
        match &pattern.kind {
            DatumKind::Symbol(pat_sym) => {
                if pat_sym.name == "_" {
                    return true;
                }
                if literals.contains(&pat_sym.name) {
                    return input.symbol_name() == Some(pat_sym.name.as_str());
                }
                bindings.insert(pat_sym.name.clone(), PatternBinding::Single(input.clone()));
                true
            }
            DatumKind::Bool(b) => matches!(&input.kind, DatumKind::Bool(ib) if b == ib),
            DatumKind::Int(i) => matches!(&input.kind, DatumKind::Int(ii) if i == ii),
            DatumKind::BigInt(b) => matches!(&input.kind, DatumKind::BigInt(ib) if b == ib),
            DatumKind::Rational(n, d) => {
                matches!(&input.kind, DatumKind::Rational(rn, rd) if n == rn && d == rd)
            }
            DatumKind::Float(f) => {
                matches!(&input.kind, DatumKind::Float(fi) if f.to_bits() == fi.to_bits())
            }
            DatumKind::Char(c) => matches!(&input.kind, DatumKind::Char(ic) if c == ic),
            DatumKind::String(s) => matches!(&input.kind, DatumKind::String(ins) if s == ins),
            DatumKind::Keyword(k) => matches!(&input.kind, DatumKind::Keyword(ik) if k == ik),
            DatumKind::Bytevector(pb) => {
                matches!(&input.kind, DatumKind::Bytevector(ib) if pb == ib)
            }
            DatumKind::List(pat_items) => {
                let DatumKind::List(in_items) = &input.kind else {
                    return false;
                };
                Self::match_syntax_sequence(
                    pat_items,
                    in_items,
                    ellipsis,
                    literals,
                    is_top_level,
                    bindings,
                )
            }
            DatumKind::DottedList(pat_head, pat_tail) => {
                let (in_head, in_tail): (&[Datum], Option<&Datum>) = match &input.kind {
                    DatumKind::List(items) => (items.as_slice(), None),
                    DatumKind::DottedList(h, t) => (h.as_slice(), Some(t.as_ref())),
                    _ => return false,
                };
                let start_idx = if is_top_level { 1 } else { 0 };
                if in_head.len() < pat_head.len() {
                    return false;
                }
                for i in start_idx..pat_head.len() {
                    if !Self::match_syntax_pattern(
                        &pat_head[i],
                        &in_head[i],
                        ellipsis,
                        literals,
                        false,
                        bindings,
                    ) {
                        return false;
                    }
                }
                let remaining = &in_head[pat_head.len()..];
                let tail_input = if let Some(t) = in_tail {
                    if remaining.is_empty() {
                        t.clone()
                    } else {
                        Datum::new(
                            DatumKind::DottedList(remaining.to_vec(), Box::new(t.clone())),
                            input.span.clone(),
                        )
                    }
                } else {
                    Datum::list(remaining.to_vec(), input.span.clone())
                };
                Self::match_syntax_pattern(
                    pat_tail,
                    &tail_input,
                    ellipsis,
                    literals,
                    false,
                    bindings,
                )
            }
            DatumKind::Vector(pat_items) => {
                let DatumKind::Vector(in_items) = &input.kind else {
                    return false;
                };
                Self::match_syntax_sequence(
                    pat_items, in_items, ellipsis, literals, false, bindings,
                )
            }
        }
    }

    fn match_syntax_sequence(
        pat_items: &[Datum],
        in_items: &[Datum],
        ellipsis: &str,
        literals: &HashSet<String>,
        ignore_first: bool,
        bindings: &mut HashMap<String, PatternBinding>,
    ) -> bool {
        if let Some(ell_idx) = pat_items
            .iter()
            .position(|d| d.symbol_name() == Some(ellipsis))
            && ell_idx >= 1
        {
            let prefix = &pat_items[..(ell_idx - 1)];
            let repeated_pat = &pat_items[ell_idx - 1];
            let suffix = &pat_items[(ell_idx + 1)..];

            if in_items.len() < prefix.len() + suffix.len() {
                return false;
            }
            for i in 0..prefix.len() {
                if ignore_first && i == 0 {
                    continue;
                }
                if !Self::match_syntax_pattern(
                    &prefix[i],
                    &in_items[i],
                    ellipsis,
                    literals,
                    false,
                    bindings,
                ) {
                    return false;
                }
            }

            let suffix_start = in_items.len() - suffix.len();
            for i in 0..suffix.len() {
                if !Self::match_syntax_pattern(
                    &suffix[i],
                    &in_items[suffix_start + i],
                    ellipsis,
                    literals,
                    false,
                    bindings,
                ) {
                    return false;
                }
            }

            let middle = &in_items[prefix.len()..suffix_start];
            let pat_vars = Self::collect_syntax_pattern_vars(repeated_pat, ellipsis, literals);
            let mut collected: HashMap<String, Vec<PatternBinding>> =
                pat_vars.iter().map(|v| (v.clone(), Vec::new())).collect();

            for elem in middle {
                let mut sub_bindings = HashMap::new();
                if !Self::match_syntax_pattern(
                    repeated_pat,
                    elem,
                    ellipsis,
                    literals,
                    false,
                    &mut sub_bindings,
                ) {
                    return false;
                }
                for v in &pat_vars {
                    if let Some(bound) = sub_bindings.remove(v) {
                        collected.entry(v.clone()).or_default().push(bound);
                    }
                }
            }

            for (v, arr) in collected {
                bindings.insert(v, PatternBinding::Repeated(arr));
            }
            return true;
        }

        if pat_items.len() != in_items.len() {
            return false;
        }
        for i in 0..pat_items.len() {
            if ignore_first && i == 0 {
                continue;
            }
            if !Self::match_syntax_pattern(
                &pat_items[i],
                &in_items[i],
                ellipsis,
                literals,
                false,
                bindings,
            ) {
                return false;
            }
        }
        true
    }

    fn collect_syntax_pattern_vars(
        pat: &Datum,
        ellipsis: &str,
        literals: &HashSet<String>,
    ) -> HashSet<String> {
        fn walk(d: &Datum, ellipsis: &str, literals: &HashSet<String>, vars: &mut HashSet<String>) {
            match &d.kind {
                DatumKind::Symbol(s) => {
                    if s.name != "_" && s.name != ellipsis && !literals.contains(&s.name) {
                        vars.insert(s.name.clone());
                    }
                }
                DatumKind::List(items) | DatumKind::Vector(items) => {
                    for item in items {
                        walk(item, ellipsis, literals, vars);
                    }
                }
                DatumKind::DottedList(h, t) => {
                    for item in h {
                        walk(item, ellipsis, literals, vars);
                    }
                    walk(t, ellipsis, literals, vars);
                }
                _ => {}
            }
        }
        let mut vars = HashSet::new();
        walk(pat, ellipsis, literals, &mut vars);
        vars
    }

    fn substitute_syntax_template(
        template: &Datum,
        ellipsis: &str,
        bindings: &HashMap<String, PatternBinding>,
        span: &SourceSpan,
    ) -> SchemeResult<Datum> {
        match &template.kind {
            DatumKind::Symbol(sym) => {
                if let Some(bound) = bindings.get(&sym.name) {
                    match bound {
                        PatternBinding::Single(d) => Ok(d.clone()),
                        PatternBinding::Repeated(_) => Err(SchemeError::macro_err(
                            format!(
                                "Pattern variable '{}' requires ellipsis '{ellipsis}' in template",
                                sym.name
                            ),
                            span.clone(),
                        )),
                    }
                } else {
                    Ok(Datum::new(DatumKind::Symbol(sym.clone()), span.clone()))
                }
            }
            DatumKind::List(items) => {
                let out = Self::substitute_syntax_sequence(items, ellipsis, bindings, span)?;
                Ok(Datum::list(out, span.clone()))
            }
            DatumKind::DottedList(head, tail) => {
                let mut out_head =
                    Self::substitute_syntax_sequence(head, ellipsis, bindings, span)?;
                let out_tail = Self::substitute_syntax_template(tail, ellipsis, bindings, span)?;
                if let DatumKind::List(tail_list) = out_tail.kind {
                    out_head.extend(tail_list);
                    Ok(Datum::list(out_head, span.clone()))
                } else {
                    Ok(Datum::new(
                        DatumKind::DottedList(out_head, Box::new(out_tail)),
                        span.clone(),
                    ))
                }
            }
            DatumKind::Vector(items) => {
                let out = Self::substitute_syntax_sequence(items, ellipsis, bindings, span)?;
                Ok(Datum::new(DatumKind::Vector(out), span.clone()))
            }
            other => Ok(Datum::new(other.clone(), span.clone())),
        }
    }

    fn substitute_syntax_sequence(
        items: &[Datum],
        ellipsis: &str,
        bindings: &HashMap<String, PatternBinding>,
        span: &SourceSpan,
    ) -> SchemeResult<Vec<Datum>> {
        let mut result = Vec::new();
        let mut i = 0;
        while i < items.len() {
            if i + 1 < items.len() && items[i + 1].symbol_name() == Some(ellipsis) {
                let sub_template = &items[i];
                let referenced = Self::collect_syntax_template_vars(sub_template, bindings);
                let mut repeat_count: Option<usize> = None;
                for name in &referenced {
                    if let Some(PatternBinding::Repeated(arr)) = bindings.get(name) {
                        if let Some(existing) = repeat_count
                            && existing != arr.len()
                        {
                            return Err(SchemeError::macro_err(
                                "Mismatched ellipsis lengths in syntax-rules template",
                                span.clone(),
                            ));
                        }
                        repeat_count = Some(arr.len());
                    }
                }
                let Some(count) = repeat_count else {
                    return Err(SchemeError::macro_err(
                        format!(
                            "No repeated pattern variable found before '{ellipsis}' in template"
                        ),
                        span.clone(),
                    ));
                };
                for k in 0..count {
                    let mut step_bindings = bindings.clone();
                    for name in &referenced {
                        if let Some(PatternBinding::Repeated(arr)) = bindings.get(name) {
                            step_bindings.insert(name.clone(), arr[k].clone());
                        }
                    }
                    result.push(Self::substitute_syntax_template(
                        sub_template,
                        ellipsis,
                        &step_bindings,
                        span,
                    )?);
                }
                i += 2;
            } else {
                result.push(Self::substitute_syntax_template(
                    &items[i], ellipsis, bindings, span,
                )?);
                i += 1;
            }
        }
        Ok(result)
    }

    fn collect_syntax_template_vars(
        template: &Datum,
        bindings: &HashMap<String, PatternBinding>,
    ) -> HashSet<String> {
        fn walk(d: &Datum, bindings: &HashMap<String, PatternBinding>, vars: &mut HashSet<String>) {
            match &d.kind {
                DatumKind::Symbol(s) => {
                    if bindings.contains_key(&s.name) {
                        vars.insert(s.name.clone());
                    }
                }
                DatumKind::List(items) | DatumKind::Vector(items) => {
                    for item in items {
                        walk(item, bindings, vars);
                    }
                }
                DatumKind::DottedList(h, t) => {
                    for item in h {
                        walk(item, bindings, vars);
                    }
                    walk(t, bindings, vars);
                }
                _ => {}
            }
        }
        let mut vars = HashSet::new();
        walk(template, bindings, &mut vars);
        vars
    }
}
