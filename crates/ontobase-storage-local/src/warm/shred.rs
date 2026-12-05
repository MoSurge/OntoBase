//! Deterministic block formation of already authorized object projections.
use std::collections::{BTreeMap, BTreeSet};

use ontobase_traits::Result;

pub use super::object::{decode_block, encode_block};
use crate::invalid;

/// Float bits and decimal coefficients survive archival without JSON number coercions.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum WarmValue {
    Null,
    Bool(bool),
    U64(u64),
    I64(i64),
    F64(u64),
    TimestampNs(i64),
    Decimal { scaled: i128, scale: u8 },
    Utf8(String),
    Binary(Vec<u8>),
    List(Vec<WarmValue>),
    Object(BTreeMap<String, WarmValue>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObjectRow {
    pub entity: u64,
    pub start: i64,
    pub end: Option<i64>,
    pub properties: BTreeMap<u32, Vec<WarmValue>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockPlan {
    pub rows: Vec<ObjectRow>,
    pub promoted: BTreeSet<u32>,
}

impl BlockPlan {
    pub fn reconstruct(
        typed: BTreeMap<u32, Vec<WarmValue>>,
        overflow: BTreeMap<u32, Vec<WarmValue>>,
        promoted: &BTreeSet<u32>,
    ) -> Result<BTreeMap<u32, Vec<WarmValue>>> {
        if typed.keys().any(|k| !promoted.contains(k))
            || overflow.keys().any(|k| promoted.contains(k))
        {
            return Err(invalid(
                "warm block",
                "property stored outside its declared placement",
            ));
        }
        Ok(typed.into_iter().chain(overflow).collect())
    }
}

/// Persists alongside the catalog generation. Never recycle or cast a predicate to an Iceberg ID.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FieldRegistry(BTreeMap<u32, i32>);

impl FieldRegistry {
    pub fn restore(entries: BTreeMap<u32, i32>) -> Result<Self> {
        let unique: BTreeSet<_> = entries.values().copied().collect();
        if unique.len() != entries.len() || unique.first().is_some_and(|id| *id < 1024) {
            return Err(invalid(
                "field registry",
                "reserved or duplicate Iceberg field ID",
            ));
        }
        Ok(Self(entries))
    }
    pub fn entries(&self) -> &BTreeMap<u32, i32> {
        &self.0
    }
    pub fn register(&mut self, ids: impl IntoIterator<Item = u32>) -> Result<()> {
        let new: BTreeSet<_> = ids
            .into_iter()
            .filter(|id| !self.0.contains_key(id))
            .collect();
        let last = self.0.values().copied().max().unwrap_or(1023);
        if new.len() > (i32::MAX - last) as usize {
            return Err(invalid("field registry", "exhausted positive Iceberg IDs"));
        }
        self.0.extend(
            new.into_iter()
                .zip((i64::from(last) + 1..).map(|x| x as i32)),
        );
        Ok(())
    }
}

/// The collision tie-break uses the complete, unsigned, sorted predicate sequence.
pub fn plan_blocks(
    rows: Vec<ObjectRow>,
    core: &BTreeSet<u32>,
    rows_per_block: usize,
) -> Result<Vec<BlockPlan>> {
    plan_with_digest(rows, core, rows_per_block, |preds| {
        let mut h = blake3::Hasher::new();
        h.update(b"OntoBase/characteristic-set/1");
        for p in preds {
            h.update(&p.to_be_bytes());
        }
        *h.finalize().as_bytes()
    })
}

pub(super) fn plan_with_digest(
    rows: Vec<ObjectRow>,
    core: &BTreeSet<u32>,
    limit: usize,
    digest: impl Fn(&[u32]) -> [u8; 32],
) -> Result<Vec<BlockPlan>> {
    if !(1..=65_536).contains(&limit) {
        return Err(invalid("warm block", "row limit must be in 1..=65536"));
    }
    let mut indexed = Vec::with_capacity(rows.len());
    let mut bounds = BTreeMap::<u64, Vec<(i64, Option<i64>)>>::new();
    for mut row in rows {
        if row.end.is_some_and(|end| end <= row.start) {
            return Err(invalid("object row", "empty or inverted valid interval"));
        }
        bounds
            .entry(row.entity)
            .or_default()
            .push((row.start, row.end));
        for vals in row.properties.values_mut() {
            vals.sort_unstable();
            vals.dedup();
            if vals.is_empty() {
                return Err(invalid(
                    "object row",
                    "empty value set (use a list value for an empty list)",
                ));
            }
        }
        let keys: Vec<_> = row.properties.keys().copied().collect();
        indexed.push(((digest(&keys), keys, row.entity, row.start), row));
    }
    for intervals in bounds.values_mut() {
        intervals.sort_unstable();
        if intervals
            .windows(2)
            .any(|w| w[0].1.is_none_or(|end| end > w[1].0))
        {
            return Err(invalid("object row", "overlapping versions of an object"));
        }
    }
    indexed.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    let mut iter = indexed.into_iter().map(|(_, r)| r);
    let mut result = Vec::new();
    while iter.len() > 0 {
        let rows: Vec<_> = iter.by_ref().take(limit).collect();
        let mut counts = BTreeMap::<u32, usize>::new();
        for row in &rows {
            for p in row.properties.keys() {
                *counts.entry(*p).or_default() += 1;
            }
        }
        let mut promoted = core.clone();
        promoted.extend(
            counts
                .into_iter()
                .filter_map(|(p, n)| (n >= rows.len().div_ceil(20)).then_some(p)),
        );
        result.push(BlockPlan { rows, promoted });
    }
    Ok(result)
}
