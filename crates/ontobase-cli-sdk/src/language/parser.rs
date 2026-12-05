use super::{Dialect, LanguageError, Result, Span};

#[derive(Clone, Copy, Debug)]
pub(super) struct Name<'a> {
    pub text: &'a str,
    pub span: Span,
}

#[derive(Clone, Copy, Debug)]
enum Token<'a> {
    Word(&'a str),
    Number(&'a str),
    Symbol(&'a str),
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Element<'a> {
    pub id: usize,
    pub name: Option<Name<'a>>,
    pub label: Option<Name<'a>>,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Edge<'a> {
    pub name: Option<Name<'a>>,
    pub label: Name<'a>,
    pub from: usize,
    pub to: usize,
    pub bounds: Option<(u8, u8, Span)>,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Field<'a> {
    pub name: Name<'a>,
    pub property: Option<Name<'a>>,
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Operand<'a> {
    Field(Field<'a>),
    Param(Name<'a>),
}

pub(super) struct Statement<'a> {
    pub nodes: Vec<Element<'a>>,
    pub edges: Vec<Edge<'a>>,
    pub conditions: Vec<(Operand<'a>, Operand<'a>)>,
    pub fields: Vec<(Field<'a>, Name<'a>)>,
    pub order: Vec<(Name<'a>, bool)>,
    pub limit: Option<usize>,
}

struct Parser<'a> {
    dialect: Dialect,
    tokens: Vec<(Token<'a>, Span)>,
    index: usize,
    end: usize,
}

const MAX_TOKENS: usize = 4096;
const MAX_NESTING: usize = 32;

fn tokenize(d: Dialect, input: &str) -> Result<Vec<(Token<'_>, Span)>> {
    if input.len() > 64 * 1024 {
        return Err(LanguageError::budget(d, "statement bytes"));
    }
    let mut result = Vec::new();
    let mut offset = 0;
    let mut depth = 0usize;
    let bytes = input.as_bytes();
    while let Some(&byte) = bytes.get(offset) {
        let start = offset;
        offset += 1;
        if byte.is_ascii_whitespace() {
            continue;
        }
        let first = input[start..]
            .chars()
            .next()
            .ok_or_else(|| LanguageError::internal(d))?;
        let token = if first.is_alphabetic() || first == '_' {
            offset = start + first.len_utf8();
            for c in input[offset..].chars() {
                if !c.is_alphanumeric() && c != '_' {
                    break;
                }
                offset += c.len_utf8();
            }
            Token::Word(&input[start..offset])
        } else if byte.is_ascii_digit() {
            while bytes.get(offset).is_some_and(u8::is_ascii_digit) {
                offset += 1;
            }
            Token::Number(&input[start..offset])
        } else {
            if !byte.is_ascii() {
                let len = input[start..].chars().next().map_or(1, char::len_utf8);
                return Err(LanguageError::unsupported(
                    d,
                    Span::new(start, start + len),
                    "unsupported punctuation",
                ));
            }
            if matches!(byte, b'(' | b'[') {
                depth += 1;
                if depth > MAX_NESTING {
                    return Err(LanguageError::budget(d, "nesting depth"));
                }
            } else if matches!(byte, b')' | b']') {
                depth = depth.saturating_sub(1);
            }
            if matches!(
                (byte, bytes.get(offset)),
                (b'-', Some(b'>')) | (b'<', Some(b'-'))
            ) {
                offset += 1;
            }
            Token::Symbol(&input[start..offset])
        };
        if result.len() >= MAX_TOKENS {
            return Err(LanguageError::budget(d, "lexical tokens"));
        }
        result.push((token, Span::new(start, offset)));
    }
    Ok(result)
}

pub(super) fn parse(dialect: Dialect, input: &str) -> Result<Statement<'_>> {
    let mut p = Parser {
        dialect,
        tokens: tokenize(dialect, input)?,
        index: 0,
        end: input.len(),
    };
    let mut outer = Vec::new();
    if dialect == Dialect::Pgq {
        p.expect("SELECT")?;
        if !p.take("*") {
            loop {
                let column = p.name()?;
                if p.peek("(") {
                    return Err(LanguageError::unsupported(
                        dialect,
                        column.span,
                        "function or aggregate",
                    ));
                }
                let alias = if p.take("AS") { p.name()? } else { column };
                outer.push((column, alias));
                if !p.take(",") {
                    break;
                }
            }
        }
        p.expect("FROM")?;
        p.expect("GRAPH_TABLE")?;
        p.expect("(")?;
        let graph = p.name()?;
        if !graph.text.eq_ignore_ascii_case("g") {
            return Err(LanguageError::binding(
                dialect,
                graph.span,
                "unknown session graph",
            ));
        }
    }
    p.expect("MATCH")?;
    let mut stmt = Statement {
        nodes: vec![],
        edges: vec![],
        conditions: vec![],
        fields: vec![],
        order: vec![],
        limit: None,
    };
    loop {
        p.pattern(&mut stmt)?;
        if !p.take(",") {
            break;
        }
    }
    if p.take("WHERE") {
        p.conditions(&mut stmt)?;
    }
    if dialect == Dialect::Pgq {
        p.expect("COLUMNS")?;
        p.expect("(")?;
    } else {
        p.expect("RETURN")?;
    }
    loop {
        let field = p.field()?;
        let alias = if p.take("AS") {
            p.name()?
        } else {
            field.property.unwrap_or(field.name)
        };
        if stmt.fields.iter().any(|(_, n)| n.text == alias.text) {
            return Err(LanguageError::binding(
                dialect,
                alias.span,
                "duplicate projection alias",
            ));
        }
        stmt.fields.push((field, alias));
        if !p.take(",") {
            break;
        }
    }
    if dialect == Dialect::Pgq {
        p.expect(")")?;
        p.expect(")")?;
        if p.take("WHERE") {
            let first = stmt.conditions.len();
            p.conditions(&mut stmt)?;
            for (left, right) in &mut stmt.conditions[first..] {
                for operand in [left, right] {
                    if let Operand::Field(field) = operand {
                        let column = stmt
                            .fields
                            .iter()
                            .find(|(_, alias)| alias.text == field.name.text);
                        if field.property.is_some() || column.is_none() {
                            return Err(LanguageError::binding(
                                dialect,
                                field.name.span,
                                "outer WHERE requires a GRAPH_TABLE column",
                            ));
                        }
                        if let Some((source, _)) = column {
                            *field = *source;
                        }
                    }
                }
            }
        }
        if !outer.is_empty() {
            let mut fields = Vec::new();
            for (name, alias) in outer {
                let (field, _) = stmt
                    .fields
                    .iter()
                    .find(|(_, n)| n.text == name.text)
                    .ok_or_else(|| {
                        LanguageError::binding(dialect, name.span, "unknown GRAPH_TABLE column")
                    })?;
                if fields
                    .iter()
                    .any(|(_, n): &(_, Name<'_>)| n.text == alias.text)
                {
                    return Err(LanguageError::binding(
                        dialect,
                        alias.span,
                        "duplicate SELECT alias",
                    ));
                }
                fields.push((*field, alias));
            }
            stmt.fields = fields;
        }
    }
    if p.take("ORDER") {
        p.expect("BY")?;
        loop {
            let name = p.name()?;
            let descending = p.take("DESC");
            if !descending {
                p.take("ASC");
            }
            stmt.order.push((name, descending));
            if !p.take(",") {
                break;
            }
        }
    }
    if dialect == Dialect::Pgq && p.take("FETCH") {
        p.expect("FIRST")?;
        stmt.limit = Some(p.count()?);
        if !p.take("ROW") {
            p.expect("ROWS")?;
        }
        p.expect("ONLY")?;
    } else if dialect == Dialect::Gql && p.take("LIMIT") {
        stmt.limit = Some(p.count()?);
    }
    if p.take(";") && p.index < p.tokens.len() {
        return Err(p.unsupported("multiple statements"));
    }
    if p.index < p.tokens.len() {
        return Err(p.unexpected("end of statement"));
    }
    Ok(stmt)
}

impl<'a> Parser<'a> {
    fn span(&self) -> Span {
        self.tokens
            .get(self.index)
            .map_or(Span::new(self.end, self.end), |t| t.1)
    }
    fn peek(&self, text: &str) -> bool {
        match self.tokens.get(self.index).map(|t| t.0) {
            Some(Token::Word(word)) => word.eq_ignore_ascii_case(text),
            Some(Token::Symbol(symbol)) => symbol == text,
            _ => false,
        }
    }
    fn take(&mut self, text: &str) -> bool {
        if self.peek(text) {
            self.index += 1;
            true
        } else {
            false
        }
    }
    fn unsupported(&self, feature: &str) -> LanguageError {
        LanguageError::unsupported(self.dialect, self.span(), feature)
    }
    fn unexpected(&self, expected: &str) -> LanguageError {
        for token in [
            "OPTIONAL", "SHORTEST", "ANY", "ALL", "TRAIL", "WALK", "ACYCLIC", "SIMPLE", "CREATE",
            "DROP", "INSERT", "DELETE", "SET", "MERGE", "GROUP", "HAVING", "UNION", "JOIN",
            "DISTINCT", "WITH", "CALL", "OR", "NOT", "LIKE", "OVER", "OFFSET", "COUNT", "SUM",
            "AVG", "MIN", "MAX", "SELECT", "FILTER", "TABLE", "UNWIND", "ORDER", "*", "+", "{",
            "|", "/", "'", "\"", "`", "!", "<", ">", "$", "?",
        ] {
            if self.peek(token) {
                return self.unsupported(token);
            }
        }
        LanguageError::syntax(self.dialect, self.span(), expected)
    }
    fn expect(&mut self, text: &str) -> Result<()> {
        if self.take(text) {
            Ok(())
        } else {
            Err(self.unexpected(text))
        }
    }
    fn name(&mut self) -> Result<Name<'a>> {
        match self.tokens.get(self.index).copied() {
            Some((Token::Word(text), span)) => {
                self.index += 1;
                Ok(Name { text, span })
            }
            _ => Err(self.unexpected("identifier")),
        }
    }
    fn optional_name(&mut self) -> Result<Option<Name<'a>>> {
        if matches!(self.tokens.get(self.index), Some((Token::Word(_), _))) && !self.peek("IS") {
            self.name().map(Some)
        } else {
            Ok(None)
        }
    }
    fn node(&mut self, nodes: &mut Vec<Element<'a>>) -> Result<usize> {
        self.expect("(")?;
        let name = self.optional_name()?;
        let label = if self.take(":") || self.take("IS") {
            Some(self.name()?)
        } else {
            None
        };
        self.expect(")")?;
        let id = nodes.len();
        nodes.push(Element { id, name, label });
        Ok(id)
    }
    fn pattern(&mut self, stmt: &mut Statement<'a>) -> Result<()> {
        let mut prev = self.node(&mut stmt.nodes)?;
        loop {
            let incoming = self.take("<-");
            if !incoming && !self.take("-") {
                break;
            }
            self.expect("[")?;
            let name = self.optional_name()?;
            if !self.take(":") && !self.take("IS") {
                return Err(self.unsupported("untyped or dynamic edge"));
            }
            let label = self.name()?;
            let star = self.span();
            let bounds = if self.take("*") {
                let error = || {
                    LanguageError::unsupported(
                        self.dialect,
                        star,
                        "expected *m..n with constant 0 <= m <= n <= 8",
                    )
                };
                let bound = |token: Option<&(Token<'_>, Span)>| match token {
                    Some((Token::Number(value), _)) => value.parse::<u8>().ok(),
                    _ => None,
                };
                let min = bound(self.tokens.get(self.index)).ok_or_else(error)?;
                self.index += 1;
                if !self.take(".") || !self.take(".") {
                    return Err(LanguageError::unsupported(
                        self.dialect,
                        star,
                        "bounded repetition requires both limits",
                    ));
                }
                let max = bound(self.tokens.get(self.index))
                    .filter(|n| min <= *n && *n <= 8)
                    .ok_or_else(|| {
                        LanguageError::unsupported(
                            self.dialect,
                            star,
                            "expected constant upper bound in m..=8",
                        )
                    })?;
                self.index += 1;
                Some((min, max, star))
            } else {
                None
            };
            self.expect("]")?;
            self.expect(if incoming { "-" } else { "->" })?;
            let next = self.node(&mut stmt.nodes)?;
            let (from, to) = if incoming { (next, prev) } else { (prev, next) };
            stmt.edges.push(Edge {
                name,
                label,
                from,
                to,
                bounds,
            });
            prev = next;
        }
        Ok(())
    }
    fn field(&mut self) -> Result<Field<'a>> {
        let name = self.name()?;
        if self.peek("(") {
            return Err(LanguageError::unsupported(
                self.dialect,
                name.span,
                "function or aggregate",
            ));
        }
        let property = if self.take(".") {
            Some(self.name()?)
        } else {
            None
        };
        Ok(Field { name, property })
    }
    fn operand(&mut self) -> Result<Operand<'a>> {
        if self.take("$") || self.take(":") {
            return self.name().map(Operand::Param);
        }
        self.field().map(Operand::Field)
    }
    fn conditions(&mut self, stmt: &mut Statement<'a>) -> Result<()> {
        loop {
            let a = self.operand()?;
            self.expect("=")?;
            let b = self.operand()?;
            stmt.conditions.push((a, b));
            if !self.take("AND") {
                break;
            }
        }
        Ok(())
    }
    fn count(&mut self) -> Result<usize> {
        let Some((Token::Number(n), _)) = self.tokens.get(self.index) else {
            return Err(self.unexpected("unsigned row count"));
        };
        let n = n
            .parse()
            .map_err(|_| LanguageError::budget(self.dialect, "row count"))?;
        self.index += 1;
        Ok(n)
    }
}
