use super::{
    Format, MAX_BLANKS, MAX_DOCUMENT, MAX_MEMORY, MAX_TERM, MAX_TRIPLES, RdfError, START, Term,
    Triple, XSD, resolve_iri,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, Write},
};

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum Item<'a> {
    Iri(&'a str),
    Blank(usize),
    Literal(&'a str, &'a str),
}
type Row<'a> = (Item<'a>, &'a str, Item<'a>);
type Result<T> = std::result::Result<T, RdfError>;

type Labels<'a> = BTreeMap<&'a str, usize>;
fn items<'a>(g: &'a [Triple]) -> Result<(Vec<Row<'a>>, Labels<'a>)> {
    if g.len() > MAX_TRIPLES {
        return Err(START.limit("triple count"));
    }
    let mut labels = BTreeMap::new();
    let mut rows = BTreeSet::new();
    let mut bytes = 0_usize;
    let mut item = |t: &'a Term| {
        Ok(match t {
            Term::Iri(i) => {
                resolve_iri(i, None).map_err(|e| START.syntax(e))?;
                Item::Iri(i)
            }
            Term::Blank(b) => {
                if b.is_empty() || b.len() > MAX_TERM {
                    return Err(START.syntax("invalid blank node identifier"));
                }
                let n = labels.len();
                let id = *labels.entry(b.as_str()).or_insert(n);
                if labels.len() > MAX_BLANKS {
                    return Err(START.limit("blank node count"));
                }
                Item::Blank(id)
            }
            Term::Literal { lexical, datatype } => {
                if lexical.len() > MAX_TERM {
                    return Err(START.limit("literal bytes"));
                }
                resolve_iri(datatype, None).map_err(|e| START.syntax(e))?;
                Item::Literal(lexical, datatype)
            }
        })
    };
    for t in g {
        if matches!(t.subject, Term::Literal { .. }) {
            return Err(START.syntax("literal in subject position"));
        }
        bytes = bytes
            .saturating_add(t.subject.bytes())
            .saturating_add(t.predicate.len())
            .saturating_add(t.object.bytes())
            .saturating_add(128);
        if bytes > MAX_MEMORY {
            return Err(START.limit("expanded RDF graph bytes"));
        }
        resolve_iri(&t.predicate, None).map_err(|e| START.syntax(e))?;
        if let Term::Literal { lexical, datatype } = &t.object {
            super::scalar::check(lexical, datatype, &t.predicate)
                .map_err(|e| START.error("InvalidLiteral", e))?;
        }
        rows.insert((item(&t.subject)?, t.predicate.as_str(), item(&t.object)?));
    }
    Ok((rows.into_iter().collect(), labels))
}

#[derive(Clone, Copy)]
enum Adjacent {
    Blank(usize),
    Constant([u8; 32]),
}
fn term_hash(t: Item<'_>) -> Adjacent {
    let mut h = blake3::Hasher::new();
    match t {
        Item::Blank(n) => return Adjacent::Blank(n),
        Item::Iri(i) => {
            h.update(b"I");
            h.update(i.as_bytes());
        }
        Item::Literal(s, ty) => {
            h.update(b"L");
            h.update(&(ty.len() as u64).to_be_bytes());
            h.update(ty.as_bytes());
            h.update(s.as_bytes());
        }
    }
    Adjacent::Constant(*h.finalize().as_bytes())
}
fn next_perm(a: &mut [usize]) -> bool {
    let Some(i) = (0..a.len().saturating_sub(1)).rfind(|&i| a[i] < a[i + 1]) else {
        a.reverse();
        return false;
    };
    let j = (i + 1..a.len()).rfind(|&j| a[i] < a[j]).unwrap_or(i + 1);
    a.swap(i, j);
    a[i + 1..].reverse();
    true
}

// Refine partitions using only the projected RDF graph. If tied labels remain,
// minimize the sorted graph over the possible permutations within each class.
// The explicit work cap applies before advancing another trial or refinement.
fn canonical(rows: Vec<Row<'_>>, n: usize) -> Result<(Vec<Row<'_>>, Vec<usize>)> {
    if n == 0 {
        return Ok((rows, vec![]));
    }
    let mut adj = vec![Vec::new(); n];
    for &(s, p, o) in &rows {
        let pred = blake3::hash(p.as_bytes());
        if let Item::Blank(i) = s {
            adj[i].push((0u8, *pred.as_bytes(), term_hash(o)));
        }
        if let Item::Blank(i) = o {
            adj[i].push((1u8, *pred.as_bytes(), term_hash(s)));
        }
    }
    let mut budget = 1_000_000usize;
    let mut charge = |n| {
        budget = budget
            .checked_sub(n)
            .ok_or_else(|| START.limit("blank node canonicalization work"))?;
        Ok(())
    };
    let mut colors = vec![0usize; n];
    let mut count = 1;
    loop {
        charge(rows.len() + 2 * n)?;
        let mut keys = Vec::with_capacity(n);
        for (i, edges) in adj.iter().enumerate() {
            let mut neighbors = Vec::with_capacity(edges.len());
            for &(dir, p, o) in edges {
                let mut sum = blake3::Hasher::new();
                sum.update(&[dir]);
                sum.update(&p);
                match o {
                    Adjacent::Blank(j) => {
                        sum.update(b"B");
                        sum.update(&(colors[j] as u64).to_be_bytes());
                    }
                    Adjacent::Constant(key) => {
                        sum.update(b"C");
                        sum.update(&key);
                    }
                }
                neighbors.push(*sum.finalize().as_bytes());
            }
            neighbors.sort_unstable();
            let mut h = blake3::Hasher::new();
            for k in neighbors {
                h.update(&k);
            }
            keys.push((colors[i], *h.finalize().as_bytes()));
        }
        let sorted: BTreeSet<_> = keys.iter().copied().collect();
        let dict: BTreeMap<_, _> = sorted
            .into_iter()
            .enumerate()
            .map(|(i, k)| (k, i))
            .collect();
        for (c, k) in colors.iter_mut().zip(keys) {
            *c = dict[&k];
        }
        if dict.len() == count {
            break;
        }
        count = dict.len();
    }
    let mut groups = vec![Vec::new(); count];
    for (i, c) in colors.into_iter().enumerate() {
        groups[c].push(i);
    }
    let mut best = None;
    let mut map = vec![0; n];
    loop {
        charge(rows.len() + n)?;
        for (label, &i) in groups.iter().flatten().enumerate() {
            map[i] = label;
        }
        let renamed = |item| match item {
            Item::Blank(i) => Item::Blank(map[i]),
            v => v,
        };
        let mut candidate = rows
            .iter()
            .map(|&(s, p, o)| (renamed(s), p, renamed(o)))
            .collect::<Vec<_>>();
        candidate.sort_unstable();
        if best.as_ref().is_none_or(|(graph, _)| candidate < *graph) {
            best = Some((candidate, map.clone()));
        }
        if !groups
            .iter_mut()
            .rev()
            .filter(|g| g.len() > 1)
            .any(|g| next_perm(g))
        {
            break;
        }
    }
    best.ok_or_else(|| START.syntax("empty canonicalization search"))
}

