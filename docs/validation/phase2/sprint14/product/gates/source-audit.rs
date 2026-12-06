use proc_macro2::{Delimiter, TokenStream, TokenTree};
use quote::ToTokens;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};
use syn::{Attribute, Expr, Item, Lit, Meta, spanned::Spanned, visit::Visit};

fn test_only(attrs: &[Attribute]) -> bool {
    attrs.iter().any(|a| {
        a.path().is_ident("test")
            || matches!(&a.meta, Meta::List(m)
        if m.path.is_ident("cfg") && m.tokens.to_string()=="test")
    })
}
fn mod_file(m: &syn::ItemMod, file: &Path, dir: &Path) -> Option<PathBuf> {
    for a in &m.attrs {
        if a.path().is_ident("path") {
            if let Meta::NameValue(v) = &a.meta {
                if let Expr::Lit(x) = &v.value {
                    if let Lit::Str(name) = &x.lit {
                        return Some(file.parent()?.join(name.value()));
                    }
                }
            }
        }
    }
    let direct = dir.join(format!("{}.rs", m.ident));
    let nested = dir.join(m.ident.to_string()).join("mod.rs");
    [direct, nested].into_iter().find(|p| p.is_file())
}
fn folder(path: &Path) -> PathBuf {
    let file = path.file_stem().unwrap().to_str().unwrap();
    let parent = path.parent().unwrap();
    if matches!(file, "lib" | "main" | "mod" | "build") {
        parent.to_owned()
    } else {
        parent.join(file)
    }
}
fn walk(
    items: &[Item],
    file: &Path,
    dir: &Path,
    is_test: bool,
    units: &mut BTreeMap<PathBuf, bool>,
) {
    for item in items {
        let Item::Mod(m) = item else { continue };
        let testing = is_test || test_only(&m.attrs);
        if let Some((_, items)) = &m.content {
            walk(items, file, &dir.join(m.ident.to_string()), testing, units);
        } else if let Some(path) = mod_file(m, file, dir) {
            unit(&path, testing, units);
        } else {
            panic!("unresolved module {} in {}", m.ident, file.display());
        }
    }
}
fn unit(path: &Path, is_test: bool, units: &mut BTreeMap<PathBuf, bool>) {
    let path = path.canonicalize().unwrap();
    if units.get(&path).is_some_and(|old| !*old || is_test) {
        return;
    }
    units.insert(path.clone(), is_test);
    let f = syn::parse_file(&fs::read_to_string(&path).unwrap()).unwrap();
    walk(
        &f.items,
        &path,
        &folder(&path),
        is_test || test_only(&f.attrs),
        units,
    );
}

// Any test-only item/statement is invisible in a normal build. The start/end
// locations include columns, so cfg(test) and adjacent code can share a line.
struct Exclusions(Vec<(proc_macro2::LineColumn, proc_macro2::LineColumn)>);
impl Exclusions {
    fn excluded(&mut self, item: &impl ToTokens) -> bool {
        let stream = item.to_token_stream();
        let mut prefix = stream.clone().into_iter().peekable();
        let mut test = false;
        while prefix
            .peek()
            .is_some_and(|v| matches!(v,TokenTree::Punct(p) if p.as_char()=='#'))
        {
            prefix.next();
            let Some(TokenTree::Group(a)) = prefix.next() else {
                break;
            };
            if a.delimiter() != Delimiter::Bracket {
                break;
            }
            let text = a.stream().to_string();
            test |= text == "test" || text.replace(' ', "") == "cfg(test)";
        }
        if test {
            let span = item.span();
            self.0.push((span.start(), span.end()));
        }
        test
    }
}
impl<'ast> Visit<'ast> for Exclusions {
    fn visit_item(&mut self, i: &'ast Item) {
        if !self.excluded(i) {
            syn::visit::visit_item(self, i)
        }
    }
    fn visit_impl_item(&mut self, i: &'ast syn::ImplItem) {
        if !self.excluded(i) {
            syn::visit::visit_impl_item(self, i)
        }
    }
    fn visit_trait_item(&mut self, i: &'ast syn::TraitItem) {
        if !self.excluded(i) {
            syn::visit::visit_trait_item(self, i)
        }
    }
    fn visit_stmt(&mut self, i: &'ast syn::Stmt) {
        if !self.excluded(i) {
            syn::visit::visit_stmt(self, i)
        }
    }
}
fn inspect(stream: TokenStream, file: &Path, test: bool, excluded: &Exclusions) {
    let tokens: Vec<_> = stream.into_iter().collect();
    for (i, t) in tokens.iter().enumerate() {
        let kind = match t {
            TokenTree::Group(g) => {
                inspect(g.stream(), file, test, excluded);
                continue;
            }
            TokenTree::Ident(name) if name == "unsafe" => "unsafe",
            TokenTree::Ident(name)
                if (name == "unwrap" || name == "expect")
                    && i > 0
                    && matches!(&tokens[i-1],TokenTree::Punct(p) if p.as_char()=='.')
                    && matches!(tokens.get(i+1),Some(TokenTree::Group(g)) if g.delimiter()==Delimiter::Parenthesis) =>
            {
                if name == "unwrap" {
                    "unwrap"
                } else {
                    "expect"
                }
            }
            _ => continue,
        };
        let at = t.span().start();
        let pos = (at.line, at.column);
        let hidden = excluded
            .0
            .iter()
            .any(|(a, b)| (a.line, a.column) <= pos && pos < (b.line, b.column));
        println!(
            "{}\t{}\t{}\t{}\t{}",
            file.display(),
            at.line,
            at.column,
            kind,
            if test || hidden { "test" } else { "production" }
        );
    }
}
fn main() {
    let mut args = std::env::args_os().skip(1);
    let root = PathBuf::from(args.next().unwrap()).canonicalize().unwrap();
    let roots = fs::read_to_string(args.next().unwrap()).unwrap();
    let sources = fs::read_to_string(args.next().unwrap()).unwrap();
    let mut units = BTreeMap::new();
    for file in roots.lines() {
        unit(&root.join(file), false, &mut units);
    }
    let prod_files = units
        .iter()
        .filter(|(_, test)| !**test)
        .map(|(p, _)| p)
        .collect::<BTreeSet<_>>();
    for relative in sources.lines().map(Path::new) {
        let path = root.join(relative).canonicalize().unwrap();
        let test = match units.get(&path) {
            Some(test) => *test,
            None if relative.components().any(|c| {
                matches!(
                    c.as_os_str().to_str(),
                    Some("tests" | "benches" | "examples")
                )
            }) =>
            {
                true
            }
            // Unlinked src files are audited conservatively as production.
            None => false,
        };
        let raw = fs::read_to_string(&path).unwrap();
        let f = syn::parse_file(&raw).unwrap_or_else(|e| panic!("{}: {e}", relative.display()));
        let mut excluded = Exclusions(Vec::new());
        excluded.visit_file(&f);
        println!(
            "FILE\t{}\t{}",
            relative.display(),
            if prod_files.contains(&path) {
                "production-module"
            } else if test {
                "test"
            } else {
                "conservative"
            }
        );
        inspect(
            raw.parse().unwrap(),
            relative,
            test || test_only(&f.attrs),
            &excluded,
        );
    }
}
