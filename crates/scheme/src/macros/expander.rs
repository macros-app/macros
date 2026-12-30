use std::collections::{HashMap, HashSet};

use crate::frontend::datum::{Datum, DatumKind, SyntaxSymbol};
use crate::frontend::{SchemeError, SchemeResult, SourceSpan};

use super::syntax_rules::SyntaxRulesMacro;

const MAX_EXPAND_DEPTH: usize = 128;
const MAX_EXPAND_STEPS: usize = 25_000;

/// Core hygienic macro expander and form dispatcher.
pub struct MacroExpander {
    next_mark: u64,
    next_gensym: u64,
    pub top_level_macros: HashMap<String, SyntaxRulesMacro>,
    local_macro_scopes: Vec<HashMap<SyntaxSymbol, SyntaxRulesMacro>>,
    bound_local_scopes: Vec<HashSet<SyntaxSymbol>>,
    expand_depth: usize,
    expand_steps: usize,
}

impl Default for MacroExpander {
    fn default() -> Self {
        Self::new()
    }
}

impl MacroExpander {
    pub fn new() -> Self {
        Self {
            next_mark: 1,
            next_gensym: 1,
            top_level_macros: HashMap::new(),
            local_macro_scopes: Vec::new(),
            bound_local_scopes: Vec::new(),
            expand_depth: 0,
            expand_steps: 0,
        }
    }

    pub fn fresh_mark(&mut self) -> u64 {
        let m = self.next_mark;
        self.next_mark += 1;
        m
    }

    pub fn gensym(&mut self, prefix: &str) -> Datum {
        let id = self.next_gensym;
        self.next_gensym += 1;
        Datum::symbol(format!("__ms_{prefix}_{id}"), SourceSpan::synthetic())
    }

    fn is_locally_bound(&self, sym: &SyntaxSymbol) -> bool {
        self.bound_local_scopes
            .iter()
            .rev()
            .any(|scope| scope.contains(sym))
    }

    fn lookup_macro(&self, sym: &SyntaxSymbol) -> Option<SyntaxRulesMacro> {
        for scope in self.local_macro_scopes.iter().rev() {
            if let Some(m) = scope.get(sym) {
                return Some(m.clone());
            }
        }
        self.top_level_macros.get(&sym.name).cloned()
    }

    fn with_bound_locals<T>(
        &mut self,
        syms: Vec<SyntaxSymbol>,
        f: impl FnOnce(&mut Self) -> SchemeResult<T>,
    ) -> SchemeResult<T> {
        self.bound_local_scopes.push(syms.into_iter().collect());
        let res = f(self);
        self.bound_local_scopes.pop();
        res
    }

    fn with_local_macros<T>(
        &mut self,
        macros: HashMap<SyntaxSymbol, SyntaxRulesMacro>,
        f: impl FnOnce(&mut Self) -> SchemeResult<T>,
    ) -> SchemeResult<T> {
        self.local_macro_scopes.push(macros);
        let res = f(self);
        self.local_macro_scopes.pop();
        res
    }

    pub fn expand_all(&mut self, forms: &[Datum]) -> SchemeResult<Vec<Datum>> {
        self.local_macro_scopes.clear();
        self.bound_local_scopes.clear();
        self.expand_depth = 0;
        self.expand_steps = 0;
        forms.iter().map(|d| self.expand(d)).collect()
    }

    pub(super) fn charge_expand_steps(
        &mut self,
        steps: usize,
        span: &SourceSpan,
    ) -> SchemeResult<()> {
        self.expand_steps = self.expand_steps.saturating_add(steps);
        if self.expand_steps > MAX_EXPAND_STEPS {
            return Err(SchemeError::macro_err(
                "Maximum macro expansion steps exceeded (possible infinite macro recursion)",
                span.clone(),
            ));
        }
        Ok(())
    }

    pub(super) fn with_expand_depth<T>(
        &mut self,
        span: &SourceSpan,
        f: impl FnOnce(&mut Self) -> SchemeResult<T>,
    ) -> SchemeResult<T> {
        if self.expand_depth >= MAX_EXPAND_DEPTH {
            return Err(SchemeError::macro_err(
                "Maximum macro expansion nesting depth exceeded",
                span.clone(),
            ));
        }
        self.expand_depth += 1;
        let res = f(self);
        self.expand_depth -= 1;
        res
    }

