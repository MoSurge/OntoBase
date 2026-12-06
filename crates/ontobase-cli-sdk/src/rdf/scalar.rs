use super::{MAX_TERM, XSD};
use ontobase_id::{Decimal128, DecimalScale, TimestampNs};

#[derive(Debug, Clone, PartialEq)]
pub enum LiteralValue {
    String(String),
    Integer(i64),
    Bool(bool),
    Double(f64),
    Decimal(Decimal128),
    DateTime(TimestampNs),
}

fn unsigned(s: &str) -> &str {
    s.strip_prefix(['+', '-']).unwrap_or(s)
}
fn digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn significand(s: &str) -> Option<(&str, &str)> {
    let (whole, frac) = s.split_once('.').unwrap_or((s, ""));
    ((!whole.is_empty() || !frac.is_empty())
        && whole
            .bytes()
            .chain(frac.bytes())
            .all(|b| b.is_ascii_digit()))
    .then_some((whole, frac))
}

pub(super) fn numeric_datatype(s: &str) -> Option<&'static str> {
    let unsigned = unsigned(s);
    if let Some((mantissa, exp)) = unsigned.split_once(['e', 'E']) {
        (significand(mantissa).is_some() && digits(self::unsigned(exp))).then_some("double")
    } else if unsigned.contains('.') {
        (significand(unsigned).is_some() && !unsigned.ends_with('.')).then_some("decimal")
    } else {
        digits(unsigned).then_some("integer")
    }
}

fn decimal(s: &str, scale: DecimalScale) -> Result<Decimal128, &'static str> {
    let (whole, frac) = significand(unsigned(s)).ok_or("invalid decimal lexical form")?;
    let frac = frac.trim_end_matches('0');
    let target = usize::from(scale.get());
    if frac.len() > target {
        return Err("decimal scaling would discard precision");
    }
    let mut coeff = 0i128;
    for b in whole
        .bytes()
        .chain(frac.bytes())
        .chain(std::iter::repeat_n(b'0', target - frac.len()))
    {
        coeff = coeff
            .checked_mul(10)
            .and_then(|n| n.checked_add(i128::from(b - b'0')))
            .ok_or("decimal coefficient exceeds 38 digits")?;
    }
    if s.starts_with('-') {
        coeff = -coeff;
    }
    Decimal128::new(coeff, scale).map_err(|_| "decimal coefficient exceeds 38 digits")
}

fn double(s: &str) -> Result<f64, &'static str> {
    match s {
        "INF" | "+INF" => return Ok(f64::INFINITY),
        "-INF" => return Ok(f64::NEG_INFINITY),
        "NaN" => return Ok(f64::NAN),
        _ => {}
    }
    let (mantissa, exp) = unsigned(s)
        .split_once(['e', 'E'])
        .map_or((unsigned(s), None), |(m, e)| (m, Some(e)));
    if significand(mantissa).is_none() || exp.is_some_and(|e| !digits(unsigned(e))) {
        return Err("invalid double lexical form");
    }
    let n = s
        .parse::<f64>()
        .map_err(|_| "invalid double lexical form")?;
    if !n.is_finite() || n == 0.0 && mantissa.bytes().any(|b| matches!(b, b'1'..=b'9')) {
        return Err("double outside representable range");
    }
    Ok(if n == 0.0 { 0.0 } else { n })
}

pub fn literal_value(
    lexical: &str,
    datatype: &str,
    scale: Option<DecimalScale>,
) -> Result<LiteralValue, &'static str> {
    if lexical.len() > MAX_TERM {
        return Err("literal byte limit");
    }
    Ok(match datatype.strip_prefix(XSD) {
        Some("string") => LiteralValue::String(lexical.into()),
        Some("integer") if digits(unsigned(lexical)) => {
            LiteralValue::Integer(lexical.parse().map_err(|_| "integer outside i64 range")?)
        }
        Some("integer") => return Err("invalid integer lexical form"),
        Some("boolean") => LiteralValue::Bool(match lexical {
            "true" | "1" => true,
            "false" | "0" => false,
            _ => return Err("invalid boolean lexical form"),
        }),
        Some("double") => LiteralValue::Double(double(lexical)?),
        Some("decimal") => LiteralValue::Decimal(decimal(lexical, scale.unwrap_or_default())?),
        Some("dateTime") => LiteralValue::DateTime(timestamp(lexical)?),
        _ => return Err("unsupported RDF datatype"),
    })
}

