//! Number, date/time, and text format rendering for [`super::NumberFormat`].

use super::*;

/// The shape of a numeric section, which depends only on its tokens:
/// worked out when the code is parsed.
#[derive(Clone, Debug, Default)]
pub(super) struct NumLayout {
    /// Where the exponent token is (`E+`), if scientific.
    exp_at: Option<usize>,
    /// The mantissa is `toks[..mant_end]` (everything before the exponent).
    mant_end: usize,
    /// Digit placeholder kinds (`0 # ?`) left and right of the point.
    int_kinds: Vec<char>,
    frac_kinds: Vec<char>,
    /// The exponent's placeholder kinds.
    exp_kinds: Vec<char>,
    /// A thousands separator between integer placeholders.
    thousands: bool,
    /// Scaling commas: each divides by 1,000.
    scale: i32,
    /// Which mantissa commas show as literal commas.
    comma_lit: Vec<bool>,
    /// `%` signs in the mantissa: each multiplies by 100.
    percents: i32,
    has_general: bool,
    has_at: bool,
}

impl NumLayout {
    pub(super) fn of(toks: &[Tok]) -> NumLayout {
        let exp_at = toks.iter().position(|t| matches!(t, Tok::Exp(_)));
        let mant_end = exp_at.unwrap_or(toks.len());
        let mant = &toks[..mant_end];
        let point_at = mant.iter().position(|t| *t == Tok::Point);
        let int_end = point_at.unwrap_or(mant.len());
        let int_kinds = digit_kinds(&mant[..int_end]);
        let frac_kinds = point_at
            .map(|p| digit_kinds(&mant[p + 1..]))
            .unwrap_or_default();
        let exp_kinds = exp_at
            .map(|e| digit_kinds(&toks[e + 1..]))
            .unwrap_or_default();

        // Classify commas: thousands (between int digits), scaling (after
        // the last digit placeholder), else literal.
        let last_digit = mant.iter().rposition(|t| matches!(t, Tok::Digit(_)));
        let first_digit = mant.iter().position(|t| matches!(t, Tok::Digit(_)));
        let mut thousands = false;
        let mut scale = 0i32;
        let mut comma_lit = vec![false; mant.len()];
        for (i, t) in mant.iter().enumerate() {
            if *t != Tok::Comma {
                continue;
            }
            let Some(fd) = first_digit else {
                comma_lit[i] = true;
                continue;
            };
            if i < fd {
                comma_lit[i] = true;
            } else if i < int_end
                && mant[i + 1..int_end]
                    .iter()
                    .any(|t| matches!(t, Tok::Digit(_)))
            {
                thousands = true;
            } else if last_digit.is_none_or(|ld| i > ld)
                || mant[i + 1..].iter().find(|t| **t != Tok::Comma) == Some(&Tok::Point)
            {
                scale += 1;
            } else {
                comma_lit[i] = true;
            }
        }
        NumLayout {
            exp_at,
            mant_end,
            int_kinds,
            frac_kinds,
            exp_kinds,
            thousands,
            scale,
            comma_lit,
            percents: mant.iter().filter(|t| **t == Tok::Percent).count() as i32,
            has_general: toks.contains(&Tok::General),
            has_at: toks.contains(&Tok::At),
        }
    }

    fn any_digit(&self) -> bool {
        !self.int_kinds.is_empty() || !self.frac_kinds.is_empty()
    }
}

/// The placeholder kinds (`0 # ?`) among `toks`, in order.
fn digit_kinds(toks: &[Tok]) -> Vec<char> {
    toks.iter()
        .filter_map(|t| match t {
            Tok::Digit(c) => Some(*c),
            _ => None,
        })
        .collect()
}

/// Render a non-negative number through a numeric section (the caller adds
/// any minus sign).
pub(super) fn format_num_section(a: f64, sec: &Section) -> String {
    let toks = &sec.toks;
    let lay = &sec.layout;

    // Scale as decimal digits, not by float multiplication.
    let mut d = Dec::from_f64(a);
    if !d.is_zero() {
        d.point += 2 * lay.percents - 3 * lay.scale;
    }

    if !lay.any_digit() {
        return render_digitless(&d, toks, lay);
    }
    let mut exponent = 0i32;
    if lay.exp_at.is_some() {
        exponent = normalise_exponent(&mut d, lay);
    }
    let mut out = render_mantissa(&d, &toks[..lay.mant_end], lay);
    if let Some(e) = lay.exp_at {
        let Tok::Exp(plus) = toks[e] else {
            unreachable!()
        };
        render_exponent(&mut out, exponent, plus, &toks[e + 1..], &lay.exp_kinds);
    }
    out
}

