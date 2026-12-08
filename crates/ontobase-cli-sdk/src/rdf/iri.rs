use super::MAX_IRI;

fn scheme(s: &str) -> bool {
    s.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
}

fn ucs(c: char) -> bool {
    let n = c as u32;
    matches!(n,0xa0..=0xd7ff|0xf900..=0xfdcf|0xfdf0..=0xffef)
        || ((0x10000..=0xdfffd).contains(&n) || (0xe1000..=0xefffd).contains(&n))
            && n & 0xffff <= 0xfffd
}

fn component(s: &str, extra: &str, private: bool) -> bool {
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '%' {
            if !(chars.next().is_some_and(|v| v.is_ascii_hexdigit())
                && chars.next().is_some_and(|v| v.is_ascii_hexdigit()))
            {
                return false;
            }
        } else if !(c.is_ascii_alphanumeric()
            || "-._~!$&'()*+,;=".contains(c)
            || ucs(c)
            || extra.contains(c)
            || private && matches!(c as u32,0xe000..=0xf8ff|0xf0000..=0xffffd|0x100000..=0x10fffd))
        {
            return false;
        }
    }
    true
}

fn valid_authority(authority: &str) -> bool {
    let hostport = if let Some((user, h)) = authority.rsplit_once('@') {
        if !component(user, ":", false) {
            return false;
        }
        h
    } else {
        authority
    };
    if let Some(ip) = hostport.strip_prefix('[') {
        let Some((addr, tail)) = ip.split_once(']') else {
            return false;
        };
        let future = addr
            .strip_prefix(['v', 'V'])
            .and_then(|s| s.split_once('.'))
            .is_some_and(|(v, s)| {
                !v.is_empty()
                    && v.bytes().all(|b| b.is_ascii_hexdigit())
                    && !s.is_empty()
                    && s.is_ascii()
                    && !s.contains('%')
                    && component(s, ":", false)
            });
        (future || addr.parse::<std::net::Ipv6Addr>().is_ok())
            && (tail.is_empty()
                || tail
                    .strip_prefix(':')
                    .is_some_and(|p| p.bytes().all(|b| b.is_ascii_digit())))
    } else {
        let (host, port) = hostport.split_once(':').unwrap_or((hostport, ""));
        component(host, "", false) && port.bytes().all(|b| b.is_ascii_digit())
    }
}

struct Parts<'a> {
    scheme: Option<&'a str>,
    authority: Option<&'a str>,
    path: &'a str,
    query: Option<&'a str>,
    fragment: Option<&'a str>,
}

fn split(s: &str) -> Result<Parts<'_>, &'static str> {
    if s.len() > MAX_IRI {
        return Err("IRI byte limit");
    }
    let (s, fragment) = s.split_once('#').map_or((s, None), |(x, f)| (x, Some(f)));
    let (s, query) = s.split_once('?').map_or((s, None), |(x, q)| (x, Some(q)));
    let leading = s.split('/').next().unwrap_or_default();
    let (scheme, s) = if let Some((k, _)) = leading.split_once(':') {
        if !scheme(k) {
            return Err("invalid IRI scheme");
        }
        (Some(k), &s[k.len() + 1..])
    } else {
        (None, s)
    };
    let (authority, path) = if let Some(rest) = s.strip_prefix("//") {
        let pos = rest.find('/').unwrap_or(rest.len());
        let auth = &rest[..pos];
        if !valid_authority(auth) {
            return Err("invalid IRI authority");
        }
        (Some(auth), &rest[pos..])
    } else {
        (None, s)
    };
    if !component(path, ":@/", false)
        || query.is_some_and(|s| !component(s, ":@/?", true))
        || fragment.is_some_and(|s| !component(s, ":@/?", false))
    {
        return Err("invalid IRI component");
    }
    Ok(Parts {
        scheme,
        authority,
        path,
        query,
        fragment,
    })
}

// RFC 3986 section 5.2.4. Empty path segments remain significant.
fn remove_dots(mut path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    while !path.is_empty() {
        if let Some(rest) = path.strip_prefix("../").or_else(|| path.strip_prefix("./")) {
            path = rest;
        } else if path.starts_with("/./") {
            path = &path[2..];
        } else if path == "/." {
            path = "/";
        } else if path.starts_with("/../") || path == "/.." {
            path = if path == "/.." { "/" } else { &path[3..] };
            out.truncate(out.rfind('/').unwrap_or(0));
        } else if path == ".." || path == "." {
            break;
        } else {
            let start = usize::from(path.starts_with('/'));
            let end = path[start..].find('/').map_or(path.len(), |n| start + n);
            out.push_str(&path[..end]);
            path = &path[end..];
        }
    }
    out
}

/// Expand a reference without dereferencing it. Absolute RDF spellings retain their identity.
pub fn resolve_iri(reference: &str, base: Option<&str>) -> Result<String, &'static str> {
    let target = split(reference)?;
    if target.scheme.is_some() {
        return Ok(reference.to_owned());
    }
    let b = split(base.ok_or("relative IRI requires an absolute BASE")?)?;
    let mut output = String::from(b.scheme.ok_or("BASE must be absolute")?);
    output.push(':');
    if let Some(a) = target.authority.or(b.authority) {
        output.push_str("//");
        output.push_str(a);
    }
    let mut q = target.query;
    if target.authority.is_some() || target.path.starts_with('/') {
        output.push_str(&remove_dots(target.path));
    } else if target.path.is_empty() {
        output.push_str(b.path);
        q = q.or(b.query);
    } else {
        let prefix = if let Some(n) = b.path.rfind('/') {
            &b.path[..n + 1]
        } else if b.authority.is_some() {
            "/"
        } else {
            ""
        };
        output.push_str(&remove_dots(&format!("{prefix}{}", target.path)));
    }
    if let Some(q) = q {
        output.push('?');
        output.push_str(q);
    }
    if let Some(f) = target.fragment {
        output.push('#');
        output.push_str(f);
    }
    if output.len() > MAX_IRI {
        return Err("expanded IRI byte limit");
    }
    Ok(output)
}