    pub fn expand(&mut self, datum: &Datum) -> SchemeResult<Datum> {
        self.charge_expand_steps(1, &datum.span)?;
        self.with_expand_depth(&datum.span, |this| this.expand_inner(datum))
    }

    fn expand_inner(&mut self, datum: &Datum) -> SchemeResult<Datum> {
        let DatumKind::List(items) = &datum.kind else {
            return Ok(datum.clone());
        };
        let Some(head) = items.first() else {
            return Ok(datum.clone());
        };
        let Some(head_sym) = head.symbol_value() else {
            let expanded = items
                .iter()
                .map(|d| self.expand(d))
                .collect::<SchemeResult<Vec<_>>>()?;
            return Ok(Datum::list(expanded, datum.span.clone()));
        };

        if self.is_locally_bound(head_sym) {
            let expanded = items
                .iter()
                .map(|d| self.expand(d))
                .collect::<SchemeResult<Vec<_>>>()?;
            return Ok(Datum::list(expanded, datum.span.clone()));
        }

        if let Some(mac) = self.lookup_macro(head_sym) {
            let applied = self.apply_macro(&mac, datum)?;
            return self.expand(&applied);
        }

        self.expand_builtin(&head_sym.name, head, items, &datum.span)
    }

    fn expand_builtin(
        &mut self,
        name: &str,
        head: &Datum,
        items: &[Datum],
        span: &SourceSpan,
    ) -> SchemeResult<Datum> {
        match name {
            "quote" => self.expand_quote(head, items, span),
            "quasiquote" => {
                if items.len() != 2 {
                    return Err(SchemeError::macro_err(
                        "quasiquote expects exactly 1 argument",
                        span.clone(),
                    ));
                }
                let qq = self.expand_quasiquote(&items[1], 1, span)?;
                self.expand(&qq)
            }
            "define-syntax" => {
                let (sym, mac) = self.parse_syntax_definition(items, span)?;
                self.top_level_macros.insert(sym.name, mac);
                Ok(Datum::list(
                    vec![Datum::symbol("begin", span.clone())],
                    span.clone(),
                ))
            }
            "let-syntax" | "letrec-syntax" => self.expand_let_syntax(items, span),
            "if" => self.expand_if(head, items, span),
            "begin" => self.expand_begin(head, items, span),
            "set!" => self.expand_set(head, items, span),
            "define" => self.expand_define(items, span),
            "lambda" | "λ" => self.expand_lambda(items, span),
            "let" => self.expand_let(items, span),
            "let*" => self.expand_let_star(items, span),
            "letrec" | "letrec*" => self.expand_letrec(items, span),
            "let-values" => {
                let d = self.expand_let_values(&items[1..], false, span)?;
                self.expand(&d)
            }
            "let*-values" => {
                let d = self.expand_let_values(&items[1..], true, span)?;
                self.expand(&d)
            }
            "define-values" => {
                let d = self.expand_define_values(&items[1..], span)?;
                self.expand(&d)
            }
            "and" => {
                let d = self.expand_and(&items[1..], span);
                self.expand(&d)
            }
            "or" => {
                let d = self.expand_or(&items[1..], span);
                self.expand(&d)
            }
            "when" => self.expand_when(items, false, span),
            "unless" => self.expand_when(items, true, span),
            "cond" => {
                let d = self.expand_cond(&items[1..], span)?;
                self.expand(&d)
            }
            "case" => {
                let d = self.expand_case(&items[1..], span)?;
                self.expand(&d)
            }
            "do" => {
                let d = self.expand_do(&items[1..], span)?;
                self.expand(&d)
            }
            "delay" => self.expand_delay(items, span),
            "struct" => {
                let d = self.expand_struct(&items[1..], span)?;
                self.expand(&d)
            }
            "define-record-type" => {
                let d = self.expand_define_record_type(&items[1..], span)?;
                self.expand(&d)
            }
            "match" => {
                let d = self.expand_match(&items[1..], span)?;
                self.expand(&d)
            }
            "guard" => {
                let d = self.expand_guard(&items[1..], span)?;
                self.expand(&d)
            }
            "with-handler" => {
                let d = self.expand_with_handler(&items[1..], span)?;
                self.expand(&d)
            }
            "while" => {
                let d = self.expand_while(&items[1..], span)?;
                self.expand(&d)
            }
            "case-lambda" => {
                let d = self.expand_case_lambda(&items[1..], span)?;
                self.expand(&d)
            }
            "parameterize" => {
                let d = self.expand_parameterize(&items[1..], span)?;
                self.expand(&d)
            }
            "reset" => self.expand_reset(items, span),
            "shift" => self.expand_shift(items, span),
            "provide" | "require" => Ok(Datum::list(items.to_vec(), span.clone())),
            "define-library" => self.expand_define_library(&items[1..], span),
            _ => {
                let expanded = items
                    .iter()
                    .map(|d| self.expand(d))
                    .collect::<SchemeResult<Vec<_>>>()?;
                Ok(Datum::list(expanded, span.clone()))
            }
        }
    }

