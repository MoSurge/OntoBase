use super::{
    WireResult,
    data::{Field, Kind},
};
use crate::warm::shred::{FieldRegistry, ObjectRow, WarmValue as V, plan_blocks};
use ontobase_id::Value;
use ontobase_traits::*;
use std::collections::{BTreeMap, BTreeSet};

pub(super) struct Table {
    pub fields: Vec<Field>,
    pub rows: Vec<Vec<V>>,
}
pub(super) struct Tables {
    pub tables: [Table; 3],
    pub warm: Vec<Vec<u8>>,
    pub registry: FieldRegistry,
}
fn object_value(p: &LakeProjection, f: &FactRecord) -> WireResult<(V, Kind)> {
    let scale = match p.columns.get(&f.predicate) {
        Some(ValueType::Decimal128 { scale }) => Some(*scale),
        _ => None,
    };
    Ok(match f.object.decode(scale)? {
        Value::Node(n) => (V::Binary(n.to_be_bytes().to_vec()), Kind::Fixed(8)),
        Value::Int64(n) => (V::I64(n), Kind::Long),
        Value::TimestampNs(t) => (V::TimestampNs(t.0), Kind::Long),
        Value::Float64(v) => (V::F64(v.to_bits()), Kind::Double),
        Value::Decimal128(d) => (
            V::Decimal {
                scaled: d.coefficient(),
                scale: d.scale().get(),
            },
            Kind::Decimal(d.scale().get()),
        ),
        Value::Bool(b) => (V::Bool(b), Kind::Bool),
        Value::ShortStr(s) => (V::Utf8(s.into()), Kind::Text),
        Value::DictRef(id) => (
            V::Utf8(
                p.strings
                    .get(&id)
                    .ok_or("unresolved authorized dictionary value")?
                    .clone(),
            ),
            Kind::Text,
        ),
    })
}
fn tier(t: TrustTier) -> V {
    V::Utf8(
        match t {
            TrustTier::SystemVerified => "SystemVerified",
            TrustTier::UserDirect => "UserDirect",
            TrustTier::ExternalUntrusted => "ExternalUntrusted",
        }
        .into(),
    )
}
fn binary<const N: usize>(b: [u8; N]) -> V {
    V::Binary(b.to_vec())
}
fn end(t: Option<i64>) -> V {
    t.map_or(V::Null, V::I64)
}
fn score(s: &ExactDyadic) -> V {
    V::Object(BTreeMap::from([
        (
            "numerator_le".into(),
            V::Binary(
                s.numerator_le
                    .iter()
                    .flat_map(|n| n.to_le_bytes())
                    .collect(),
            ),
        ),
        ("fractional_bits".into(), V::I64(s.fractional_bits as i64)),
    ]))
}
fn proof(p: &LakeProof) -> V {
    V::Object(BTreeMap::from([
        (
            "rules".into(),
            V::List(p.rules.iter().map(|s| V::Utf8(s.to_string())).collect()),
        ),
        (
            "leaves".into(),
            V::List(p.leaves.iter().map(|f| binary(f.to_be_bytes())).collect()),
        ),
        ("viterbi".into(), score(&p.scores.viterbi)),
        ("godel".into(), score(&p.scores.godel)),
        ("tropical".into(), score(&p.scores.tropical)),
        ("trust".into(), tier(p.trust)),
    ]))
}
fn fact_fields() -> Vec<Field> {
    use Kind::*;
    [
        (1, "fact_id", Fixed(8), true),
        (2, "s", Fixed(8), true),
        (3, "p", Fixed(4), true),
        (4, "object_tag", Int, true),
        (5, "object", Variant, true),
        (6, "valid_start", Long, true),
        (7, "valid_end", Long, false),
        (8, "fact_kind", Text, true),
        (9, "namespace", Text, true),
        (10, "policy_tags", List(20, Box::new(Text)), true),
        (11, "trust", Text, true),
        (12, "confidence_bits", Int, true),
        (13, "props_ref", Fixed(8), false),
        (14, "source_epoch", Fixed(8), true),
        (15, "rule_fingerprint", Fixed(32), true),
        (16, "proofs", Variant, true),
    ]
    .into_iter()
    .map(|(i, n, t, r)| Field::new(i, n, t, r))
    .collect()
}

