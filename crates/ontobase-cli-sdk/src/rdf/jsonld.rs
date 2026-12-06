use super::{
    Builder, Cursor, MAX_IRI, MAX_MEMORY, MAX_TERM, RDF_TYPE, RdfError, Span, Statement, Term, XSD,
    resolve_iri, turtle::blank_label,
};
use std::collections::BTreeMap;

type Result<T> = std::result::Result<T, RdfError>;
type Obj = BTreeMap<String, (Span, Node)>;
struct Node {
    value: Json,
    at: Span,
}
enum Json {
    String(String),
    Array(Vec<Node>),
    Object(Obj),
    Bool(bool),
    Number(String),
    Null,
}
impl Node {
    fn object(&self) -> Result<&Obj> {
        match &self.value {
            Json::Object(v) => Ok(v),
            _ => Err(self.at.syntax("JSON-LD object required")),
        }
    }
    fn string(&self) -> Result<&str> {
        match &self.value {
            Json::String(v) => Ok(v),
            _ => Err(self.at.syntax("JSON-LD string required")),
        }
    }
    fn items(&self) -> &[Node] {
        match &self.value {
            Json::Array(v) => v,
            _ => std::slice::from_ref(self),
        }
    }
}
fn field<'a>(obj: &'a Obj, key: &str) -> Option<&'a Node> {
    obj.get(key).map(|(_, v)| v)
}
fn only(obj: &Obj, keys: &[&str]) -> Result<()> {
    for (k, (at, _)) in obj {
        if !keys.contains(&k.as_str()) {
            return Err(at.unsupported("JSON-LD object member"));
        }
    }
    Ok(())
}

struct Reader<'a> {
    c: Cursor<'a>,
    memory: usize,
}
impl Reader<'_> {
    fn ws(&mut self) {
        while matches!(self.c.peek(), Some(' ' | '\r' | '\t' | '\n')) {
            self.c.next();
        }
    }
    fn charge(&mut self, n: usize) -> Result<()> {
        self.memory = self
            .memory
            .checked_add(n)
            .filter(|n| *n <= MAX_MEMORY)
            .ok_or_else(|| self.c.at().limit("JSON tree bytes"))?;
        Ok(())
    }
    fn string(&mut self, limit: usize) -> Result<String> {
        let at = self.c.at();
        if !self.c.take("\"") {
            return Err(at.syntax("JSON string required"));
        }
        let mut n = 0;
        loop {
            match self.c.next() {
                None => return Err(at.syntax("unterminated JSON string")),
                Some('"') => break,
                Some('\\') => {
                    self.c
                        .next()
                        .ok_or_else(|| at.syntax("unterminated JSON escape"))?;
                }
                Some(c) if c < ' ' => {
                    return Err(self.c.at().syntax("control character in JSON string"));
                }
                _ => {}
            }
            n += 1;
            if n > 6 * limit || self.c.pos - at.start > 6 * limit + 2 {
                return Err(at.limit("JSON string bytes"));
            }
        }
        let chunk = &self.c.input[at.start..self.c.pos];
        let s: String =
            serde_json::from_str(chunk).map_err(|_| at.syntax("invalid JSON string escape"))?;
        if s.len() > limit {
            return Err(at.limit("JSON string bytes"));
        }
        self.charge(s.len())?;
        Ok(s)
    }
    fn value(&mut self, depth: usize) -> Result<Node> {
        self.ws();
        let at = self.c.at();
        if depth > 32 {
            return Err(at.limit("JSON nesting depth"));
        }
        self.charge(192)?;
        let value =
            match self.c.peek() {
                Some('"') => Json::String(self.string(MAX_TERM)?),
                Some('[') => {
                    self.c.next();
                    self.ws();
                    let mut a = Vec::new();
                    if !self.c.take("]") {
                        loop {
                            a.push(self.value(depth + 1)?);
                            self.ws();
                            if self.c.take("]") {
                                break;
                            }
                            if !self.c.take(",") {
                                return Err(self.c.at().syntax("expected array separator"));
                            }
                        }
                    }
                    Json::Array(a)
                }
                Some('{') => {
                    self.c.next();
                    self.ws();
                    let mut m = BTreeMap::new();
                    if !self.c.take("}") {
                        loop {
                            self.ws();
                            let key_at = self.c.at();
                            let key = self.string(MAX_IRI)?;
                            if m.contains_key(&key) {
                                return Err(self.c.eaten(key_at).syntax("duplicate JSON key"));
                            }
                            self.ws();
                            if !self.c.take(":") {
                                return Err(self.c.at().syntax("expected colon"));
                            }
                            let val = self.value(depth + 1)?;
                            m.insert(key, (key_at, val));
                            self.ws();
                            if self.c.take("}") {
                                break;
                            }
                            if !self.c.take(",") {
                                return Err(self.c.at().syntax("expected object separator"));
                            }
                        }
                    }
                    Json::Object(m)
                }
                Some('t') if self.c.take("true") => Json::Bool(true),
                Some('f') if self.c.take("false") => Json::Bool(false),
                Some('n') if self.c.take("null") => Json::Null,
                Some('-' | '0'..='9') => {
                    while self.c.peek().is_some_and(|c| {
                        c.is_ascii_digit() || matches!(c, '-' | '+' | '.' | 'e' | 'E')
                    }) {
                        self.c.next();
                        if self.c.pos - at.start > 64 {
                            return Err(at.limit("JSON number bytes"));
                        }
                    }
                    let s = &self.c.input[at.start..self.c.pos];
                    serde_json::from_str::<serde_json::Number>(s)
                        .map_err(|_| at.syntax("invalid JSON number"))?;
                    Json::Number(s.into())
                }
                _ => return Err(at.syntax("expected JSON value")),
            };
        Ok(Node {
            value,
            at: self.c.eaten(at),
        })
    }
}