    fn expand_quote(
        &self,
        head: &Datum,
        items: &[Datum],
        span: &SourceSpan,
    ) -> SchemeResult<Datum> {
        if items.len() != 2 {
            return Err(SchemeError::macro_err(
                "quote expects exactly 1 argument",
                span.clone(),
            ));
        }
        Ok(Datum::list(
            vec![
                Datum::symbol("quote", head.span.clone()),
                items[1].stripped_of_marks(),
            ],
            span.clone(),
        ))
    }

    fn expand_if(
        &mut self,
        head: &Datum,
        items: &[Datum],
        span: &SourceSpan,
    ) -> SchemeResult<Datum> {
        if items.len() != 3 && items.len() != 4 {
            return Err(SchemeError::macro_err(
                "if expects 2 or 3 subexpressions",
                span.clone(),
            ));
        }
        let mut out = vec![Datum::symbol("if", head.span.clone())];
        for sub in &items[1..] {
            out.push(self.expand(sub)?);
        }
        Ok(Datum::list(out, span.clone()))
    }

    fn expand_begin(
        &mut self,
        head: &Datum,
        items: &[Datum],
        span: &SourceSpan,
    ) -> SchemeResult<Datum> {
        let mut out = vec![Datum::symbol("begin", head.span.clone())];
        for sub in &items[1..] {
            out.push(self.expand(sub)?);
        }
        Ok(Datum::list(out, span.clone()))
    }

    fn expand_set(
        &mut self,
        head: &Datum,
        items: &[Datum],
        span: &SourceSpan,
    ) -> SchemeResult<Datum> {
        if items.len() != 3 || items[1].symbol_value().is_none() {
            return Err(SchemeError::macro_err(
                "set! expects a variable name and expression",
                span.clone(),
            ));
        }
        let rhs = self.expand(&items[2])?;
        Ok(Datum::list(
            vec![
                Datum::symbol("set!", head.span.clone()),
                items[1].clone(),
                rhs,
            ],
            span.clone(),
        ))
    }

    fn expand_when(
        &mut self,
        items: &[Datum],
        negated: bool,
        span: &SourceSpan,
    ) -> SchemeResult<Datum> {
        if items.len() < 3 {
            return Err(SchemeError::macro_err(
                format!(
                    "{} expects a condition and body",
                    if negated { "unless" } else { "when" }
                ),
                span.clone(),
            ));
        }
        let cond = if negated {
            Datum::list(
                vec![Datum::symbol("not", span.clone()), items[1].clone()],
                span.clone(),
            )
        } else {
            items[1].clone()
        };
        let mut body_items = vec![Datum::symbol("begin", span.clone())];
        body_items.extend_from_slice(&items[2..]);
        let body = Datum::list(body_items, span.clone());
        let if_form = Datum::list(
            vec![Datum::symbol("if", span.clone()), cond, body],
            span.clone(),
        );
        self.expand(&if_form)
    }

