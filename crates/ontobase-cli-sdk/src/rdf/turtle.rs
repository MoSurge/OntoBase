use super::{
    Builder, Cursor, Format, MAX_DOCUMENT, MAX_IRI, MAX_TERM, RDF_TYPE, RdfError, Span, Statement,
    Term, XSD, resolve_iri, scalar::numeric_datatype,
};
use std::collections::BTreeMap;

type Result<T> = std::result::Result<T, RdfError>;

fn pn_base(c: char) -> bool {
    matches!(c,'A'..='Z'|'a'..='z'|'\u{c0}'..='\u{d6}'|'\u{d8}'..='\u{f6}'|'\u{f8}'..='\u{2ff}'|'\u{370}'..='\u{37d}'|'\u{37f}'..='\u{1fff}'|'\u{200c}'..='\u{200d}'|'\u{2070}'..='\u{218f}'|'\u{2c00}'..='\u{2fef}'|'\u{3001}'..='\u{d7ff}'|'\u{f900}'..='\u{fdcf}'|'\u{fdf0}'..='\u{fffd}'|'\u{10000}'..='\u{effff}')
}
fn pn_u(c: char) -> bool {
    c == '_' || pn_base(c)
}
fn pn(c: char) -> bool {
    pn_u(c)
        || c.is_ascii_digit()
        || matches!(c,'-'|'\u{b7}'|'\u{300}'..='\u{36f}'|'\u{203f}'..='\u{2040}')
}
fn prefix(s: &str) -> bool {
    s.is_empty()
        || s.chars().next().is_some_and(pn_base)
            && !s.ends_with('.')
            && s.chars().all(|c| pn(c) || c == '.')
}
pub(super) fn blank_label(s: &str) -> bool {
    s.chars()
        .next()
        .is_some_and(|c| pn_u(c) || c.is_ascii_digit())
        && !s.ends_with('.')
        && s.chars().all(|c| pn(c) || c == '.')
}

fn local(s: &str, at: Span) -> Result<String> {
    let mut out = String::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        let first = out.is_empty();
        if c == '\\' {
            let c = chars
                .next()
                .filter(|c| "_~.-!$&'()*+,;=/?#@%".contains(*c))
                .ok_or_else(|| at.syntax("invalid local-name escape"))?;
            out.push(c);
        } else if c == '%' {
            out.push(c);
            for _ in 0..2 {
                out.push(
                    chars
                        .next()
                        .filter(char::is_ascii_hexdigit)
                        .ok_or_else(|| at.syntax("invalid percent escape"))?,
                );
            }
        } else if c == ':'
            || c.is_ascii_digit()
            || pn_u(c)
            || !first && (pn(c) || c == '.' && chars.peek().is_some())
        {
            out.push(c);
        } else {
            return Err(at.syntax("invalid prefixed name"));
        }
    }
    Ok(out)
}