#[derive(Default)]
struct Context {
    terms: BTreeMap<String, (String, bool)>,
    base: Option<String>,
    vocab: Option<String>,
}
impl Context {
    fn new(input: Option<&Node>, base: Option<&str>) -> Result<Self> {
        let mut ctx = Self {
            base: base.map(str::to_owned),
            ..Default::default()
        };
        let Some(input) = input else { return Ok(ctx) };
        let obj = input
            .object()
            .map_err(|_| input.at.unsupported("remote or composite JSON-LD context"))?;
        for (key, (at, def)) in obj {
            let absolute = |n: &Node| resolve_iri(n.string()?, None).map_err(|e| n.at.syntax(e));
            match key.as_str() {
                "@base" => ctx.base = Some(absolute(def)?),
                "@vocab" => ctx.vocab = Some(absolute(def)?),
                "@version" => {
                    if !matches!(&def.value,Json::Number(n) if n=="1.1") {
                        return Err(def.at.unsupported("JSON-LD version"));
                    }
                }
                s if !s.starts_with('@')
                    && s.bytes()
                        .next()
                        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
                    && s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')) =>
                {
                    if ctx.terms.len() >= 64 {
                        return Err(at.limit("context term count"));
                    }
                    let (iri, prefix) = if let Json::Object(d) = &def.value {
                        only(d, &["@id", "@prefix"])?;
                        if !matches!(
                            field(d, "@prefix").map(|v| &v.value),
                            Some(Json::Bool(true))
                        ) {
                            return Err(def.at.unsupported("complex term definition"));
                        }
                        (
                            absolute(
                                field(d, "@id").ok_or_else(|| def.at.syntax("missing term IRI"))?,
                            )?,
                            true,
                        )
                    } else {
                        let iri = absolute(def)?;
                        let prefix = iri.ends_with([':', '/', '?', '#', '[', ']', '@']);
                        (iri, prefix)
                    };
                    ctx.terms.insert(key.clone(), (iri, prefix));
                }
                _ => return Err(at.unsupported("JSON-LD context keyword or term")),
            }
        }
        // Declarations are absolute IRIs. Expanding through another declared
        // prefix would require the general recursive context algorithm.
        if ctx.terms.values().any(|(iri, _)| {
            iri.split_once(':').is_some_and(|(p, rest)| {
                !rest.starts_with("//") && ctx.terms.get(p).is_some_and(|(_, prefix)| *prefix)
            })
        }) {
            return Err(input
                .at
                .unsupported("recursive or compact context definition"));
        }
        Ok(ctx)
    }
    fn iri(&self, s: &str, vocab: bool, at: Span) -> Result<String> {
        if s.starts_with(['@', '_']) && (s.starts_with('@') || s.starts_with("_:")) {
            return Err(at.syntax("IRI required"));
        }
        if vocab && let Some((iri, _)) = self.terms.get(s) {
            return Ok(iri.clone());
        }
        if let Some((p, rest)) = s.split_once(':') {
            if !rest.starts_with("//")
                && let Some((ns, true)) = self.terms.get(p)
            {
                if ns.len() + rest.len() > MAX_IRI {
                    return Err(at.limit("expanded IRI bytes"));
                }
                return resolve_iri(&format!("{ns}{rest}"), None).map_err(|e| at.syntax(e));
            }
            return resolve_iri(s, None).map_err(|e| at.syntax(e));
        }
        if vocab && let Some(ns) = &self.vocab {
            if ns.len() + s.len() > MAX_IRI {
                return Err(at.limit("expanded IRI bytes"));
            }
            return resolve_iri(&format!("{ns}{s}"), None).map_err(|e| at.syntax(e));
        }
        if vocab {
            return Err(at.syntax("unmapped vocabulary term"));
        }
        resolve_iri(s, self.base.as_deref()).map_err(|e| at.syntax(e))
    }
    fn resource(&self, n: &Node, g: &mut Builder) -> Result<Term> {
        let s = n.string()?;
        if let Some(b) = s.strip_prefix("_:") {
            if !blank_label(b) {
                return Err(n.at.syntax("invalid blank node label"));
            }
            g.blank(Some(b), n.at)
        } else {
            Ok(Term::Iri(self.iri(s, false, n.at)?))
        }
    }
    fn term(&self, n: &Node, g: &mut Builder) -> Result<Term> {
        let (lexical, datatype) = match &n.value {
            Json::String(s) => (s.clone(), format!("{XSD}string")),
            Json::Bool(b) => (b.to_string(), format!("{XSD}boolean")),
            Json::Object(obj) if obj.contains_key("@id") => {
                only(obj, &["@id"])?;
                return self.resource(&obj["@id"].1, g);
            }
            Json::Object(obj) => {
                only(obj, &["@value", "@type"])?;
                let v = field(obj, "@value")
                    .ok_or_else(|| n.at.syntax("missing literal value"))?
                    .string()?;
                let ty = match field(obj, "@type") {
                    Some(t) => self.iri(t.string()?, true, t.at)?,
                    None => format!("{XSD}string"),
                };
                (v.into(), ty)
            }
            _ => return Err(n.at.unsupported("JSON-LD property value")),
        };
        Ok(Term::Literal { lexical, datatype })
    }
    fn node(&self, n: &Node, g: &mut Builder, local: bool) -> Result<()> {
        let obj = n.object()?;
        let subject = match field(obj, "@id") {
            Some(id) => self.resource(id, g)?,
            None => g.blank(None, n.at)?,
        };
        for (key, (at, v)) in obj {
            match key.as_str() {
                "@id" => {}
                "@context" if local => {}
                "@type" => {
                    for t in v.items() {
                        let class = self.iri(t.string()?, true, t.at)?;
                        g.push(&subject, RDF_TYPE, Term::Iri(class), t.at, t.at)?;
                    }
                }
                k if !k.starts_with('@') => {
                    let p = self.iri(k, true, *at)?;
                    for item in v.items() {
                        let obj = self.term(item, g)?;
                        g.push(&subject, &p, obj, item.at, item.at)?;
                    }
                }
                _ => return Err(at.unsupported("JSON-LD node keyword")),
            }
        }
        Ok(())
    }
}

pub(super) fn document(s: &str, base: Option<&str>) -> Result<Vec<Statement>> {
    let mut r = Reader {
        c: Cursor::new(s),
        memory: 0,
    };
    let n = r.value(1)?;
    r.ws();
    if r.c.peek().is_some() {
        return Err(r.c.at().syntax("trailing JSON input"));
    }
    let mut g = Builder::new();
    g.charge(r.memory, n.at)?;
    if let Json::Object(obj) = &n.value
        && let Some(graph) = field(obj, "@graph")
    {
        only(obj, &["@context", "@graph"])?;
        let ctx = Context::new(field(obj, "@context"), base)?;
        let Json::Array(nodes) = &graph.value else {
            return Err(graph.at.syntax("default graph must be an array"));
        };
        for n in nodes {
            ctx.node(n, &mut g, false)?;
        }
    } else {
        let mut definitions = 0usize;
        for n in n.items() {
            let obj = n.object()?;
            let ctx = Context::new(field(obj, "@context"), base)?;
            definitions += ctx.terms.len();
            if definitions > 64 {
                return Err(n.at.limit("JSON-LD document context term count"));
            }
            ctx.node(n, &mut g, true)?;
        }
    }
    Ok(g.rows)
}