    fn expand_delay(&mut self, items: &[Datum], span: &SourceSpan) -> SchemeResult<Datum> {
        if items.len() != 2 {
            return Err(SchemeError::macro_err(
                "delay expects 1 expression",
                span.clone(),
            ));
        }
        let thunk = Datum::list(
            vec![
                Datum::symbol("lambda", span.clone()),
                Datum::list(vec![], span.clone()),
                items[1].clone(),
            ],
            span.clone(),
        );
        let call = Datum::list(
            vec![Datum::symbol("%make-promise", span.clone()), thunk],
            span.clone(),
        );
        self.expand(&call)
    }

    fn expand_reset(&mut self, items: &[Datum], span: &SourceSpan) -> SchemeResult<Datum> {
        if items.len() < 2 {
            return Err(SchemeError::macro_err("reset expects a body", span.clone()));
        }
        let mut thunk_items = vec![
            Datum::symbol("lambda", span.clone()),
            Datum::list(vec![], span.clone()),
        ];
        thunk_items.extend_from_slice(&items[1..]);
        let thunk = Datum::list(thunk_items, span.clone());
        let call = Datum::list(
            vec![
                Datum::symbol("call-with-continuation-prompt", span.clone()),
                thunk,
                Datum::symbol("%default-prompt-tag", span.clone()),
            ],
            span.clone(),
        );
        self.expand(&call)
    }

    fn expand_shift(&mut self, items: &[Datum], span: &SourceSpan) -> SchemeResult<Datum> {
        if items.len() < 3 || items[1].symbol_value().is_none() {
            return Err(SchemeError::macro_err(
                "shift expects (shift k body ...)",
                span.clone(),
            ));
        }
        let mut handler_items = vec![
            Datum::symbol("lambda", span.clone()),
            Datum::list(vec![items[1].clone()], span.clone()),
        ];
        handler_items.extend_from_slice(&items[2..]);
        let handler = Datum::list(handler_items, span.clone());
        let call = Datum::list(
            vec![
                Datum::symbol("%shift-to-prompt", span.clone()),
                Datum::symbol("%default-prompt-tag", span.clone()),
                handler,
            ],
            span.clone(),
        );
        self.expand(&call)
    }

    fn split_define(&self, items: &[Datum], span: &SourceSpan) -> SchemeResult<(Datum, Datum)> {
        if items.len() < 3 {
            return Err(SchemeError::macro_err(
                "Malformed define form",
                span.clone(),
            ));
        }
        match &items[1].kind {
            DatumKind::Symbol(_) => {
                if items.len() != 3 {
                    return Err(SchemeError::macro_err(
                        "Variable define expects exactly 1 value expression",
                        span.clone(),
                    ));
                }
                Ok((items[1].clone(), items[2].clone()))
            }
            DatumKind::List(sig) => {
                let Some(fn_name) = sig.first() else {
                    return Err(SchemeError::macro_err(
                        "Malformed function define signature",
                        items[1].span.clone(),
                    ));
                };
                if fn_name.symbol_value().is_none() {
                    return Err(SchemeError::macro_err(
                        "Malformed function define signature",
                        items[1].span.clone(),
                    ));
                }
                let params = Datum::list(sig[1..].to_vec(), items[1].span.clone());
                let mut lam = vec![Datum::symbol("lambda", span.clone()), params];
                lam.extend_from_slice(&items[2..]);
                Ok((fn_name.clone(), Datum::list(lam, span.clone())))
            }
            DatumKind::DottedList(sig_head, rest_param) => {
                let Some(fn_name) = sig_head.first() else {
                    return Err(SchemeError::macro_err(
                        "Malformed variadic function define signature",
                        items[1].span.clone(),
                    ));
                };
                if fn_name.symbol_value().is_none() {
                    return Err(SchemeError::macro_err(
                        "Malformed variadic function define signature",
                        items[1].span.clone(),
                    ));
                }
                let fixed = &sig_head[1..];
                let params = if fixed.is_empty() {
                    (**rest_param).clone()
                } else {
                    Datum::new(
                        DatumKind::DottedList(fixed.to_vec(), rest_param.clone()),
                        items[1].span.clone(),
                    )
                };
                let mut lam = vec![Datum::symbol("lambda", span.clone()), params];
                lam.extend_from_slice(&items[2..]);
                Ok((fn_name.clone(), Datum::list(lam, span.clone())))
            }
            _ => Err(SchemeError::macro_err(
                "Invalid target in define",
                items[1].span.clone(),
            )),
        }
    }

