use std::cmp::Ordering;

use crate::frontend::{SchemeError, SchemeResult};
use crate::value::heap_objects::*;
use crate::value::{BigInt, Rational, Value};

use super::vm::VM;

impl VM {
    // --- Exact Numeric Tower Operations ---

    fn check_exact_bit_limit(&self, bits: usize, op: &str) -> SchemeResult<()> {
        if bits > BigInt::MAX_EXACT_BITS {
            return Err(self.runtime_error(format!(
                "{op}: exact integer result exceeds maximum supported bit length ({} bits)",
                BigInt::MAX_EXACT_BITS
            )));
        }
        Ok(())
    }

    pub fn numeric_add(&mut self, a: Value, b: Value) -> SchemeResult<Value> {
        if let (Some(ia), Some(ib)) = (a.as_fixnum(), b.as_fixnum())
            && let Some(sum) = ia.checked_add(ib)
            && let Some(fix) = Value::from_fixnum(sum)
        {
            return Ok(fix);
        }
        if a.is_float() || b.is_float() {
            let da = self.expect_double(a, "+")?;
            let db = self.expect_double(b, "+")?;
            return Ok(Value::from_float(da + db));
        }
        if a.is_exact_integer() && b.is_exact_integer() {
            let ba = self.expect_bigint(a, "+")?;
            let bb = self.expect_bigint(b, "+")?;
            let est_bits = ba.bit_length().max(bb.bit_length()).saturating_add(1);
            self.check_exact_bit_limit(est_bits, "+")?;
            return self.alloc_bigint(&ba + &bb);
        }
        let ra = self.expect_rational(a, "+")?;
        let rb = self.expect_rational(b, "+")?;
        let num_bits = ra
            .numerator
            .bit_length()
            .saturating_add(rb.denominator.bit_length())
            .max(
                rb.numerator
                    .bit_length()
                    .saturating_add(ra.denominator.bit_length()),
            )
            .saturating_add(1);
        let den_bits = ra
            .denominator
            .bit_length()
            .saturating_add(rb.denominator.bit_length());
        self.check_exact_bit_limit(num_bits.max(den_bits), "+")?;
        self.alloc_rational(&ra + &rb)
    }

    pub fn numeric_sub(&mut self, a: Value, b: Value) -> SchemeResult<Value> {
        if let (Some(ia), Some(ib)) = (a.as_fixnum(), b.as_fixnum())
            && let Some(diff) = ia.checked_sub(ib)
            && let Some(fix) = Value::from_fixnum(diff)
        {
            return Ok(fix);
        }
        if a.is_float() || b.is_float() {
            let da = self.expect_double(a, "-")?;
            let db = self.expect_double(b, "-")?;
            return Ok(Value::from_float(da - db));
        }
        if a.is_exact_integer() && b.is_exact_integer() {
            let ba = self.expect_bigint(a, "-")?;
            let bb = self.expect_bigint(b, "-")?;
            let est_bits = ba.bit_length().max(bb.bit_length()).saturating_add(1);
            self.check_exact_bit_limit(est_bits, "-")?;
            return self.alloc_bigint(&ba - &bb);
        }
        let ra = self.expect_rational(a, "-")?;
        let rb = self.expect_rational(b, "-")?;
        let num_bits = ra
            .numerator
            .bit_length()
            .saturating_add(rb.denominator.bit_length())
            .max(
                rb.numerator
                    .bit_length()
                    .saturating_add(ra.denominator.bit_length()),
            )
            .saturating_add(1);
        let den_bits = ra
            .denominator
            .bit_length()
            .saturating_add(rb.denominator.bit_length());
        self.check_exact_bit_limit(num_bits.max(den_bits), "-")?;
        self.alloc_rational(&ra - &rb)
    }

