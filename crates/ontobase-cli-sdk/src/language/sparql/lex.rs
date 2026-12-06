use super::{Diagnostic, Result};

#[derive(Clone, Copy)]
pub(super) struct Token<'a> {
    pub text: &'a str,
    pub start: usize,
}

fn boundary(c: char) -> bool {
    c.is_whitespace() || "{}(),;/^!=<>|&*+?#$\"'".contains(c)
}

pub(super) fn scan(source: &str) -> Result<Vec<Token<'_>>> {
    if source.len() > 65_536 {
        return Err(Diagnostic::at(
            source,
            0,
            0,
            "BudgetExceeded",
            "query bytes",
        ));
    }
    let mut out = Vec::new();
    let mut chars = source.char_indices().peekable();
    while let Some((start, c)) = chars.next() {
        if c.is_ascii_whitespace() {
            continue;
        }
        if c == '#' {
            while chars.next_if(|(_, x)| !matches!(x, '\r' | '\n')).is_some() {}
            continue;
        }
        if out.len() == 4096 {
            return Err(Diagnostic::at(
                source,
                start,
                start + c.len_utf8(),
                "BudgetExceeded",
                "tokens",
            ));
        }
        let after = &source[start + c.len_utf8()..];
        let iri = c == '<'
            && after.find('>').is_some_and(|n| {
                !after[..n]
                    .chars()
                    .any(|x| x.is_whitespace() || matches!(x, '<' | '"' | '{' | '}'))
            });
        if iri {
            while chars.next_if(|(_, x)| *x != '>').is_some() {}
            chars.next();
        } else if c == '"' || c == '\'' {
            let long = after.chars().take(2).eq([c, c]);
            if long {
                chars.next();
                chars.next();
            }
            let mut closed = false;
            while let Some((_, x)) = chars.next() {
                if x == '\\' {
                    chars.next();
                    continue;
                }
                if x == c && (!long || chars.clone().take(2).map(|(_, k)| k).eq([c, c])) {
                    if long {
                        chars.next();
                        chars.next();
                    }
                    closed = true;
                    break;
                }
            }
            if !closed {
                return Err(Diagnostic::at(
                    source,
                    start,
                    source.len(),
                    "SyntaxError",
                    "unterminated string",
                ));
            }
        } else if matches!(c, '?' | '$') {
            while chars.next_if(|(_, x)| !boundary(*x) && *x != '.').is_some() {}
        } else if (!boundary(c) && c != '.')
            || (matches!(c, '+' | '.') && after.starts_with(|x: char| x.is_ascii_digit()))
        {
            while let Some(&(i, x)) = chars.peek() {
                if x == '\\' {
                    chars.next();
                    chars.next();
                } else if x == '.'
                    && source[i + 1..]
                        .chars()
                        .next()
                        .is_none_or(|y| boundary(y) || y == '.')
                {
                    break;
                } else if !boundary(x)
                    || (x == '+'
                        && source[start..i].ends_with(['e', 'E'])
                        && source[i + 1..].starts_with(|y: char| y.is_ascii_digit()))
                {
                    chars.next();
                } else {
                    break;
                }
            }
        } else if matches!(c, '!' | '<' | '>') {
            chars.next_if(|(_, x)| *x == '=');
        } else if matches!(c, '^' | '&' | '|') {
            chars.next_if(|(_, x)| *x == c);
        }
        let end = chars.peek().map_or(source.len(), |(i, _)| *i);
        out.push(Token {
            text: &source[start..end],
            start,
        });
    }
    Ok(out)
}