    fn expand_define(&mut self, items: &[Datum], span: &SourceSpan) -> SchemeResult<Datum> {
        let (name, raw_rhs) = self.split_define(items, span)?;
        let rhs = self.expand(&raw_rhs)?;
        Ok(Datum::list(
            vec![Datum::symbol("define", items[0].span.clone()), name, rhs],
            span.clone(),
        ))
    }

    fn expand_lambda(&mut self, items: &[Datum], span: &SourceSpan) -> SchemeResult<Datum> {
        if items.len() < 3 {
            return Err(SchemeError::macro_err(
                "lambda expects formals and at least one body expression",
                span.clone(),
            ));
        }
        let formals = &items[1];
        let syms = Self::extract_formal_symbols(formals)?;
        let body = self.with_bound_locals(syms, |exp| exp.expand_body(&items[2..], span))?;
        let mut out = vec![
            Datum::symbol("lambda", items[0].span.clone()),
            formals.clone(),
        ];
        out.extend(body);
        Ok(Datum::list(out, span.clone()))
    }

    fn extract_formal_symbols(formals: &Datum) -> SchemeResult<Vec<SyntaxSymbol>> {
        match &formals.kind {
            DatumKind::Symbol(s) => Ok(vec![s.clone()]),
            DatumKind::List(items) => items
                .iter()
                .map(|item| {
                    item.symbol_value().cloned().ok_or_else(|| {
                        SchemeError::macro_err(
                            "Lambda parameter must be an identifier",
                            item.span.clone(),
                        )
                    })
                })
                .collect(),
            DatumKind::DottedList(head, tail) => {
                let mut syms = head
                    .iter()
                    .map(|item| {
                        item.symbol_value().cloned().ok_or_else(|| {
                            SchemeError::macro_err(
                                "Lambda parameter must be an identifier",
                                item.span.clone(),
                            )
                        })
                    })
                    .collect::<SchemeResult<Vec<_>>>()?;
                let tail_sym = tail.symbol_value().cloned().ok_or_else(|| {
                    SchemeError::macro_err(
                        "Rest parameter must be an identifier",
                        tail.span.clone(),
                    )
                })?;
                syms.push(tail_sym);
                Ok(syms)
            }
            _ => Err(SchemeError::macro_err(
                "Invalid lambda formal parameters",
                formals.span.clone(),
            )),
        }
    }

    fn expand_body(&mut self, raw_body: &[Datum], span: &SourceSpan) -> SchemeResult<Vec<Datum>> {
        let mut added_macros: HashMap<SyntaxSymbol, SyntaxRulesMacro> = HashMap::new();
        let mut defines: Vec<(Datum, Datum)> = Vec::new();
        let mut rest_exprs: Vec<Datum> = Vec::new();
        let mut in_defines = true;

        let mut queue: Vec<Datum> = raw_body.to_vec();
        let mut idx = 0;
        while idx < queue.len() {
            let form = queue[idx].clone();
            idx += 1;

            if in_defines
                && let DatumKind::List(ref list) = form.kind
                && let Some(head_sym) = list.first().and_then(Datum::symbol_value)
                && !self.is_locally_bound(head_sym)
            {
                if head_sym.name == "define-syntax" {
                    let (name, mac) = self.parse_syntax_definition(list, &form.span)?;
                    added_macros.insert(name, mac);
                    continue;
                }
                if head_sym.name == "define" {
                    defines.push(self.split_define(list, &form.span)?);
                    continue;
                }
                let maybe_mac = added_macros
                    .get(head_sym)
                    .cloned()
                    .or_else(|| self.lookup_macro(head_sym));
                if let Some(mac) = maybe_mac {
                    let expanded = self.apply_macro(&mac, &form)?;
                    queue.insert(idx, expanded);
                    continue;
                }
            }

            in_defines = false;
            rest_exprs.push(form);
        }

        let run_body = |exp: &mut Self| -> SchemeResult<Vec<Datum>> {
            if defines.is_empty() {
                return rest_exprs.iter().map(|d| exp.expand(d)).collect();
            }
            if rest_exprs.is_empty() {
                return Err(SchemeError::macro_err(
                    "Internal definitions must be followed by at least one expression",
                    span.clone(),
                ));
            }
            let syms: Vec<SyntaxSymbol> = defines
                .iter()
                .filter_map(|(n, _)| n.symbol_value().cloned())
                .collect();
            exp.with_bound_locals(syms, |exp| {
                let mut binding_list = Vec::with_capacity(defines.len());
                for (name, val) in &defines {
                    let ev = exp.expand(val)?;
                    binding_list.push(Datum::list(vec![name.clone(), ev], name.span.clone()));
                }
                let expanded_body = rest_exprs
                    .iter()
                    .map(|d| exp.expand(d))
                    .collect::<SchemeResult<Vec<_>>>()?;
                let mut letrec_items = vec![
                    Datum::symbol("letrec", span.clone()),
                    Datum::list(binding_list, span.clone()),
                ];
                letrec_items.extend(expanded_body);
                Ok(vec![Datum::list(letrec_items, span.clone())])
            })
        };

        if added_macros.is_empty() {
            run_body(self)
        } else {
            self.with_local_macros(added_macros, run_body)
        }
    }