    pub fn numeric_mul(&mut self, a: Value, b: Value) -> SchemeResult<Value> {
        if let (Some(ia), Some(ib)) = (a.as_fixnum(), b.as_fixnum())
            && let Some(prod) = ia.checked_mul(ib)
            && let Some(fix) = Value::from_fixnum(prod)
        {
            return Ok(fix);
        }
        if a.is_float() || b.is_float() {
            let da = self.expect_double(a, "*")?;
            let db = self.expect_double(b, "*")?;
            return Ok(Value::from_float(da * db));
        }
        if a.is_exact_integer() && b.is_exact_integer() {
            let ba = self.expect_bigint(a, "*")?;
            let bb = self.expect_bigint(b, "*")?;
            if !ba.is_zero() && !bb.is_zero() {
                self.check_exact_bit_limit(ba.bit_length().saturating_add(bb.bit_length()), "*")?;
            }
            return self.alloc_bigint(&ba * &bb);
        }
        let ra = self.expect_rational(a, "*")?;
        let rb = self.expect_rational(b, "*")?;
        if !ra.is_zero() && !rb.is_zero() {
            let num_bits = ra
                .numerator
                .bit_length()
                .saturating_add(rb.numerator.bit_length());
            let den_bits = ra
                .denominator
                .bit_length()
                .saturating_add(rb.denominator.bit_length());
            self.check_exact_bit_limit(num_bits.max(den_bits), "*")?;
        }
        self.alloc_rational(&ra * &rb)
    }

    pub fn numeric_div(&mut self, a: Value, b: Value) -> SchemeResult<Value> {
        if a.is_float() || b.is_float() {
            let da = self.expect_double(a, "/")?;
            let db = self.expect_double(b, "/")?;
            return Ok(Value::from_float(da / db));
        }
        let ra = self.expect_rational(a, "/")?;
        let rb = self.expect_rational(b, "/")?;
        if rb.is_zero() {
            return Err(self.runtime_error("Division by zero"));
        }
        if !ra.is_zero() {
            let num_bits = ra
                .numerator
                .bit_length()
                .saturating_add(rb.denominator.bit_length());
            let den_bits = ra
                .denominator
                .bit_length()
                .saturating_add(rb.numerator.bit_length());
            self.check_exact_bit_limit(num_bits.max(den_bits), "/")?;
        }
        self.alloc_rational(&ra / &rb)
    }

    pub fn numeric_compare(&self, a: Value, b: Value) -> SchemeResult<Option<Ordering>> {
        if let (Some(ia), Some(ib)) = (a.as_fixnum(), b.as_fixnum()) {
            return Ok(Some(ia.cmp(&ib)));
        }
        if let (Some(fa), Some(fb)) = (a.as_float(), b.as_float()) {
            return Ok(fa.partial_cmp(&fb));
        }
        if !a.is_number() {
            return Err(SchemeError::type_err(
                "number",
                self.type_name(a),
                Some("comparison"),
                self.current_span(),
            ));
        }
        if !b.is_number() {
            return Err(SchemeError::type_err(
                "number",
                self.type_name(b),
                Some("comparison"),
                self.current_span(),
            ));
        }
        if a.is_exact() && b.is_exact() {
            let ra = self.heap.rational_value(a).unwrap();
            let rb = self.heap.rational_value(b).unwrap();
            return Ok(Some(ra.cmp(&rb)));
        }
        let da = self.heap.double_value(a).unwrap();
        let db = self.heap.double_value(b).unwrap();
        if da.is_nan() || db.is_nan() {
            return Ok(None);
        }
        if a.is_exact() && db.is_finite() {
            let ra = self.heap.rational_value(a).unwrap();
            if let Some((n, d)) = BigInt::exact_fraction(db) {
                return Ok(Some(ra.cmp(&Rational::new(n, d))));
            }
        }
        if b.is_exact() && da.is_finite() {
            let rb = self.heap.rational_value(b).unwrap();
            if let Some((n, d)) = BigInt::exact_fraction(da) {
                return Ok(Some(Rational::new(n, d).cmp(&rb)));
            }
        }
        Ok(da.partial_cmp(&db))
    }

    pub fn numeric_equal(&self, a: Value, b: Value) -> SchemeResult<bool> {
        Ok(self.numeric_compare(a, b)? == Some(Ordering::Equal))
    }

