use super::*;
use std::cmp::Ordering;

const XSD: &str = "http://www.w3.org/2001/XMLSchema#";
fn boolean(b: bool) -> Term {
    Term::Literal {
        lexical: b.to_string(),
        datatype: format!("{XSD}boolean"),
    }
}
fn string(s: &str) -> Term {
    Term::Literal {
        lexical: s.to_owned(),
        datatype: format!("{XSD}string"),
    }
}
fn double(s: &str) -> Option<f64> {
    match s {
        "INF" | "+INF" => Some(f64::INFINITY),
        "-INF" => Some(f64::NEG_INFINITY),
        "NaN" => Some(f64::NAN),
        _ => s.parse().ok(),
    }
}
fn numeric(datatype: &str) -> bool {
    matches!(
        datatype.strip_prefix(XSD),
        Some("integer" | "decimal" | "double")
    )
}
fn decimal_parts(s: &str) -> (bool, &str, &str) {
    let val = s.strip_prefix(['+', '-']).unwrap_or(s);
    let (a, b) = val.split_once('.').unwrap_or((val, ""));
    let a = a.trim_start_matches('0');
    let b = b.trim_end_matches('0');
    (s.starts_with('-') && (!a.is_empty() || !b.is_empty()), a, b)
}
fn decimal_order(a: &str, b: &str) -> Ordering {
    let (neg, a, af) = decimal_parts(a);
    let (negative, b, bf) = decimal_parts(b);
    let magnitude = a
        .len()
        .cmp(&b.len())
        .then_with(|| a.cmp(b))
        .then_with(|| af.cmp(bf));
    match (neg, negative) {
        (true, false) => Ordering::Less,
        (false, true) => Ordering::Greater,
        (true, true) => magnitude.reverse(),
        _ => magnitude,
    }
}
fn compare(a: &Term, b: &Term, op: &str) -> Option<bool> {
    let ord = match (a, b) {
        (
            Term::Literal {
                lexical: x,
                datatype: dx,
            },
            Term::Literal {
                lexical: y,
                datatype: dy,
            },
        ) => {
            if numeric(dx) && numeric(dy) {
                if dx.ends_with("#double") || dy.ends_with("#double") {
                    let (x, y) = (double(x)?, double(y)?);
                    if x.is_nan() || y.is_nan() {
                        return Some(op == "!=");
                    }
                    x.partial_cmp(&y)?
                } else {
                    decimal_order(x, y)
                }
            } else if dx != dy {
                return None;
            } else {
                match dx.strip_prefix(XSD)? {
                    "boolean" => bool_lex(x)?.cmp(&bool_lex(y)?),
                    "dateTime" => crate::rdf::timestamp(x)
                        .ok()?
                        .cmp(&crate::rdf::timestamp(y).ok()?),
                    "string" => x.cmp(y),
                    _ => return None,
                }
            }
        }
        _ if matches!(op, "=" | "!=") => a.cmp(b),
        _ => return None,
    };
    Some(match op {
        "=" => ord.is_eq(),
        "!=" => !ord.is_eq(),
        "<" => ord.is_lt(),
        ">" => ord.is_gt(),
        "<=" => !ord.is_gt(),
        ">=" => !ord.is_lt(),
        _ => return None,
    })
}
fn bool_lex(s: &str) -> Option<bool> {
    match s {
        "true" | "1" => Some(true),
        "false" | "0" => Some(false),
        _ => None,
    }
}
pub(super) fn order(a: Option<&Term>, b: Option<&Term>) -> Ordering {
    fn kind(t: Option<&Term>) -> u8 {
        match t {
            None => 0,
            Some(Term::Blank(_)) => 1,
            Some(Term::Iri(_)) => 2,
            Some(Term::Literal { datatype, .. }) if numeric(datatype) => 3,
            Some(Term::Literal { datatype, .. })
                if datatype == "http://www.w3.org/2001/XMLSchema#boolean" =>
            {
                4
            }
            Some(Term::Literal { datatype, .. })
                if datatype == "http://www.w3.org/2001/XMLSchema#dateTime" =>
            {
                5
            }
            Some(Term::Literal { .. }) => 6,
        }
    }
    kind(a).cmp(&kind(b)).then_with(|| match (a, b) {
        (
            Some(Term::Literal {
                lexical: x,
                datatype: dx,
            }),
            Some(Term::Literal {
                lexical: y,
                datatype: dy,
            }),
        ) if numeric(dx) && numeric(dy) => numeric_order(x, dx, y, dy),
        (Some(x), Some(y)) => {
            if compare(x, y, "<") == Some(true) {
                Ordering::Less
            } else if compare(x, y, ">") == Some(true) {
                Ordering::Greater
            } else if compare(x, y, "=") == Some(true) {
                Ordering::Equal
            } else {
                x.cmp(y)
            }
        }
        _ => Ordering::Equal,
    })
}

