//! Source inventory before procedural macro expansion. Linked only into the audit utility.
use quote::ToTokens;
use serde_json::{Value, json};
use std::{env, error::Error, fs, path::Path};
use syn::{Attribute, Fields, ImplItem, Item, TraitItem, Visibility};

fn tokens(value: &impl ToTokens) -> String {
    value.to_token_stream().to_string()
}

fn public(vis: &Visibility) -> bool {
    matches!(vis, Visibility::Public(_))
}

fn attrs(attrs: &[Attribute]) -> Vec<String> {
    attrs
        .iter()
        .filter(|a| !a.path().is_ident("doc"))
        .map(tokens)
        .collect()
}

fn fields(fields: &Fields) -> Vec<Value> {
    fields
        .iter()
        .enumerate()
        .map(|(i, f)| {
            json!({
                "name": f.ident.as_ref().map(ToString::to_string).unwrap_or_else(|| i.to_string()),
                "type": tokens(&f.ty), "public": public(&f.vis),
            })
        })
        .collect()
}

fn shape(fields: &Fields) -> &'static str {
    match fields {
        Fields::Named(_) => "named",
        Fields::Unnamed(_) => "tuple",
        Fields::Unit => "unit",
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    for arg in env::args().skip(1) {
        let file = Path::new(&arg);
        let src = fs::read_to_string(file)?;
        let mut syntax = syn::parse_file(&src)?;
        for item in &mut syntax.items {
            let (kind, name, line, data) = match item {
                Item::Struct(x) if public(&x.vis) => (
                    "struct",
                    x.ident.to_string(),
                    x.ident.span().start().line,
                    json!({"attrs":attrs(&x.attrs), "generics":tokens(&x.generics), "shape":shape(&x.fields), "fields":fields(&x.fields)}),
                ),
                Item::Enum(x) if public(&x.vis) => (
                    "enum",
                    x.ident.to_string(),
                    x.ident.span().start().line,
                    json!({"attrs":attrs(&x.attrs), "generics":tokens(&x.generics), "variants":x.variants.iter().map(|v|json!({
                        "name":v.ident.to_string(), "fields":fields(&v.fields), "shape":shape(&v.fields),
                        "discriminant":v.discriminant.as_ref().map(|(_,e)|tokens(e)), "attrs":attrs(&v.attrs)
                    })).collect::<Vec<_>>()}),
                ),
                Item::Trait(x) if public(&x.vis) => {
                    let mut methods = Vec::new();
                    for t in &x.items {
                        let TraitItem::Fn(f) = t else {
                            return Err("review new associated item".into());
                        };
                        methods.push(json!({"name": f.sig.ident.to_string(),"line":f.sig.ident.span().start().line,
                            "signature":tokens(&f.sig),"body": f.default.as_ref().map(tokens)}));
                    }
                    (
                        "trait",
                        x.ident.to_string(),
                        x.ident.span().start().line,
                        json!({"attrs":attrs(&x.attrs),"bounds":tokens(&x.supertraits),"methods":methods}),
                    )
                }
                Item::Impl(x) => {
                    let methods = x.items.iter().filter_map(|i| match i {
                        ImplItem::Fn(f) if public(&f.vis) || x.trait_.is_some() => Some(json!({"signature":tokens(&f.sig),"line":f.sig.ident.span().start().line})),
                        ImplItem::Const(c) if public(&c.vis) => Some(json!({"const":c.ident.to_string(),"type":tokens(&c.ty),"value":tokens(&c.expr)})),
                        _ => None,
                    }).collect::<Vec<_>>();
                    if methods.is_empty() && x.trait_.is_none() {
                        continue;
                    }
                    (
                        "impl",
                        tokens(&x.self_ty),
                        x.impl_token.span.start().line,
                        json!({"trait":x.trait_.as_ref().map(|(_,p,_)|tokens(p)),"methods":methods}),
                    )
                }
                Item::Type(x) if public(&x.vis) => (
                    "type",
                    x.ident.to_string(),
                    x.ident.span().start().line,
                    json!({"generics":tokens(&x.generics),"type":tokens(&x.ty)}),
                ),
                Item::Const(x) if public(&x.vis) => (
                    "const",
                    x.ident.to_string(),
                    x.ident.span().start().line,
                    json!({"type":tokens(&x.ty),"value":tokens(&x.expr)}),
                ),
                Item::Fn(x) if public(&x.vis) => (
                    "fn",
                    x.sig.ident.to_string(),
                    x.sig.ident.span().start().line,
                    json!({"signature":tokens(&x.sig)}),
                ),
                Item::Use(x) if public(&x.vis) => (
                    "use",
                    tokens(&x.tree),
                    x.use_token.span.start().line,
                    json!({}),
                ),
                Item::Mod(x) if public(&x.vis) => (
                    "mod",
                    x.ident.to_string(),
                    x.ident.span().start().line,
                    json!({}),
                ),
                Item::Mod(x) if x.content.is_some() && x.ident != "tests" => {
                    return Err("review inline module exports".into());
                }
                _ => continue,
            };
            println!(
                "{}",
                json!({"file":arg.replace('\\',"/"),"line":line,"kind":kind,"name":name,"details":data})
            );
        }
    }
    Ok(())
}