    pub fn numeric_lt(&self, a: Value, b: Value) -> SchemeResult<bool> {
        Ok(self.numeric_compare(a, b)? == Some(Ordering::Less))
    }

    pub fn numeric_le(&self, a: Value, b: Value) -> SchemeResult<bool> {
        Ok(matches!(
            self.numeric_compare(a, b)?,
            Some(Ordering::Less | Ordering::Equal)
        ))
    }

    pub fn numeric_gt(&self, a: Value, b: Value) -> SchemeResult<bool> {
        Ok(self.numeric_compare(a, b)? == Some(Ordering::Greater))
    }

    pub fn numeric_ge(&self, a: Value, b: Value) -> SchemeResult<bool> {
        Ok(matches!(
            self.numeric_compare(a, b)?,
            Some(Ordering::Greater | Ordering::Equal)
        ))
    }

    // --- Equivalence (`eqv?`, `equal?`) ---

    pub fn eqv(&self, a: Value, b: Value) -> bool {
        if a.raw_bits == b.raw_bits {
            return true;
        }
        if a.is_fixnum() && b.is_fixnum() {
            return false;
        }
        if a.is_exact() && b.is_exact() {
            return self.heap.rational_value(a) == self.heap.rational_value(b);
        }
        if let (Some(fa), Some(fb)) = (a.as_float(), b.as_float()) {
            return fa == fb && fa.is_sign_positive() == fb.is_sign_positive();
        }
        false
    }

    pub fn equal(&self, a: Value, b: Value) -> bool {
        use std::collections::HashSet;

        let mut worklist = vec![(a, b)];
        let mut visited: Option<HashSet<(u64, u64)>> = None;
        let mut steps: usize = 0;

        while let Some((lhs, rhs)) = worklist.pop() {
            if lhs.raw_bits == rhs.raw_bits || self.eqv(lhs, rhs) {
                continue;
            }
            if let (Some(sa), Some(sb)) = (self.heap.as_string(lhs), self.heap.as_string(rhs)) {
                if sa != sb {
                    return false;
                }
                continue;
            }
            if let (Some(ba), Some(bb)) =
                (self.heap.as_bytevector(lhs), self.heap.as_bytevector(rhs))
            {
                if ba != bb {
                    return false;
                }
                continue;
            }
            if lhs.is_pair() && rhs.is_pair() {
                // Walk the cdr spine iteratively so arbitrarily long lists use
                // O(1) worklist space, and track visited pair pointers once a
                // small fast-path threshold is crossed so cyclic lists terminate
                // with R7RS coinductive equality.
                let mut ca = lhs;
                let mut cb = rhs;
                while ca.is_pair() && cb.is_pair() {
                    if ca.raw_bits == cb.raw_bits {
                        break;
                    }
                    steps += 1;
                    if steps > 64 {
                        let set = visited.get_or_insert_with(HashSet::new);
                        if !set.insert((ca.raw_bits, cb.raw_bits)) {
                            break;
                        }
                    }
                    let car_a = self.heap.pair_car(ca);
                    let car_b = self.heap.pair_car(cb);
                    if car_a.raw_bits != car_b.raw_bits {
                        worklist.push((car_a, car_b));
                    }
                    ca = self.heap.pair_cdr(ca);
                    cb = self.heap.pair_cdr(cb);
                }
                if ca.raw_bits != cb.raw_bits && !(ca.is_pair() && cb.is_pair()) {
                    worklist.push((ca, cb));
                }
                continue;
            }
            if let (Some(va), Some(vb)) = (self.heap.as_vector(lhs), self.heap.as_vector(rhs)) {
                if va.len() != vb.len() {
                    return false;
                }
                steps += 1;
                if steps > 64
                    && !visited
                        .get_or_insert_with(HashSet::new)
                        .insert((lhs.raw_bits, rhs.raw_bits))
                {
                    continue;
                }
                for (&x, &y) in va.iter().zip(vb.iter()) {
                    if x.raw_bits != y.raw_bits {
                        worklist.push((x, y));
                    }
                }
                continue;
            }
            if let (Some(ha), Some(hb)) = (self.heap.as_hash_map(lhs), self.heap.as_hash_map(rhs)) {
                if ha.entries.len() != hb.entries.len() {
                    return false;
                }
                steps += 1;
                if steps > 64
                    && !visited
                        .get_or_insert_with(HashSet::new)
                        .insert((lhs.raw_bits, rhs.raw_bits))
                {
                    continue;
                }
                for (k, (_, va)) in &ha.entries {
                    let Some((_, vb)) = hb.entries.get(k) else {
                        return false;
                    };
                    if va.raw_bits != vb.raw_bits {
                        worklist.push((*va, *vb));
                    }
                }
                continue;
            }
            if let (Some(ia), Some(ib)) = (
                self.heap.as_struct_instance(lhs),
                self.heap.as_struct_instance(rhs),
            ) {
                if ia.type_id != ib.type_id || ia.fields.len() != ib.fields.len() {
                    return false;
                }
                let is_transparent = self
                    .heap
                    .as_struct_type(ia.struct_type)
                    .is_some_and(|st| st.is_transparent);
                if !is_transparent {
                    return false;
                }
                steps += 1;
                if steps > 64
                    && !visited
                        .get_or_insert_with(HashSet::new)
                        .insert((lhs.raw_bits, rhs.raw_bits))
                {
                    continue;
                }
                for (&x, &y) in ia.fields.iter().zip(ib.fields.iter()) {
                    if x.raw_bits != y.raw_bits {
                        worklist.push((x, y));
                    }
                }
                continue;
            }
            return false;
        }
        true
    }

