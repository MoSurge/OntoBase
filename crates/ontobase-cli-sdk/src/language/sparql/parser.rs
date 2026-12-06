use super::{
    lex::{self, Token},
    *,
};
use std::collections::BTreeSet;

const RDF_TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
pub fn parse(src: &str) -> Result<Query> {
    let mut p = Parser {
        src,
        tokens: lex::scan(src)?,
        i: 0,
        base: None,
        prefixes: BTreeMap::new(),
        vars: BTreeSet::new(),
        bgp: 0,
        blanks: BTreeMap::new(),
        atoms: 0,
        unions: 0,
    };
    p.query()
}
struct Parser<'a> {
    src: &'a str,
    tokens: Vec<Token<'a>>,
    i: usize,
    base: Option<String>,
    prefixes: BTreeMap<String, String>,
    vars: BTreeSet<String>,
    bgp: usize,
    blanks: BTreeMap<String, usize>,
    atoms: usize,
    unions: usize,
}
impl<'a> Parser<'a> {
    fn peek(&self) -> &'a str {
        self.tokens.get(self.i).map_or("", |t| t.text)
    }
    fn error(&self, code: &'static str, msg: &str) -> Diagnostic {
        let i = self.tokens.get(self.i).map_or(self.src.len(), |t| t.start);
        Diagnostic::at(self.src, i, i + self.peek().len(), code, msg)
    }
    fn syntax(&self, msg: &str) -> Diagnostic {
        let token = self.peek();
        if [
            "SERVICE",
            "GRAPH",
            "FROM",
            "SELECT",
            "INSERT",
            "DELETE",
            "LOAD",
            "CLEAR",
            "WITH",
            "CREATE",
            "DROP",
            "MOVE",
            "COPY",
            "ADD",
            "DESCRIBE",
            "COUNT",
            "SUM",
            "AVG",
            "MIN",
            "MAX",
            "GROUP",
            "HAVING",
            "VALUES",
            "BIND",
            "MINUS",
            "EXISTS",
            "SAMPLE",
            "GROUP_CONCAT",
        ]
        .iter()
        .any(|k| token.eq_ignore_ascii_case(k))
        {
            return self.error("UnsupportedFeature", token);
        }
        self.error("SyntaxError", msg)
    }
    fn take(&mut self) -> Result<Token<'a>> {
        let t = self
            .tokens
            .get(self.i)
            .copied()
            .ok_or_else(|| self.syntax("unexpected end of query"))?;
        self.i += 1;
        Ok(t)
    }
    fn eat(&mut self, k: &str) -> bool {
        if self.peek().eq_ignore_ascii_case(k) {
            self.i += 1;
            true
        } else {
            false
        }
    }
    fn need(&mut self, k: &str) -> Result<()> {
        if self.eat(k) {
            Ok(())
        } else {
            Err(self.syntax(k))
        }
    }
    fn bound(&self, ok: bool, label: &str) -> Result<()> {
        if ok {
            Ok(())
        } else {
            Err(self.error("BudgetExceeded", label))
        }
    }
    fn iri_ref(&mut self) -> Result<String> {
        let t = self.peek();
        if !(t.starts_with('<') && t.ends_with('>')) {
            return Err(self.syntax("IRI reference"));
        }
        let v = self.term()?;
        if let Term::Iri(s) = v {
            Ok(s)
        } else {
            Err(self.syntax("IRI reference"))
        }
    }
    fn query(&mut self) -> Result<Query> {
        while self.eat("PREFIX") || self.eat("BASE") {
            if self.tokens[self.i - 1].text.eq_ignore_ascii_case("BASE") {
                self.base = Some(self.iri_ref()?);
            } else {
                let p = self
                    .peek()
                    .strip_suffix(':')
                    .ok_or_else(|| self.syntax("prefix name"))?
                    .to_owned();
                if !p.is_empty()
                    && (!p.chars().next().is_some_and(char::is_alphabetic)
                        || p.ends_with('.')
                        || !p
                            .chars()
                            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.')))
                {
                    return Err(self.syntax("prefix name"));
                }
                self.take()?;
                let iri = self.iri_ref()?;
                self.prefixes.insert(p, iri);
                self.bound(self.prefixes.len() <= 64, "prefixes")?;
            }
        }
        let form = if self.eat("SELECT") {
            let distinct = self.eat("DISTINCT");
            if self.eat("(") {
                return Err(self.error("UnsupportedFeature", self.peek()));
            }
            let fields = if self.eat("*") {
                None
            } else {
                let mut v = vec![self.variable()?];
                while self.peek().starts_with(['?', '$']) {
                    let n = self.variable()?;
                    if v.contains(&n) {
                        return Err(self.syntax("duplicate projection"));
                    }
                    v.push(n);
                }
                Some(v)
            };
            Form::Select { fields, distinct }
        } else if self.eat("ASK") {
            Form::Ask
        } else if self.eat("CONSTRUCT") {
            self.need("{")?;
            let mut patterns = Vec::new();
            while !self.eat("}") {
                let pattern = self.pattern(true)?;
                patterns.push(pattern);
                self.bound(patterns.len() <= 256, "construct templates")?;
                if !self.eat(".") {
                    self.need("}")?;
                    break;
                }
            }
            Form::Construct(patterns)
        } else {
            return Err(self.syntax("read-only query form"));
        };
        self.eat("WHERE");
        let body = self.group(1, 0)?;
        let mut order = Vec::new();
        let mut limit = None;
        let mut offset = None;
        if !matches!(form, Form::Ask) {
            if self.eat("ORDER") {
                self.need("BY")?;
                loop {
                    if self.peek().starts_with(['?', '$']) {
                        order.push((self.variable()?, false));
                    } else if self.eat("DESC") || self.eat("ASC") {
                        let descending = self.tokens[self.i - 1].text.eq_ignore_ascii_case("DESC");
                        self.need("(")?;
                        order.push((self.variable()?, descending));
                        self.need(")")?;
                    } else {
                        break;
                    }
                }
                if order.is_empty() {
                    return Err(self.syntax("ordering key"));
                }
            }
            for _ in 0..2 {
                if limit.is_none() && self.eat("LIMIT") {
                    limit = Some(self.uint(100_000)?);
                } else if offset.is_none() && self.eat("OFFSET") {
                    offset = Some(self.uint(100_000)?);
                } else {
                    break;
                }
            }
        }
        if self.i != self.tokens.len() {
            return Err(self.syntax("end of query"));
        }
        Ok(Query {
            form,
            body,
            order,
            offset: offset.unwrap_or(0),
            limit,
        })
    }
    fn uint(&mut self, max: usize) -> Result<usize> {
        let n = self.peek();
        if n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit()) {
            return Err(self.syntax("unsigned decimal constant"));
        }
        let n = n
            .parse::<usize>()
            .ok()
            .filter(|n| *n <= max)
            .ok_or_else(|| self.error("BudgetExceeded", "integer bound"))?;
        self.i += 1;
        Ok(n)
    }
    fn group(&mut self, depth: usize, optional: usize) -> Result<Group> {
        self.bound(depth <= 32 && optional <= 4, "group nesting")?;
        self.need("{")?;
        let mut g = Group::default();
        let mut in_bgp = false;
        let mut separator = false;
        let mut atoms = 0;
        while !self.eat("}") {
            if self.eat("FILTER") {
                self.need("(")?;
                g.filters.push(self.expr(0, depth + 1)?);
                self.need(")")?;
                in_bgp = false;
            } else if self.eat("OPTIONAL") {
                g.ops
                    .push(Operation::Optional(self.group(depth + 1, optional + 1)?));
                in_bgp = false;
            } else if self.peek() == "{" {
                let mut arms = vec![self.group(depth + 1, optional)?];
                while self.eat("UNION") {
                    self.unions += 1;
                    self.bound(self.unions < 8, "UNION branches")?;
                    arms.push(self.group(depth + 1, optional)?);
                }
                g.ops.push(Operation::Alternatives(arms));
                in_bgp = false;
            } else {
                if !in_bgp {
                    self.bgp += 1;
                    atoms = 0;
                } else if !separator {
                    return Err(self.syntax("dot between triple patterns"));
                }
                let p = self.pattern(false)?;
                atoms += if matches!(p.p, Path::Sequence(..)) {
                    2
                } else {
                    1
                };
                self.bound(atoms <= 64, "basic graph pattern")?;
                self.atoms += 1;
                self.bound(self.atoms <= 256, "patterns")?;
                g.ops.push(Operation::Pattern(p));
                in_bgp = true;
            }
            separator = self.eat(".");
        }
        Ok(g)
    }
    fn term(&mut self) -> Result<Term> {
        let pos = self.i;
        let head = self.take()?;
        let mut end = head.start + head.text.len();
        if head.text.starts_with(['\'', '"']) && self.eat("^^") {
            let dt = self.take()?;
            end = dt.start + dt.text.len();
        }
        crate::rdf::parse_term(
            &self.src[head.start..end],
            self.base.as_deref(),
            &self.prefixes,
        )
        .map_err(|e| {
            let start = head.start + e.span.start;
            let end = head.start + e.span.end;
            if head
                .text
                .bytes()
                .next()
                .is_some_and(|b| b.is_ascii_alphabetic())
                && !head.text.contains(':')
            {
                self.i = pos;
                self.syntax("RDF term")
            } else {
                Diagnostic::at(self.src, start, end, e.code, e.message)
            }
        })
    }
    fn variable(&mut self) -> Result<String> {
        let raw = self.peek();
        let name = raw
            .strip_prefix(['?', '$'])
            .ok_or_else(|| self.syntax("variable"))?;
        let alpha = |c: char| c == '_' || c.is_alphabetic() || c.is_ascii_digit();
        if !name.chars().next().is_some_and(alpha)
            || !name.chars().all(|c| {
                alpha(c)
                    || c == '\u{b7}'
                    || ('\u{300}'..='\u{36f}').contains(&c)
                    || ('\u{203f}'..='\u{2040}').contains(&c)
            })
        {
            return Err(self.syntax("invalid variable"));
        }
        self.vars.insert(name.into());
        self.bound(self.vars.len() <= 64, "variables")?;
        self.i += 1;
        Ok(name.into())
    }
    fn slot(&mut self, template: bool) -> Result<Slot> {
        if self.peek().starts_with(['?', '$']) {
            return self.variable().map(Slot::Var);
        }
        let t = self.term()?;
        if let Term::Blank(ref name) = t {
            if template {
                return Err(self.error("UnsupportedFeature", "template blank node"));
            }
            if self
                .blanks
                .insert(name.clone(), self.bgp)
                .is_some_and(|id| id != self.bgp)
            {
                return Err(self.syntax("blank label reused across patterns"));
            }
            return Ok(Slot::Var(format!("\0{}:{name}", self.bgp)));
        }
        Ok(Slot::Constant(t))
    }
    fn step(&mut self, template: bool) -> Result<Step> {
        let inverse = !template && self.eat("^");
        let pred = if self.peek() == "a" {
            self.i += 1;
            Slot::Constant(Term::Iri(RDF_TYPE.into()))
        } else {
            self.slot(template)?
        };
        if matches!(pred,Slot::Constant(ref v) if !matches!(v,Term::Iri(_))) {
            return Err(self.syntax("predicate IRI"));
        }
        if inverse && matches!(pred, Slot::Var(_)) {
            return Err(self.syntax("constant path predicate"));
        }
        Ok(Step { pred, inverse })
    }
    fn pattern(&mut self, template: bool) -> Result<Pattern> {
        let s = self.slot(template)?;
        if matches!(s, Slot::Constant(Term::Literal { .. })) {
            return Err(self.syntax("subject"));
        }
        let head = self.step(template)?;
        let p = if !template && self.eat("/") {
            let second = self.step(false)?;
            if matches!(head.pred, Slot::Var(_)) || matches!(second.pred, Slot::Var(_)) {
                return Err(self.syntax("constant path predicate"));
            }
            Path::Sequence(head, second)
        } else if !template && self.eat("{") {
            if matches!(head.pred, Slot::Var(_)) {
                return Err(self.syntax("constant path predicate"));
            }
            let bounds = |p: &mut Self| {
                let text = p.peek();
                if !text.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(p.error("UnsupportedFeature", "variable or unbounded path"));
                }
                let n = text
                    .parse::<u8>()
                    .ok()
                    .filter(|x| *x <= 8)
                    .ok_or_else(|| p.error("UnsupportedFeature", "path bound exceeds eight"))?;
                p.i += 1;
                Ok(n)
            };
            let m = bounds(self)?;
            self.need(",")?;
            let n = bounds(self)?;
            if m > n {
                return Err(self.syntax("descending path bounds"));
            }
            self.need("}")?;
            Path::Repeat(head, m, n)
        } else {
            Path::Edge(head)
        };
        if ["*", "+", "/", "|", "?"].contains(&self.peek()) {
            return Err(self.error("UnsupportedFeature", "property path"));
        }
        let o = self.slot(template)?;
        Ok(Pattern { s, p, o })
    }
    fn expr(&mut self, level: usize, depth: usize) -> Result<Expr> {
        self.bound(depth <= 32, "FILTER nesting")?;
        if level < 3 {
            let mut lhs = self.expr(level + 1, depth)?;
            let ops: &[&str] = match level {
                0 => &["||"],
                1 => &["&&"],
                _ => &["=", "!=", "<", "<=", ">", ">="],
            };
            let mut count = 0;
            while ops.contains(&self.peek()) {
                count += 1;
                self.bound(count <= 32, "FILTER operations")?;
                let op = self.take()?.text.to_owned();
                let rhs = self.expr(level + 1, depth)?;
                lhs = Expr::Binary(op, Box::new(lhs), Box::new(rhs));
                if level == 2 {
                    break;
                }
            }
            Ok(lhs)
        } else if self.eat("!") {
            Ok(Expr::Not(Box::new(self.expr(3, depth + 1)?)))
        } else if self.eat("(") {
            let e = self.expr(0, depth + 1)?;
            self.need(")")?;
            Ok(e)
        } else if [
            "BOUND",
            "ISIRI",
            "ISBLANK",
            "ISLITERAL",
            "ISNUMERIC",
            "DATATYPE",
            "STR",
            "REGEX",
        ]
        .iter()
        .any(|s| self.peek().eq_ignore_ascii_case(s))
        {
            let name = self.take()?.text.to_ascii_uppercase();
            self.need("(")?;
            let e = if name == "BOUND" {
                Expr::Slot(Slot::Var(self.variable()?))
            } else {
                self.expr(0, depth + 1)?
            };
            if name == "REGEX" {
                self.need(",")?;
                let pattern_token = self.i;
                let t = self.term()?;
                let Term::Literal { lexical, datatype } = t else {
                    return Err(self.syntax("constant pattern"));
                };
                if !datatype.ends_with("#string") {
                    return Err(self.syntax("string pattern"));
                }
                let ci = if self.eat(",") {
                    match self.term()? {
                        Term::Literal { lexical, datatype }
                            if datatype == "http://www.w3.org/2001/XMLSchema#string"
                                && (lexical == "i" || lexical.is_empty()) =>
                        {
                            lexical == "i"
                        }
                        _ => return Err(self.error("UnsupportedFeature", "REGEX flags")),
                    }
                } else {
                    false
                };
                self.need(")")?;
                let rx = compile_regex(&lexical, ci).ok_or_else(|| {
                    let t = self.tokens[pattern_token];
                    Diagnostic::at(
                        self.src,
                        t.start,
                        t.start + t.text.len(),
                        "UnsupportedFeature",
                        "REGEX pattern",
                    )
                })?;
                Ok(Expr::Regex(Box::new(e), rx, lexical.len(), ci))
            } else {
                self.need(")")?;
                Ok(Expr::Call(name, Box::new(e)))
            }
        } else {
            Ok(Expr::Slot(self.slot(true)?))
        }
    }
}
fn compile_regex(pat: &str, ci: bool) -> Option<regex::Regex> {
    if pat.len() > 256 || ci && !pat.is_ascii() {
        return None;
    }
    let mut group = false;
    let mut class = false;
    let mut escaped = false;
    for c in pat.chars() {
        if escaped {
            if !r"\.[]()|?+*^$-".contains(c) {
                return None;
            }
            escaped = false;
            group = false;
            continue;
        }
        if group && c == '?' || matches!(c, '{' | '}') {
            return None;
        }
        if class && (!c.is_ascii_alphanumeric() && !matches!(c, '-' | ']' | ' ' | '_')) {
            return None;
        }
        if class && c == '[' {
            return None;
        }
        if c == '[' {
            class = true;
        }
        if c == ']' {
            class = false;
        }
        group = c == '(';
        escaped = c == '\\';
    }
    if pat.contains("--") || pat.contains("&&") || pat.contains("~~") {
        return None;
    }
    regex::RegexBuilder::new(pat)
        .case_insensitive(ci)
        .size_limit(65536)
        .dfa_size_limit(65536)
        .build()
        .ok()
}