pub(super) fn check(lexical: &str, datatype: &str, predicate: &str) -> Result<(), &'static str> {
    match datatype.strip_prefix(XSD) {
        Some("string") => Ok(()),
        Some("integer") if predicate == "urn:ontobase:rdf:v1:sourceCommit" => {
            if !digits(lexical.strip_prefix('+').unwrap_or(lexical)) {
                return Err("invalid source commit");
            }
            lexical
                .parse::<u64>()
                .map(|_| ())
                .map_err(|_| "source commit outside u64 range")
        }
        Some("decimal") => {
            // A syntax reader does not yet have the predicate's declared scale.
            // Validate representability at the smallest exact scale; binding
            // must subsequently convert exactly to the snapshot's declared S.
            let (_, f) = significand(unsigned(lexical)).ok_or("invalid decimal lexical form")?;
            let n = u8::try_from(f.trim_end_matches('0').len())
                .map_err(|_| "fraction exceeds 38 digits")?;
            let scale = DecimalScale::new(n).map_err(|_| "fraction exceeds 38 digits")?;
            decimal(lexical, scale).map(|_| ())
        }
        _ => literal_value(lexical, datatype, None).map(|_| ()),
    }
}

// Proleptic Gregorian civil calendar. The supported input year range keeps
// these intermediates within i64; only the nanosecond conversion needs i128.
fn days(year: i64, month: i64, day: i64) -> i64 {
    let y = year - i64::from(month <= 2);
    let m = month + if month > 2 { -3 } else { 9 };
    let era = y.div_euclid(400);
    let yo = y.rem_euclid(400);
    era * 146097 + yo * 365 + yo / 4 - yo / 100 + (153 * m + 2) / 5 + day - 1 - 719468
}

pub fn timestamp(s: &str) -> Result<TimestampNs, &'static str> {
    const BAD: &str = "invalid timezone-qualified nanosecond dateTime";
    if !(20..=35).contains(&s.len()) || !s.is_ascii() {
        return Err(BAD);
    }
    let b = s.as_bytes();
    let number = |t: &str| {
        if digits(t) {
            t.parse::<i64>().map_err(|_| BAD)
        } else {
            Err(BAD)
        }
    };
    if b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' || b[16] != b':' {
        return Err(BAD);
    }
    let (y, m, d, h, min, sec) = (
        number(&s[..4])?,
        number(&s[5..7])?,
        number(&s[8..10])?,
        number(&s[11..13])?,
        number(&s[14..16])?,
        number(&s[17..19])?,
    );
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) || h >= 24 || min >= 60 || sec >= 60 {
        return Err(BAD);
    }
    let day = days(y, m, d);
    if day >= days(y + i64::from(m == 12), m % 12 + 1, 1) {
        return Err(BAD);
    }
    let mut rest = &s[19..];
    let mut nanos = 0;
    if let Some(f) = rest.strip_prefix('.') {
        let n = f.bytes().take_while(u8::is_ascii_digit).count();
        if n == 0 || n > 9 {
            return Err(BAD);
        }
        nanos = number(&f[..n])? * 10i64.pow(9 - n as u32);
        rest = &f[n..];
    }
    let offset = if rest == "Z" {
        0
    } else if rest.len() == 6 && rest.as_bytes()[3] == b':' && rest.starts_with(['+', '-']) {
        let h = number(&rest[1..3])?;
        let m = number(&rest[4..])?;
        if h > 14 || m > 59 || h == 14 && m != 0 {
            return Err(BAD);
        }
        (3600 * h + 60 * m) * if rest.starts_with('-') { -1 } else { 1 }
    } else {
        return Err(BAD);
    };
    let secs = day * 86400 + h * 3600 + min * 60 + sec - offset;
    let n = i128::from(secs) * 1_000_000_000 + i128::from(nanos);
    Ok(TimestampNs(
        i64::try_from(n).map_err(|_| "dateTime outside signed nanosecond range")?,
    ))
}

pub fn timestamp_lexical(t: TimestampNs) -> String {
    let s = t.0.div_euclid(1_000_000_000);
    let z = s.div_euclid(86400) + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yo = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yo + yo / 4 - yo / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let y = era * 400 + yo + i64::from(m <= 2);
    let rem = s.rem_euclid(86400);
    let (h, min, sec) = (rem / 3600, (rem / 60) % 60, rem % 60);
    let ns = t.0.rem_euclid(1_000_000_000);
    if ns == 0 {
        format!("{y:04}-{m:02}-{d:02}T{h:02}:{min:02}:{sec:02}Z")
    } else {
        let frac = format!("{ns:09}");
        format!(
            "{y:04}-{m:02}-{d:02}T{h:02}:{min:02}:{sec:02}.{}Z",
            frac.trim_end_matches('0')
        )
    }
}