    fn expand_let(&mut self, items: &[Datum], span: &SourceSpan) -> SchemeResult<Datum> {
        if items.len() < 3 {
            return Err(SchemeError::macro_err(
                "Malformed let expression",
                span.clone(),
            ));
        }

        // Named let: `(let loop ((x init) ...) body ...)`
        if let Some(loop_sym) = items[1].symbol_value() {
            if items.len() < 4 {
                return Err(SchemeError::macro_err("Malformed named let", span.clone()));
            }
            let DatumKind::List(bindings) = &items[2].kind else {
                return Err(SchemeError::macro_err("Malformed named let", span.clone()));
            };
            let mut params = Vec::with_capacity(bindings.len());
            let mut inits = Vec::with_capacity(bindings.len());
            for b in bindings {
                let DatumKind::List(pair) = &b.kind else {
                    return Err(SchemeError::macro_err(
                        "Malformed binding in named let",
                        b.span.clone(),
                    ));
                };
                if pair.len() != 2 || pair[0].symbol_value().is_none() {
                    return Err(SchemeError::macro_err(
                        "Malformed binding in named let",
                        b.span.clone(),
                    ));
                }
                params.push(pair[0].clone());
                inits.push(pair[1].clone());
            }
            let mut lam_items = vec![
                Datum::symbol("lambda", span.clone()),
                Datum::list(params, items[2].span.clone()),
            ];
            lam_items.extend_from_slice(&items[3..]);
            let loop_lambda = Datum::list(lam_items, span.clone());
            let mut call_items = vec![Datum::new(
                DatumKind::Symbol(loop_sym.clone()),
                items[1].span.clone(),
            )];
            call_items.extend(inits);
            let loop_call = Datum::list(call_items, span.clone());
            let letrec_form = Datum::list(
                vec![
                    Datum::symbol("letrec", span.clone()),
                    Datum::list(
                        vec![Datum::list(
                            vec![items[1].clone(), loop_lambda],
                            span.clone(),
                        )],
                        span.clone(),
                    ),
                    loop_call,
                ],
                span.clone(),
            );
            return self.expand(&letrec_form);
        }

        let DatumKind::List(bindings) = &items[1].kind else {
            return Err(SchemeError::macro_err(
                "let bindings must be a list",
                items[1].span.clone(),
            ));
        };

        let mut syms = Vec::with_capacity(bindings.len());
        let mut expanded_bindings = Vec::with_capacity(bindings.len());
        for b in bindings {
            let DatumKind::List(pair) = &b.kind else {
                return Err(SchemeError::macro_err(
                    "Each let binding must be (name expr)",
                    b.span.clone(),
                ));
            };
            if pair.len() != 2 {
                return Err(SchemeError::macro_err(
                    "Each let binding must be (name expr)",
                    b.span.clone(),
                ));
            }
            let Some(name_sym) = pair[0].symbol_value() else {
                return Err(SchemeError::macro_err(
                    "Each let binding must be (name expr)",
                    b.span.clone(),
                ));
            };
            let ev = self.expand(&pair[1])?;
            expanded_bindings.push(Datum::list(vec![pair[0].clone(), ev], b.span.clone()));
            syms.push(name_sym.clone());
        }

        let body = self.with_bound_locals(syms, |exp| exp.expand_body(&items[2..], span))?;
        let mut out = vec![
            Datum::symbol("let", items[0].span.clone()),
            Datum::list(expanded_bindings, items[1].span.clone()),
        ];
        out.extend(body);
        Ok(Datum::list(out, span.clone()))
    }