/// A section with no digit placeholders: `General` (with any literals), a
/// literal-only section, or `@` in a numeric section (General again).
fn render_digitless(d: &Dec, toks: &[Tok], lay: &NumLayout) -> String {
    let mut out = String::new();
    if lay.has_general {
        let g = general_format(d.to_f64());
        for t in toks {
            match t {
                Tok::General => out.push_str(&g),
                Tok::Lit(l) => out.push_str(l),
                Tok::Percent => out.push('%'),
                Tok::At => out.push_str(&g),
                _ => {}
            }
        }
    } else if !lay.has_at {
        for (i, t) in toks.iter().enumerate() {
            match t {
                Tok::Lit(l) => out.push_str(l),
                Tok::Percent => out.push('%'),
                Tok::Point => out.push('.'),
                Tok::Comma if lay.comma_lit.get(i).copied().unwrap_or(true) => out.push(','),
                _ => {}
            }
        }
    } else {
        let g = general_format(d.to_f64());
        for t in toks {
            match t {
                Tok::At | Tok::General => out.push_str(&g),
                Tok::Lit(l) => out.push_str(l),
                _ => {}
            }
        }
    }
    out
}

/// Move `d`'s point for scientific notation and return the exponent.
/// `##0.0E+0` (several placeholders with a '#') is engineering notation:
/// the exponent is a multiple of the placeholder count. Otherwise the
/// mantissa fills every integer placeholder.
fn normalise_exponent(d: &mut Dec, lay: &NumLayout) -> i32 {
    if d.is_zero() {
        return 0;
    }
    let frac_n = lay.frac_kinds.len();
    let p = lay.int_kinds.len().max(1) as i32;
    let engineering = p > 1 && lay.int_kinds.contains(&'#');
    let mag = d.point - 1; // floor(log10)
    let mut exponent = if engineering {
        mag.div_euclid(p) * p
    } else {
        mag - (p - 1)
    };
    d.point -= exponent;
    // Rounding up can add a digit (9.995 → 10.00): renormalise.
    if d.round(frac_n as i32, Mode::Half).point > p {
        let step = if engineering { p } else { 1 };
        exponent += step;
        d.point -= step;
    }
    exponent
}

/// The mantissa: `d` rounded to the fraction placeholders and laid into the
/// placeholders, separators and literals of `mant`.
fn render_mantissa(d: &Dec, mant: &[Tok], lay: &NumLayout) -> String {
    let frac_n = lay.frac_kinds.len();
    let frac_kinds = &lay.frac_kinds;
    let r = d.round(frac_n as i32, Mode::Half);
    let (int_s, frac_s) = r.fixed_parts(frac_n);
    let int_digits: Vec<char> = int_s.chars().collect();

    // Fraction: trailing zeros at '#'/'?' placeholders drop/blank.
    let mut frac_out: Vec<Option<char>> = frac_s.chars().map(Some).collect();
    for k in (0..frac_n).rev() {
        if frac_kinds[k] == '0' || frac_out[k] != Some('0') {
            break;
        }
        frac_out[k] = if frac_kinds[k] == '?' {
            Some(' ')
        } else {
            None
        };
    }

    let thousands = lay.thousands;
    let p_int = lay.int_kinds.len();
    let mut out = String::new();
    let mut int_k = 0usize; // int placeholder index
    let mut frac_k = 0usize;
    let mut in_frac = false;
    let mut emitted_digit = false;
    let emit_int = |out: &mut String, pos: usize, kind: char, emitted: &mut bool| {
        let ch = if pos < int_digits.len() {
            Some(int_digits[int_digits.len() - 1 - pos])
        } else {
            match kind {
                '0' => Some('0'),
                '?' => Some(' '),
                _ => None,
            }
        };
        if let Some(ch) = ch {
            out.push(ch);
            if ch != ' ' {
                *emitted = true;
            }
            if thousands && pos > 0 && pos.is_multiple_of(3) && *emitted && ch != ' ' {
                out.push(',');
            }
        }
    };
    for (i, t) in mant.iter().enumerate() {
        match t {
            Tok::Digit(kind) if !in_frac => {
                let pos = p_int - 1 - int_k;
                if int_k == 0 {
                    // The leftmost placeholder takes any extra digits.
                    for extra in (p_int..int_digits.len()).rev() {
                        emit_int(&mut out, extra, '0', &mut emitted_digit);
                    }
                }
                emit_int(&mut out, pos, *kind, &mut emitted_digit);
                int_k += 1;
            }
            Tok::Digit(_) => {
                if let Some(Some(ch)) = frac_out.get(frac_k) {
                    out.push(*ch);
                }
                frac_k += 1;
            }
            Tok::Point => {
                if p_int == 0 {
                    for extra in (0..int_digits.len()).rev() {
                        emit_int(&mut out, extra, '0', &mut emitted_digit);
                    }
                }
                out.push('.');
                in_frac = true;
            }
            Tok::Comma => {
                if lay.comma_lit[i] {
                    out.push(',');
                }
            }
            Tok::Percent => out.push('%'),
            Tok::Lit(l) => out.push_str(l),
            Tok::At | Tok::General => {}
            Tok::Date(_) | Tok::Exp(_) => {}
        }
    }
    out
}