    // --- Type Inspection & Formatting ---

    pub fn type_name(&self, v: Value) -> &'static str {
        if v.is_nil() {
            return "null";
        }
        if v.is_void() {
            return "void";
        }
        if v.is_bool() {
            return "boolean";
        }
        if v.is_eof() {
            return "eof-object";
        }
        if v.is_undefined() {
            return "undefined";
        }
        if v.is_fixnum() || v.is_boxed_int() || v.is_big_int() {
            return "integer";
        }
        if v.is_rational_object() {
            return "rational";
        }
        if v.is_float() {
            return "float";
        }
        if v.is_char() {
            return "char";
        }
        if v.is_symbol() {
            return "symbol";
        }
        if v.is_pair() {
            return "pair";
        }
        if v.is_box() {
            return "box";
        }
        match self.heap.get(v) {
            Some(HeapObject::String(_)) => "string",
            Some(HeapObject::Vector(_)) => "vector",
            Some(HeapObject::Bytevector(_)) => "bytevector",
            Some(HeapObject::HashMap(_)) => "hash-map",
            Some(HeapObject::Closure(_))
            | Some(HeapObject::NativeFunction(_))
            | Some(HeapObject::Continuation(_))
            | Some(HeapObject::Parameter(_)) => "procedure",
            Some(HeapObject::StructType(_)) => "struct-type",
            Some(HeapObject::StructInstance(_)) => "struct",
            Some(HeapObject::Port(_)) => "port",
            Some(HeapObject::CustomObject(c)) => c.type_name(),
            Some(HeapObject::PromptTag(_)) => "prompt-tag",
            Some(HeapObject::Module(_)) => "module",
            Some(HeapObject::Promise(_)) => "promise",
            Some(HeapObject::MultiValues(_)) => "values",
            _ => "object",
        }
    }

    pub fn format_value(&self, value: Value, readable: bool) -> String {
        self.format_value_depth(value, readable, 0)
    }

    fn format_value_depth(&self, value: Value, readable: bool, depth: usize) -> String {
        if depth > 64 {
            return "...".to_string();
        }
        if value.is_nil() {
            return "()".to_string();
        }
        if value.is_void() {
            return "#<void>".to_string();
        }
        if value.is_eof() {
            return "#<eof>".to_string();
        }
        if value.is_undefined() {
            return "#<undefined>".to_string();
        }
        if let Some(b) = value.as_bool() {
            return if b { "#t" } else { "#f" }.to_string();
        }
        if let Some(n) = value.as_fixnum() {
            return n.to_string();
        }
        if let Some(f) = value.as_float() {
            if f.is_nan() {
                return "+nan.0".to_string();
            }
            if f.is_infinite() {
                return if f.is_sign_positive() {
                    "+inf.0"
                } else {
                    "-inf.0"
                }
                .to_string();
            }
            let s = f.to_string();
            return if !s.contains('.') && !s.contains('e') && !s.contains('E') {
                format!("{s}.0")
            } else {
                s
            };
        }
        if let Some(c) = value.as_char() {
            if !readable {
                return c.to_string();
            }
            return match c {
                ' ' => "#\\space".to_string(),
                '\n' => "#\\newline".to_string(),
                '\t' => "#\\tab".to_string(),
                '\r' => "#\\return".to_string(),
                '\0' => "#\\null".to_string(),
                _ => format!("#\\{c}"),
            };
        }
        if let Some(id) = value.as_symbol_id() {
            let name = self.interner.name(id);
            if !readable || !symbol_needs_vertical_bars(name) {
                return name.to_string();
            }
            let mut out = String::with_capacity(name.len() + 2);
            out.push('|');
            for ch in name.chars() {
                match ch {
                    '|' => out.push_str("\\|"),
                    '\\' => out.push_str("\\\\"),
                    '\n' => out.push_str("\\n"),
                    '\r' => out.push_str("\\r"),
                    '\t' => out.push_str("\\t"),
                    '\x07' => out.push_str("\\a"),
                    '\x08' => out.push_str("\\b"),
                    c if c.is_control() => {
                        let _ = std::fmt::Write::write_fmt(
                            &mut out,
                            format_args!("\\x{:x};", c as u32),
                        );
                    }
                    c => out.push(c),
                }
            }
            out.push('|');
            return out;
        }
        if value.is_pair() {
            let mut out = String::from("(");
            let mut cur = value;
            let mut first = true;
            let mut count = 0usize;
            while cur.is_pair() && count < 10_000 {
                if !first {
                    out.push(' ');
                }
                first = false;
                out.push_str(&self.format_value_depth(
                    self.heap.pair_car(cur),
                    readable,
                    depth + 1,
                ));
                cur = self.heap.pair_cdr(cur);
                count += 1;
            }
            if !cur.is_nil() {
                out.push_str(" . ");
                out.push_str(&self.format_value_depth(cur, readable, depth + 1));
            }
            out.push(')');
            return out;
        }
        if value.is_box() {
            return format!(
                "#&{}",
                self.format_value_depth(self.heap.box_value(value), readable, depth + 1)
            );
        }
        match self.heap.get(value) {
            Some(HeapObject::BoxedInt(n)) => n.to_string(),
            Some(HeapObject::BigInt(b)) => b.to_string(),
            Some(HeapObject::Rational(r)) => r.to_string(),
            Some(HeapObject::String(s)) => {
                if !readable {
                    return s.clone();
                }
                let mut out = String::with_capacity(s.len() + 2);
                out.push('"');
                for ch in s.chars() {
                    match ch {
                        '"' => out.push_str("\\\""),
                        '\\' => out.push_str("\\\\"),
                        '\n' => out.push_str("\\n"),
                        '\r' => out.push_str("\\r"),
                        '\t' => out.push_str("\\t"),
                        _ => out.push(ch),
                    }
                }
                out.push('"');
                out
            }
            Some(HeapObject::Vector(elems)) => {
                let parts: Vec<String> = elems
                    .iter()
                    .map(|&e| self.format_value_depth(e, readable, depth + 1))
                    .collect();
                format!("#({})", parts.join(" "))
            }
            Some(HeapObject::Bytevector(bytes)) => {
                let parts: Vec<String> = bytes.iter().map(|b| b.to_string()).collect();
                format!("#u8({})", parts.join(" "))
            }
            Some(HeapObject::HashMap(hm)) => {
                let mut pairs: Vec<String> = hm
                    .entries
                    .values()
                    .map(|&(k, v)| {
                        format!(
                            "{} {}",
                            self.format_value_depth(k, true, depth + 1),
                            self.format_value_depth(v, true, depth + 1)
                        )
                    })
                    .collect();
                pairs.sort();
                format!("#hash({})", pairs.join(" "))
            }
            Some(HeapObject::Closure(cl)) => format!("#<procedure:{}>", cl.prototype.name),
            Some(HeapObject::NativeFunction(nf)) => format!("#<procedure:{}>", nf.name),
            Some(HeapObject::StructType(st)) => format!("#<struct-type:{}>", st.name),
            Some(HeapObject::StructInstance(si)) => {
                if let Some(st) = self.heap.as_struct_type(si.struct_type) {
                    if st.is_transparent {
                        if si.fields.is_empty() {
                            format!("({})", st.name)
                        } else {
                            let fields: Vec<String> = si
                                .fields
                                .iter()
                                .map(|&f| self.format_value_depth(f, readable, depth + 1))
                                .collect();
                            format!("({} {})", st.name, fields.join(" "))
                        }
                    } else {
                        format!("#<{}>", st.name)
                    }
                } else {
                    "#<struct>".to_string()
                }
            }
            Some(HeapObject::Continuation(_)) => "#<continuation>".to_string(),
            Some(HeapObject::Port(p)) => {
                let dir = match p.direction {
                    PortDirection::Input => "input",
                    PortDirection::Output => "output",
                };
                format!("#<{dir}-port>")
            }
            Some(HeapObject::CustomObject(c)) => c.display_string(),
            Some(HeapObject::PromptTag(p)) => format!("#<prompt-tag:{}>", p.name),
            Some(HeapObject::Module(m)) => format!("#<module:{}>", m.name),
            Some(HeapObject::Promise(_)) => "#<promise>".to_string(),
            Some(HeapObject::Parameter(_)) => "#<parameter>".to_string(),
            Some(HeapObject::MultiValues(vs)) => {
                let parts: Vec<String> = vs
                    .iter()
                    .map(|&v| self.format_value_depth(v, readable, depth + 1))
                    .collect();
                format!("#<values:{}>", parts.join(", "))
            }
            None => "#<object>".to_string(),
        }
    }

    // --- Typed Expect Helpers ---

    pub fn expect_pair(&self, v: Value, context: &str) -> SchemeResult<()> {
        if v.is_pair() {
            Ok(())
        } else {
            Err(SchemeError::type_err(
                "pair",
                self.type_name(v),
                Some(context),
                self.current_span(),
            ))
        }
    }

    pub fn expect_int(&self, v: Value, context: &str) -> SchemeResult<i64> {
        self.heap.int_value(v).ok_or_else(|| {
            SchemeError::type_err(
                "integer",
                self.type_name(v),
                Some(context),
                self.current_span(),
            )
        })
    }

    pub fn expect_non_negative_int(&self, v: Value, context: &str) -> SchemeResult<usize> {
        let n = self.expect_int(v, context)?;
        if n < 0 {
            return Err(
                self.runtime_error(format!("{context}: expected non-negative integer, got {n}"))
            );
        }
        Ok(n as usize)
    }

    pub fn expect_bigint(&self, v: Value, context: &str) -> SchemeResult<BigInt> {
        self.heap.bigint_value(v).ok_or_else(|| {
            SchemeError::type_err(
                "exact integer",
                self.type_name(v),
                Some(context),
                self.current_span(),
            )
        })
    }

    pub fn expect_rational(&self, v: Value, context: &str) -> SchemeResult<Rational> {
        self.heap.rational_value(v).ok_or_else(|| {
            SchemeError::type_err(
                "rational number",
                self.type_name(v),
                Some(context),
                self.current_span(),
            )
        })
    }

    pub fn expect_double(&self, v: Value, context: &str) -> SchemeResult<f64> {
        self.heap.double_value(v).ok_or_else(|| {
            SchemeError::type_err(
                "number",
                self.type_name(v),
                Some(context),
                self.current_span(),
            )
        })
    }

    #[inline]
    pub fn expect_str(&self, v: Value, context: &str) -> SchemeResult<&str> {
        self.heap.as_string(v).ok_or_else(|| {
            SchemeError::type_err(
                "string",
                self.type_name(v),
                Some(context),
                self.current_span(),
            )
        })
    }

    pub fn expect_string(&self, v: Value, context: &str) -> SchemeResult<String> {
        self.expect_str(v, context).map(str::to_string)
    }

    pub fn expect_char(&self, v: Value, context: &str) -> SchemeResult<char> {
        v.as_char().ok_or_else(|| {
            SchemeError::type_err(
                "char",
                self.type_name(v),
                Some(context),
                self.current_span(),
            )
        })
    }

    pub fn expect_symbol_id(&self, v: Value, context: &str) -> SchemeResult<u32> {
        v.as_symbol_id().ok_or_else(|| {
            SchemeError::type_err(
                "symbol",
                self.type_name(v),
                Some(context),
                self.current_span(),
            )
        })
    }

    pub fn list_to_vec(&self, list: Value, context: &str) -> SchemeResult<Vec<Value>> {
        let mut out = Vec::new();
        let mut cur = list;
        let mut slow = list;
        let mut step = false;
        while !cur.is_nil() {
            if !cur.is_pair() {
                return Err(SchemeError::type_err(
                    "proper list",
                    self.type_name(cur),
                    Some(context),
                    self.current_span(),
                ));
            }
            out.push(self.heap.pair_car(cur));
            cur = self.heap.pair_cdr(cur);
            if step {
                slow = self.heap.pair_cdr(slow);
                if cur.raw_bits == slow.raw_bits {
                    return Err(SchemeError::type_err(
                        "proper (acyclic) list",
                        "cyclic list",
                        Some(context),
                        self.current_span(),
                    ));
                }
            }
            step = !step;
        }
        Ok(out)
    }
}