    fn expand_let_star(&mut self, items: &[Datum], span: &SourceSpan) -> SchemeResult<Datum> {
        if items.len() < 3 {
            return Err(SchemeError::macro_err(
                "Malformed let* expression",
                span.clone(),
            ));
        }
        let DatumKind::List(bindings) = &items[1].kind else {
            return Err(SchemeError::macro_err(
                "Malformed let* expression",
                span.clone(),
            ));
        };
        let body = &items[2..];
        if bindings.is_empty() {
            let mut let_items = vec![
                Datum::symbol("let", span.clone()),
                Datum::list(vec![], span.clone()),
            ];
            let_items.extend_from_slice(body);
            let form = Datum::list(let_items, span.clone());
            return self.expand(&form);
        }
        let mut inner_items = vec![
            Datum::symbol("let", span.clone()),
            Datum::list(vec![bindings.last().unwrap().clone()], span.clone()),
        ];
        inner_items.extend_from_slice(body);
        let mut current = Datum::list(inner_items, span.clone());
        for binding in bindings[..bindings.len() - 1].iter().rev() {
            current = Datum::list(
                vec![
                    Datum::symbol("let", span.clone()),
                    Datum::list(vec![binding.clone()], span.clone()),
                    current,
                ],
                span.clone(),
            );
        }
        self.expand(&current)
    }

    fn expand_letrec(&mut self, items: &[Datum], span: &SourceSpan) -> SchemeResult<Datum> {
        if items.len() < 3 {
            return Err(SchemeError::macro_err(
                "Malformed letrec expression",
                span.clone(),
            ));
        }
        let DatumKind::List(bindings) = &items[1].kind else {
            return Err(SchemeError::macro_err(
                "Malformed letrec expression",
                span.clone(),
            ));
        };
        let mut syms = Vec::with_capacity(bindings.len());
        let mut parsed = Vec::with_capacity(bindings.len());
        for b in bindings {
            let DatumKind::List(pair) = &b.kind else {
                return Err(SchemeError::macro_err(
                    "Each letrec binding must be (name expr)",
                    b.span.clone(),
                ));
            };
            if pair.len() != 2 {
                return Err(SchemeError::macro_err(
                    "Each letrec binding must be (name expr)",
                    b.span.clone(),
                ));
            }
            let Some(name_sym) = pair[0].symbol_value() else {
                return Err(SchemeError::macro_err(
                    "Each letrec binding must be (name expr)",
                    b.span.clone(),
                ));
            };
            syms.push(name_sym.clone());
            parsed.push((pair[0].clone(), pair[1].clone(), b.span.clone()));
        }

        self.with_bound_locals(syms, |exp| {
            let mut expanded_bindings = Vec::with_capacity(parsed.len());
            for (name, init_expr, b_span) in &parsed {
                let ev = exp.expand(init_expr)?;
                expanded_bindings.push(Datum::list(vec![name.clone(), ev], b_span.clone()));
            }
            let body = exp.expand_body(&items[2..], span)?;
            let mut out = vec![
                Datum::symbol("letrec", items[0].span.clone()),
                Datum::list(expanded_bindings, items[1].span.clone()),
            ];
            out.extend(body);
            Ok(Datum::list(out, span.clone()))
        })
    }