type Events = BTreeMap<u64, BTreeMap<i64, Vec<(bool, u32, V)>>>;
fn objects(events: Events, limit: usize) -> WireResult<Vec<ObjectRow>> {
    let mut rows = Vec::new();
    let mut size = 0usize;
    for (entity, points) in events {
        let mut state = BTreeMap::<u32, BTreeMap<V, usize>>::new();
        let mut points = points.into_iter().peekable();
        while let Some((start, changes)) = points.next() {
            for (add, p, v) in changes {
                if add {
                    *state.entry(p).or_default().entry(v).or_default() += 1;
                } else {
                    let vals = state.get_mut(&p).ok_or("invalid property end")?;
                    let n = vals.get_mut(&v).ok_or("invalid value end")?;
                    *n -= 1;
                    if *n == 0 {
                        vals.remove(&v);
                    }
                    if vals.is_empty() {
                        state.remove(&p);
                    }
                }
            }
            if state.is_empty() {
                continue;
            }
            let properties: BTreeMap<_, _> = state
                .iter()
                .map(|(&p, vs)| (p, vs.keys().cloned().collect::<Vec<_>>()))
                .collect();
            size = size.saturating_add(
                properties
                    .values()
                    .map(|vs| vs.len().saturating_mul(64))
                    .sum::<usize>(),
            );
            if size > limit {
                return Err("object interval materialization exceeds budget".into());
            }
            rows.push(ObjectRow {
                entity,
                start,
                end: points.peek().map(|(t, _)| *t),
                properties,
            });
        }
    }
    Ok(rows)
}
pub(super) fn tables(p: &LakeProjection, mut registry: FieldRegistry) -> WireResult<Tables> {
    let schema = fact_fields();
    let mut stated = Table {
        fields: schema.clone(),
        rows: vec![],
    };
    let mut inferred = Table {
        fields: schema,
        rows: vec![],
    };
    let mut events = Events::new();
    let mut kinds = BTreeMap::new();
    let mut types = BTreeMap::new();
    let mut core = BTreeSet::new();
    for &pred in &p.core {
        let ty = *p
            .columns
            .get(&pred)
            .ok_or("missing declared core predicate type")?;
        let kind = match ty {
            ValueType::Node => Kind::Fixed(8),
            ValueType::Bool => Kind::Bool,
            ValueType::Int64 | ValueType::TimestampNs => Kind::Long,
            ValueType::Float64 => Kind::Double,
            ValueType::Decimal128 { scale } => Kind::Decimal(scale.get()),
            ValueType::Utf8 => Kind::Text,
            _ => return Err("unsupported core predicate type".into()),
        };
        core.insert(pred.get());
        types.insert(pred.get(), ty);
        kinds.insert(pred.get(), kind);
    }
    let mut facts = p.facts.iter().collect::<Vec<_>>();
    facts.sort_by_key(|r| (r.fact.handle.id, r.fact.valid.start(), r.fact.valid.end()));
    for row in facts {
        let f = &row.fact;
        let (val, ty) = object_value(p, f)?;
        let stated_row = f.handle.kind == FactKind::Stated;
        if stated_row {
            let value_type = match f.object.decode(None)? {
                Value::Node(_) => ValueType::Node,
                Value::Int64(_) => ValueType::Int64,
                Value::TimestampNs(_) => ValueType::TimestampNs,
                Value::Float64(_) => ValueType::Float64,
                Value::Decimal128(_) => match p.columns.get(&f.predicate) {
                    Some(t) => *t,
                    None => ValueType::Decimal128 {
                        scale: DecimalScale::default(),
                    },
                },
                Value::Bool(_) => ValueType::Bool,
                Value::DictRef(_) | Value::ShortStr(_) => ValueType::Utf8,
            };
            if p.columns
                .get(&f.predicate)
                .is_some_and(|declared| *declared != value_type)
            {
                return Err("archived literal disagrees with its pinned predicate type".into());
            }
            types.insert(f.predicate.get(), value_type);
            let property = match f.object.decode(None)? {
                Value::Node(n) => V::U64(u64::from_be_bytes(n.to_be_bytes())),
                _ => val.clone(),
            };
            let events = events
                .entry(u64::from_be_bytes(f.subject.to_be_bytes()))
                .or_default();
            let pred = f.predicate.get();
            if kinds.insert(pred, ty.clone()).is_some_and(|k| k != ty) {
                return Err("heterogeneous property without a frozen physical type".into());
            }
            events
                .entry(f.valid.start().0)
                .or_default()
                .push((true, pred, property.clone()));
            if let Some(t) = f.valid.end() {
                events.entry(t.0).or_default().push((false, pred, property));
            }
        }
        let table = if stated_row {
            &mut stated
        } else {
            &mut inferred
        };
        table.rows.push(vec![
            binary(f.handle.id.to_be_bytes()),
            binary(f.subject.to_be_bytes()),
            binary(f.predicate.to_be_bytes()),
            V::I64(i64::from(f.object.as_bytes()[0])),
            val,
            V::I64(f.valid.start().0),
            end(f.valid.end().map(|t| t.0)),
            V::Utf8(if stated_row { "Stated" } else { "Inferred" }.into()),
            V::Utf8(f.handle.namespace.to_string()),
            V::List(
                f.handle
                    .policy_tags
                    .iter()
                    .map(|s| V::Utf8(s.to_string()))
                    .collect(),
            ),
            tier(f.handle.trust),
            V::I64(i64::from(f.confidence.to_bits())),
            f.props_ref.map_or(V::Null, |id| binary(id.0.to_be_bytes())),
            binary(p.source.head.0.to_be_bytes()),
            binary(p.rules),
            V::List(row.proofs.iter().map(proof).collect()),
        ]);
    }
    let rows = objects(events, p.max_bytes)?;
    let blocks = plan_blocks(rows, &core, 1024)?;
    registry.register(kinds.keys().copied())?;
    let mut cols = BTreeMap::new();
    for block in &blocks {
        for &pred in &block.promoted {
            if let Some(kind) = kinds.get(&pred) {
                cols.insert(pred, kind.clone());
            }
        }
    }
    let mut fields = vec![
        Field::new(1, "entity_id", Kind::Fixed(8), true),
        Field::new(2, "valid_start", Kind::Long, true),
        Field::new(3, "valid_end", Kind::Long, false),
        Field::new(4, "schema_epoch", Kind::Fixed(8), true),
        Field::new(5, "_variant_overflow", Kind::Variant, true),
    ];
    for (&pred, kind) in &cols {
        let id = registry.entries()[&pred]
            .checked_mul(2)
            .ok_or("Iceberg field ID exhausted")?;
        fields.push(Field::new(
            id,
            &format!("p_{pred:08x}"),
            Kind::List(id + 1, Box::new(kind.clone())),
            false,
        ));
    }

    let mut objects = Table {
        fields,
        rows: vec![],
    };
    let mut warm = Vec::new();
    for block in blocks {
        warm.push(crate::warm::shred::encode_block(&block, &types)?);
        for row in block.rows {
            let tail = row
                .properties
                .iter()
                .filter(|(p, _)| !block.promoted.contains(p))
                .map(|(p, v)| (format!("p_{p:08x}"), V::List(v.clone())))
                .collect();
            let mut r = vec![
                binary(row.entity.to_be_bytes()),
                V::I64(row.start),
                end(row.end),
                binary(p.source.schema.0.to_be_bytes()),
                V::Object(tail),
            ];
            for pred in cols.keys() {
                r.push(
                    row.properties
                        .get(pred)
                        .filter(|_| block.promoted.contains(pred))
                        .map_or(V::Null, |v| {
                            V::List(
                                v.iter()
                                    .map(|x| match x {
                                        V::U64(n) => binary(n.to_be_bytes()),
                                        v => v.clone(),
                                    })
                                    .collect(),
                            )
                        }),
                );
            }
            objects.rows.push(r);
        }
    }
    Ok(Tables {
        tables: [objects, stated, inferred],
        warm,
        registry,
    })
}