// ORDER BY needs a transitive order even when decimal operands round to the
// same binary64. FILTER separately implements SPARQL's promoted comparison.
fn numeric_order(a: &str, at: &str, b: &str, bt: &str) -> Ordering {
    let a_double = at.ends_with("#double");
    let b_double = bt.ends_with("#double");
    if !a_double && !b_double {
        return decimal_order(a, b);
    }
    let (Some(x), Some(y)) = (double(a), double(b)) else {
        return a.cmp(b);
    };
    match (x.is_nan(), y.is_nan()) {
        (true, true) => return Ordering::Equal,
        (true, false) => return Ordering::Greater,
        (false, true) => return Ordering::Less,
        _ => {}
    }
    let approx = x.partial_cmp(&y).unwrap_or(Ordering::Equal);
    if !approx.is_eq() || a_double == b_double || !x.is_finite() {
        return approx;
    }
    // A finite binary64 has at most 1074 fractional decimal places. Only
    // expand it for an exact decimal/double tie at binary64 precision.
    if a_double {
        decimal_order(&format!("{x:.1074}"), b)
    } else {
        decimal_order(a, &format!("{y:.1074}"))
    }
}
impl Expr {
    pub(super) fn truth(&self, row: &Row, m: &mut Meter) -> Result<Option<bool>> {
        Ok(match self.value(row, m)? {
            Some(Term::Literal { lexical, datatype }) => match datatype.strip_prefix(XSD) {
                Some("boolean") => bool_lex(&lexical),
                Some("integer" | "decimal") => {
                    Some(decimal_order(&lexical, "0") != Ordering::Equal)
                }
                Some("double") => double(&lexical).map(|v| v != 0.0 && !v.is_nan()),
                Some("string") => Some(!lexical.is_empty()),
                _ => None,
            },
            _ => None,
        })
    }
    fn value(&self, row: &Row, m: &mut Meter) -> Result<Option<Term>> {
        m.work(1)?;
        Ok(match self {
            Self::Slot(s) => row.get(s).cloned(),
            Self::Not(x) => x.truth(row, m)?.map(|v| boolean(!v)),
            Self::Binary(op, x, y) if op == "&&" || op == "||" => {
                let a = x.truth(row, m)?;
                let shortcut = op == "||";
                if a == Some(shortcut) {
                    Some(boolean(shortcut))
                } else {
                    let b = y.truth(row, m)?;
                    if b == Some(shortcut) {
                        Some(boolean(shortcut))
                    } else {
                        a.zip(b).map(|_| boolean(!shortcut))
                    }
                }
            }
            Self::Binary(op, x, y) => x
                .value(row, m)?
                .zip(y.value(row, m)?)
                .and_then(|(a, b)| compare(&a, &b, op))
                .map(boolean),
            Self::Call(name, x) => {
                let term = x.value(row, m)?;
                if name == "BOUND" {
                    Some(boolean(term.is_some()))
                } else {
                    term.and_then(|t| match name.as_str() {
                        "ISIRI" => Some(boolean(matches!(t, Term::Iri(_)))),
                        "ISBLANK" => Some(boolean(matches!(t, Term::Blank(_)))),
                        "ISLITERAL" => Some(boolean(matches!(t, Term::Literal { .. }))),
                        "ISNUMERIC" => Some(boolean(
                            matches!(t,Term::Literal{ref datatype,..} if numeric(datatype)),
                        )),
                        "STR" => match t {
                            Term::Iri(s) | Term::Literal { lexical: s, .. } => Some(string(&s)),
                            _ => None,
                        },
                        "DATATYPE" => match t {
                            Term::Literal { datatype, .. } => Some(Term::Iri(datatype)),
                            _ => None,
                        },
                        _ => None,
                    })
                }
            }
            Self::Regex(x, pattern, sz, ci) => match x.value(row, m)? {
                Some(Term::Literal { lexical, datatype }) if datatype == format!("{XSD}string") => {
                    if *ci && !lexical.is_ascii() {
                        return Err(Diagnostic::execution(
                            "UnsupportedFeature",
                            "Unicode regex case folding",
                        ));
                    }
                    let cost = lexical
                        .len()
                        .checked_mul(*sz)
                        .ok_or_else(|| Diagnostic::execution("BudgetExceeded", "regex work"))?;
                    m.regex = m
                        .regex
                        .checked_sub(cost)
                        .ok_or_else(|| Diagnostic::execution("BudgetExceeded", "regex work"))?;
                    Some(boolean(pattern.is_match(&lexical)))
                }
                _ => None,
            },
        })
    }
}