    fn expand_let_syntax(&mut self, items: &[Datum], span: &SourceSpan) -> SchemeResult<Datum> {
        if items.len() < 3 {
            return Err(SchemeError::macro_err("Malformed let-syntax", span.clone()));
        }
        let DatumKind::List(bindings) = &items[1].kind else {
            return Err(SchemeError::macro_err("Malformed let-syntax", span.clone()));
        };
        let mut added = HashMap::new();
        for b in bindings {
            let DatumKind::List(pair) = &b.kind else {
                return Err(SchemeError::macro_err(
                    "Malformed macro binding in let-syntax",
                    b.span.clone(),
                ));
            };
            if pair.len() != 2 {
                return Err(SchemeError::macro_err(
                    "Malformed macro binding in let-syntax",
                    b.span.clone(),
                ));
            }
            let synthetic = vec![
                Datum::symbol("define-syntax", b.span.clone()),
                pair[0].clone(),
                pair[1].clone(),
            ];
            let (sym, mac) = self.parse_syntax_definition(&synthetic, &b.span)?;
            added.insert(sym, mac);
        }
        let body = self.with_local_macros(added, |exp| exp.expand_body(&items[2..], span))?;
        if body.len() == 1 {
            Ok(body.into_iter().next().unwrap())
        } else {
            let mut out = vec![Datum::symbol("begin", span.clone())];
            out.extend(body);
            Ok(Datum::list(out, span.clone()))
        }
    }

    fn expand_define_library(&mut self, args: &[Datum], span: &SourceSpan) -> SchemeResult<Datum> {
        if args.is_empty() {
            return Err(SchemeError::macro_err(
                "Malformed define-library",
                span.clone(),
            ));
        }
        let lib_name = &args[0];
        let mut exports = Vec::new();
        let mut imports = Vec::new();
        let mut body_forms = Vec::new();

        for decl in &args[1..] {
            let DatumKind::List(parts) = &decl.kind else {
                return Err(SchemeError::macro_err(
                    "Malformed library declaration",
                    decl.span.clone(),
                ));
            };
            let Some(kind) = parts.first().and_then(Datum::symbol_name) else {
                return Err(SchemeError::macro_err(
                    "Malformed library declaration",
                    decl.span.clone(),
                ));
            };
            match kind {
                "export" => exports.extend_from_slice(&parts[1..]),
                "import" => imports.extend_from_slice(&parts[1..]),
                "begin" => body_forms.extend_from_slice(&parts[1..]),
                _ => {
                    return Err(SchemeError::macro_err(
                        format!("Unsupported library declaration '{kind}'"),
                        decl.span.clone(),
                    ));
                }
            }
        }

        let export_pairs: Vec<Datum> = exports
            .iter()
            .map(|exp| {
                Datum::list(
                    vec![
                        Datum::symbol("cons", exp.span.clone()),
                        Datum::list(
                            vec![Datum::symbol("quote", exp.span.clone()), exp.clone()],
                            exp.span.clone(),
                        ),
                        exp.clone(),
                    ],
                    exp.span.clone(),
                )
            })
            .collect();
        let mut list_items = vec![Datum::symbol("list", span.clone())];
        list_items.extend(export_pairs);
        let export_list_expr = Datum::list(list_items, span.clone());

        let mut thunk_items = vec![
            Datum::symbol("lambda", span.clone()),
            Datum::list(vec![], span.clone()),
        ];
        thunk_items.extend(body_forms);
        thunk_items.push(export_list_expr);
        let raw_thunk = Datum::list(thunk_items, span.clone());
        let expanded_thunk = self.expand(&raw_thunk)?;

        let quoted_name = Datum::list(
            vec![Datum::symbol("quote", span.clone()), lib_name.clone()],
            span.clone(),
        );
        let quoted_imports = Datum::list(
            vec![
                Datum::symbol("quote", span.clone()),
                Datum::list(imports, span.clone()),
            ],
            span.clone(),
        );

        Ok(Datum::list(
            vec![
                Datum::symbol("%register-library", span.clone()),
                quoted_name,
                quoted_imports,
                expanded_thunk,
            ],
            span.clone(),
        ))
    }
}