struct Out(Vec<u8>);

pub fn canonical_labels(graph: &[Triple]) -> Result<BTreeMap<String, String>> {
    let (rows, labels) = items(graph)?;
    let (_, renaming) = canonical(rows, labels.len())?;
    Ok(labels
        .into_iter()
        .map(|(key, i)| (key.to_owned(), format!("b{}", renaming[i])))
        .collect())
}
impl Write for Out {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MAX_DOCUMENT - self.0.len() {
            return Err(io::Error::other("RDF output byte limit"));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
fn nt(w: &mut Out, t: Item<'_>) -> io::Result<()> {
    match t {
        Item::Iri(i) => write!(w, "<{i}>"),
        Item::Blank(n) => write!(w, "_:b{n}"),
        Item::Literal(s, dt) => {
            w.write_all(b"\"")?;
            for c in s.chars() {
                match c {
                    '"' => w.write_all(b"\\\"")?,
                    '\\' => w.write_all(b"\\\\")?,
                    '\n' => w.write_all(b"\\n")?,
                    '\r' => w.write_all(b"\\r")?,
                    '\t' => w.write_all(b"\\t")?,
                    c if c.is_control() => write!(w, "\\u{:04X}", u32::from(c))?,
                    c => w.write_all(c.encode_utf8(&mut [0; 4]).as_bytes())?,
                }
            }
            w.write_all(b"\"")?;
            if dt.strip_prefix(XSD) != Some("string") {
                write!(w, "^^<{dt}>")?;
            }
            Ok(())
        }
    }
}
fn name(w: &mut Out, t: Item<'_>) -> io::Result<()> {
    match t {
        Item::Iri(s) => serde_json::to_writer(w, s)?,
        Item::Blank(n) => write!(w, "\"_:b{n}\"")?,
        Item::Literal(..) => return Err(io::Error::other("invalid resource")),
    }
    Ok(())
}
fn json(w: &mut Out, rows: &[Row<'_>]) -> io::Result<()> {
    w.write_all(b"[")?;
    for (i, &(s, p, o)) in rows.iter().enumerate() {
        if i > 0 {
            w.write_all(b",")?;
        }
        w.write_all(b"{\"@id\":")?;
        name(w, s)?;
        w.write_all(b",")?;
        serde_json::to_writer(&mut *w, p)?;
        w.write_all(b":")?;
        match o {
            Item::Literal(s, ty) if ty.strip_prefix(XSD) == Some("string") => {
                serde_json::to_writer(&mut *w, s)?
            }
            Item::Literal(s, ty) => {
                w.write_all(b"{\"@value\":")?;
                serde_json::to_writer(&mut *w, s)?;
                w.write_all(b",\"@type\":")?;
                serde_json::to_writer(&mut *w, ty)?;
                w.write_all(b"}")?;
            }
            other => {
                w.write_all(b"{\"@id\":")?;
                name(w, other)?;
                w.write_all(b"}")?;
            }
        }
        w.write_all(b"}")?;
    }
    w.write_all(b"]\n")
}
pub(super) fn write(fmt: Format, triples: &[Triple]) -> Result<Vec<u8>> {
    let (rows, labels) = items(triples)?;
    let (rows, _) = canonical(rows, labels.len())?;
    let mut out = Out(Vec::new());
    let emit = || -> io::Result<()> {
        if fmt == Format::JsonLd {
            return json(&mut out, &rows);
        }
        // Absolute N-Triples statements are valid Turtle productions.
        for (s, p, o) in rows {
            nt(&mut out, s)?;
            write!(&mut out, " <{p}> ")?;
            nt(&mut out, o)?;
            out.write_all(b" .\n")?;
        }
        Ok(())
    };
    emit().map_err(|_| START.limit("RDF output bytes"))?;
    Ok(out.0)
}