/// `E`, the sign, and the exponent laid into its placeholders (`etoks`,
/// whose kinds are `ekinds`).
fn render_exponent(out: &mut String, exponent: i32, plus: bool, etoks: &[Tok], ekinds: &[char]) {
    out.push('E');
    if exponent < 0 {
        out.push('-');
    } else if plus {
        out.push('+');
    }
    let edigits: Vec<char> = exponent.unsigned_abs().to_string().chars().collect();
    let pe = ekinds.len();
    let mut k = 0;
    for t in etoks {
        match t {
            Tok::Digit(kind) => {
                if k == 0 {
                    for extra in (pe..edigits.len()).rev() {
                        out.push(edigits[edigits.len() - 1 - extra]);
                    }
                }
                let pos = pe - 1 - k;
                if pos < edigits.len() {
                    out.push(edigits[edigits.len() - 1 - pos]);
                } else if *kind == '0' {
                    out.push('0');
                } else if *kind == '?' {
                    out.push(' ');
                }
                k += 1;
            }
            Tok::Lit(l) => out.push_str(l),
            Tok::Percent => out.push('%'),
            _ => {}
        }
    }
    if pe == 0 {
        out.extend(edigits);
    }
}

fn pad(n: u64, width: usize) -> String {
    format!("{n:0width$}")
}

pub(super) fn format_date(a: f64, sec: &Section, date1904: bool) -> Result<String, ErrorKind> {
    if a > date::max_serial(date1904) + 1.0 {
        return Err(ErrorKind::Value);
    }
    let toks = &sec.toks;
    let fd = toks
        .iter()
        .filter_map(|t| match t {
            Tok::Date(DTok::FracSec(k)) => Some(*k),
            _ => None,
        })
        .max()
        .unwrap_or(0) as u32;
    let unit = 10u64.pow(fd);
    let per_day = 86_400 * unit;
    let total = (a * per_day as f64).round() as u64;
    let day = total / per_day;
    let tod = total % per_day;
    let secs = tod / unit;
    let sub = tod % unit;
    let (y, mo, d) = date::serial_to_ymd(day as f64, date1904).ok_or(ErrorKind::Value)?;
    let wd = date::weekday0(day as f64, date1904);
    let ampm = toks.iter().any(|t| matches!(t, Tok::Date(DTok::AmPm(..))));
    let h24 = secs / 3600;
    let hour = if ampm {
        match h24 % 12 {
            0 => 12,
            h => h,
        }
    } else {
        h24
    };
    let elapsed_s = total / unit;
    let mut out = String::new();
    for t in toks {
        match t {
            Tok::Lit(l) => out.push_str(l),
            Tok::Digit(c) => out.push(*c),
            Tok::Point => out.push('.'),
            Tok::Comma => out.push(','),
            Tok::Percent => out.push('%'),
            Tok::Exp(p) => out.push_str(if *p { "E+" } else { "E-" }),
            Tok::At | Tok::General => {}
            Tok::Date(dt) => match dt {
                DTok::Year(n) => {
                    if *n <= 2 {
                        out.push_str(&pad((y.rem_euclid(100)) as u64, 2));
                    } else {
                        out.push_str(&pad(y as u64, 4));
                    }
                }
                DTok::Month(n) => match n {
                    1 => out.push_str(&mo.to_string()),
                    2 => out.push_str(&pad(mo as u64, 2)),
                    3 => out.push_str(&date::month_name(mo)[..3]),
                    5 => out.push_str(&date::month_name(mo)[..1]),
                    _ => out.push_str(date::month_name(mo)),
                },
                DTok::Day(n) => match n {
                    1 => out.push_str(&d.to_string()),
                    2 => out.push_str(&pad(d as u64, 2)),
                    3 => out.push_str(&date::weekday_name(wd)[..3]),
                    _ => out.push_str(date::weekday_name(wd)),
                },
                DTok::Hour(n) => out.push_str(&pad(hour, (*n).min(2))),
                DTok::Minute(n) => out.push_str(&pad((secs / 60) % 60, (*n).min(2))),
                DTok::Second(n) => out.push_str(&pad(secs % 60, (*n).min(2))),
                DTok::MOrMin(_) => {}
                DTok::FracSec(k) => {
                    out.push('.');
                    let s = pad(sub, fd as usize);
                    out.push_str(&s[..*k]);
                }
                DTok::AmPm(am, pm) => out.push_str(if h24 < 12 { am } else { pm }),
                DTok::ElapsedH(w) => out.push_str(&pad(elapsed_s / 3600, *w)),
                DTok::ElapsedM(w) => out.push_str(&pad(elapsed_s / 60, *w)),
                DTok::ElapsedS(w) => out.push_str(&pad(elapsed_s, *w)),
            },
        }
    }
    Ok(out)
}