/// Returns `true` when `write` must wrap a symbol name in `|...|` so `read`
/// reconstructs the exact same symbol (R7RS 7.1.1).
fn symbol_needs_vertical_bars(name: &str) -> bool {
    if name.is_empty() || name == "." {
        return true;
    }
    let bytes = name.as_bytes();
    let first = bytes[0];
    if matches!(
        first,
        b'\'' | b'`' | b',' | b'#' | b'|' | b'"' | b'(' | b')' | b'[' | b']' | b';'
    ) {
        return true;
    }
    for ch in name.chars() {
        if ch.is_whitespace()
            || ch.is_control()
            || matches!(ch, '|' | '\\' | '(' | ')' | '[' | ']' | '"' | ';')
        {
            return true;
        }
    }
    if name.eq_ignore_ascii_case("+inf.0")
        || name.eq_ignore_ascii_case("-inf.0")
        || name.eq_ignore_ascii_case("+nan.0")
        || name.eq_ignore_ascii_case("-nan.0")
    {
        return true;
    }
    let len = bytes.len();
    let is_digit = first.is_ascii_digit();
    let is_signed = matches!(first, b'+' | b'-') && len > 1;
    let is_dot_num = first == b'.' && len > 1 && bytes[1].is_ascii_digit();
    if is_digit || is_signed {
        if BigInt::from_str_radix(name, 10).is_some() {
            return true;
        }
        if let Some((n_str, d_str)) = name.split_once('/')
            && !d_str.is_empty()
            && !d_str.starts_with('+')
            && !d_str.starts_with('-')
            && BigInt::from_str_radix(n_str, 10).is_some()
            && let Some(d) = BigInt::from_str_radix(d_str, 10)
            && !d.is_zero()
        {
            return true;
        }
    }
    (is_digit || is_signed || is_dot_num)
        && bytes
            .iter()
            .all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'e' | b'E' | b'+' | b'-'))
        && name.parse::<f64>().is_ok()
}