struct Parser<'a> {
    c: Cursor<'a>,
    format: Format,
    base: Option<String>,
    prefixes: BTreeMap<String, String>,
    graph: Builder,
}
impl<'a> Parser<'a> {
    fn new(s: &'a str, format: Format, base: Option<&str>) -> Self {
        Self {
            c: Cursor::new(s),
            format,
            base: base.map(str::to_owned),
            prefixes: BTreeMap::new(),
            graph: Builder::new(),
        }
    }
    fn horizontal(&mut self) {
        while matches!(self.c.peek(), Some(' ' | '\t')) {
            self.c.next();
        }
    }
    fn comment(&mut self) {
        if self.c.peek() == Some('#') {
            while self.c.peek().is_some_and(|c| !matches!(c, '\r' | '\n')) {
                self.c.next();
            }
        }
    }
    fn ws(&mut self) {
        if self.format == Format::NTriples {
            self.horizontal();
            return;
        }
        loop {
            while matches!(self.c.peek(), Some(' ' | '\t' | '\r' | '\n')) {
                self.c.next();
            }
            if self.c.peek() != Some('#') {
                break;
            }
            self.comment();
        }
    }
    fn require_token(&mut self, s: &str) -> Result<()> {
        if self.c.take(s) {
            Ok(())
        } else {
            Err(self.c.at().syntax("unexpected token"))
        }
    }
    fn unicode(&mut self, code: char, at: Span) -> Result<char> {
        let mut n = 0;
        for _ in 0..if code == 'u' { 4 } else { 8 } {
            n = (n << 4)
                | self
                    .c
                    .next()
                    .and_then(|c| c.to_digit(16))
                    .ok_or_else(|| at.syntax("invalid Unicode escape"))?;
        }
        char::from_u32(n).ok_or_else(|| at.syntax("invalid Unicode scalar"))
    }
    fn iri_ref(&mut self) -> Result<String> {
        let start = self.c.at();
        self.require_token("<")?;
        if self.c.peek() == Some('<') {
            return Err(start.unsupported("RDF triple terms"));
        }
        let mut s = String::new();
        loop {
            let at = self.c.at();
            match self.c.next() {
                Some('>') => break,
                Some('\\') => {
                    let n = self
                        .c
                        .next()
                        .filter(|c| matches!(c, 'u' | 'U'))
                        .ok_or_else(|| at.syntax("invalid IRI escape"))?;
                    s.push(self.unicode(n, at)?);
                }
                Some(c)
                    if c > ' ' && !matches!(c, '<' | '"' | '{' | '}' | '|' | '^' | '\u{60}') =>
                {
                    s.push(c)
                }
                _ => return Err(at.syntax("invalid IRI reference")),
            }
            if s.len() > MAX_IRI {
                return Err(start.limit("IRI bytes"));
            }
        }
        let base = if self.format == Format::Turtle {
            self.base.as_deref()
        } else {
            None
        };
        resolve_iri(&s, base).map_err(|e| self.c.eaten(start).syntax(e))
    }
    fn quoted(&mut self) -> Result<String> {
        let at = self.c.at();
        let q = self.c.next().ok_or_else(|| at.syntax("expected string"))?;
        let long = self.format == Format::Turtle
            && self
                .c
                .rest()
                .starts_with(if q == '\'' { "''" } else { "\"\"" });
        if long {
            self.c.next();
            self.c.next();
        }
        let mut s = String::new();
        loop {
            let loc = self.c.at();
            let c = self
                .c
                .next()
                .ok_or_else(|| at.syntax("unterminated literal"))?;
            if c == q {
                if !long {
                    break;
                }
                if self
                    .c
                    .rest()
                    .starts_with(if q == '\'' { "''" } else { "\"\"" })
                {
                    self.c.next();
                    self.c.next();
                    break;
                }
                s.push(q);
            } else if c == '\\' {
                let e = self
                    .c
                    .next()
                    .ok_or_else(|| loc.syntax("unterminated escape"))?;
                s.push(match e {
                    'n' => '\n',
                    'r' => '\r',
                    't' => '\t',
                    'b' => '\x08',
                    'f' => '\x0c',
                    '"' => '"',
                    '\'' => '\'',
                    '\\' => '\\',
                    'u' | 'U' => self.unicode(e, loc)?,
                    _ => return Err(loc.syntax("unknown literal escape")),
                });
            } else if !long && matches!(c, '\r' | '\n') {
                return Err(loc.syntax("newline in quoted literal"));
            } else {
                s.push(c);
            }
            if s.len() > MAX_TERM {
                return Err(at.limit("literal bytes"));
            }
        }
        Ok(s)
    }
    // Terminal dots are statement punctuation. Escaped dots and dots inside a
    // local name or numeric token stay in that token.
    fn word(&mut self) -> Result<&'a str> {
        let at = self.c.at();
        let mut end = self.c.clone();
        while let Some(c) = self.c.peek() {
            if matches!(
                c,
                ' ' | '\t'
                    | '\r'
                    | '\n'
                    | '#'
                    | '<'
                    | '>'
                    | '['
                    | ']'
                    | '('
                    | ')'
                    | '{'
                    | '}'
                    | ';'
                    | ','
                    | '"'
                    | '\''
                    | '^'
            ) {
                break;
            }
            self.c.next();
            if c == '\\' {
                self.c
                    .next()
                    .ok_or_else(|| self.c.at().syntax("truncated name escape"))?;
            }
            if c != '.' {
                end = self.c.clone();
            }
            if self.c.pos - at.start > MAX_TERM {
                return Err(at.limit("name bytes"));
            }
        }
        self.c = end;
        if self.c.pos == at.start {
            return Err(at.syntax("expected a name"));
        }
        Ok(&self.c.input[at.start..self.c.pos])
    }
    fn prefixed(&self, raw: &str, at: Span) -> Result<String> {
        let (p, name) = raw
            .split_once(':')
            .ok_or_else(|| at.syntax("expected prefixed name"))?;
        if !prefix(p) {
            return Err(at.syntax("invalid prefix name"));
        }
        let ns = self
            .prefixes
            .get(p)
            .ok_or_else(|| at.syntax("undeclared prefix"))?;
        let name = local(name, at)?;
        if ns.len() + name.len() > MAX_IRI {
            return Err(at.limit("expanded IRI bytes"));
        }
        resolve_iri(&format!("{ns}{name}"), None).map_err(|e| at.syntax(e))
    }
    fn iri(&mut self, verb: bool) -> Result<String> {
        if self.c.peek() == Some('<') {
            return self.iri_ref();
        }
        let at = self.c.at();
        if self.format == Format::NTriples {
            return Err(at.syntax("expected absolute IRI reference"));
        }
        let w = self.word()?;
        if verb && w == "a" {
            Ok(RDF_TYPE.into())
        } else {
            self.prefixed(w, self.c.eaten(at))
        }
    }
    fn term(&mut self, subject: bool) -> Result<Term> {
        let at = self.c.at();
        let ttl = self.format == Format::Turtle;
        match self.c.peek() {
            Some('<') => Ok(Term::Iri(self.iri_ref()?)),
            Some('[') if ttl => {
                self.c.next();
                self.ws();
                if !self.c.take("]") {
                    return Err(at.unsupported("nonempty blank node property list"));
                }
                self.graph.blank(None, at)
            }
            Some('(') if ttl => Err(at.unsupported("RDF collections")),
            Some(q) if !subject && (q == '"' || ttl && q == '\'') => {
                let lexical = self.quoted()?;
                let end = self.c.clone();
                if ttl {
                    self.ws();
                }
                let datatype = if self.c.take("^^") {
                    if ttl {
                        self.ws();
                    }
                    self.iri(false)?
                } else if self.c.peek() == Some('@') {
                    return Err(self.c.at().unsupported("language-tagged literal"));
                } else {
                    self.c = end;
                    format!("{XSD}string")
                };
                Ok(Term::Literal { lexical, datatype })
            }
            _ => {
                let w = self.word()?;
                if let Some(label) = w.strip_prefix("_:") {
                    if !blank_label(label) {
                        return Err(at.syntax("invalid blank node label"));
                    }
                    return self.graph.blank(Some(label), at);
                }
                if !ttl {
                    return Err(at.syntax("expected RDF resource or quoted literal"));
                }
                if !subject {
                    let ty = if matches!(w, "true" | "false") {
                        Some("boolean")
                    } else {
                        numeric_datatype(w)
                    };
                    if let Some(ty) = ty {
                        return Ok(Term::Literal {
                            lexical: w.into(),
                            datatype: format!("{XSD}{ty}"),
                        });
                    }
                }
                Ok(Term::Iri(self.prefixed(w, self.c.eaten(at))?))
            }
        }
    }
    fn directive(&mut self) -> Result<bool> {
        let start = self.c.clone();
        if !self
            .c
            .peek()
            .is_some_and(|c| matches!(c, '@' | 'b' | 'B' | 'p' | 'P'))
        {
            return Ok(false);
        }
        let w = self.word()?;
        let pref = w == "@prefix" || w.eq_ignore_ascii_case("prefix");
        if !(pref || w == "@base" || w.eq_ignore_ascii_case("base")) {
            self.c = start;
            return Ok(false);
        }
        self.ws();
        let p = if pref {
            let loc = self.c.at();
            let p = self
                .word()?
                .strip_suffix(':')
                .filter(|s| prefix(s))
                .ok_or_else(|| loc.syntax("invalid prefix declaration"))?;
            self.ws();
            Some(p)
        } else {
            None
        };
        let iri = self.iri_ref()?;
        if let Some(p) = p {
            if self.prefixes.len() >= 64 && !self.prefixes.contains_key(p) {
                return Err(start.at().limit("prefix count"));
            }
            self.prefixes.insert(p.into(), iri);
        } else {
            self.base = Some(iri);
        }
        if w.starts_with('@') {
            self.ws();
            self.require_token(".")?;
        }
        Ok(true)
    }
    fn nt(&mut self) -> Result<()> {
        while self.c.peek().is_some() {
            self.horizontal();
            if !matches!(self.c.peek(), None | Some('\r' | '\n' | '#')) {
                let at = self.c.at();
                let subject = self.term(true)?;
                self.horizontal();
                let predicate = self.iri(false)?;
                self.horizontal();
                let start = self.c.at();
                let object = self.term(false)?;
                let object_at = self.c.eaten(start);
                self.horizontal();
                self.require_token(".")?;
                self.graph
                    .push(&subject, &predicate, object, self.c.eaten(at), object_at)?;
                self.horizontal();
            }
            self.comment();
            if self.c.peek().is_some()
                && !(self.c.take("\r\n") || self.c.take("\r") || self.c.take("\n"))
            {
                return Err(self.c.at().syntax("expected end of N-Triples line"));
            }
        }
        Ok(())
    }
    fn ttl(&mut self) -> Result<()> {
        loop {
            self.ws();
            if self.c.peek().is_none() {
                break;
            }
            if self.directive()? {
                continue;
            }
            let at = self.c.at();
            let subject = self.term(true)?;
            loop {
                self.ws();
                let p = self.iri(true)?;
                loop {
                    self.ws();
                    let start = self.c.at();
                    let obj = self.term(false)?;
                    self.graph
                        .push(&subject, &p, obj, self.c.eaten(at), self.c.eaten(start))?;
                    self.ws();
                    if !self.c.take(",") {
                        break;
                    }
                }
                if !self.c.take(";") {
                    break;
                }
                self.ws();
                while self.c.take(";") {
                    self.ws();
                }
                if self.c.peek() == Some('.') {
                    break;
                }
            }
            self.require_token(".")?;
        }
        Ok(())
    }
}

pub(super) fn document(s: &str, format: Format, base: Option<&str>) -> Result<Vec<Statement>> {
    let mut p = Parser::new(s, format, base);
    match format {
        Format::Turtle => p.ttl()?,
        _ => p.nt()?,
    };
    Ok(p.graph.rows)
}

pub(super) fn single_term(
    s: &str,
    base: Option<&str>,
    prefixes: &BTreeMap<String, String>,
) -> Result<Term> {
    if s.len() > MAX_DOCUMENT || prefixes.len() > 64 {
        return Err(super::START.limit("term input size"));
    }
    let mut p = Parser::new(s, Format::Turtle, base);
    if let Some(b) = base {
        resolve_iri(b, None).map_err(|e| super::START.syntax(e))?;
    }
    for (k, v) in prefixes {
        if !prefix(k) {
            return Err(super::START.syntax("invalid prefix"));
        }
        resolve_iri(v, None).map_err(|e| super::START.syntax(e))?;
    }
    p.prefixes = prefixes.clone();
    p.ws();
    let term = p.term(false)?;
    p.ws();
    if p.c.peek().is_some() {
        return Err(p.c.at().syntax("trailing term input"));
    }
    Ok(term)
}
