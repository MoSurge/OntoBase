//! Lossless field materialization for legacy full-graph sealing and incremental compaction.
use crate::{
    SegmentReader, attach_extensions, backend, corrupt, search_fields, text,
    vector::v3::{SlotField, SlotIndex, SlotRow, SlotSpec, encode_slots},
};
use ontobase_traits::{media_v2 as v2, *};
use std::collections::BTreeMap;
pub type SlotKey = (PredId, u32, v2::Modality);
fn slot_key(field: &v2::FieldChange) -> SlotKey {
    (
        field.fact.predicate,
        field.model_id,
        field.format.modality(),
    )
}
fn physical(e: crate::SegmentError) -> Error {
    backend("read or encode vector slot", e)
}
pub fn fields(segment: &UnifiedSegment) -> Result<Vec<v2::FieldChange>> {
    let mut rows: Vec<_> = search_fields::fields(segment)?
        .into_iter()
        .map(Into::into)
        .collect();
    let reader = SegmentReader::open(segment).map_err(physical)?;
    if let Some(index) = SlotIndex::open(&reader).map_err(physical)? {
        for slot in index.fields() {
            for i in 0..slot.rows() {
                rows.push(
                    slot.row(u32::try_from(i).map_err(|_| corrupt("row index overflow"))?)
                        .map_err(physical)?,
                );
            }
        }
    }
    Ok(rows)
}

/// Retain existing layout for all-legacy input, otherwise encode all vector
/// slots together and bind the independently indexed text to the same ordinals.
pub fn seal(
    graph: UnifiedSegment,
    rows: &[v2::FieldChange],
    specs: &BTreeMap<SlotKey, SlotSpec>,
) -> Result<UnifiedSegment> {
    seal_with_analyzer(
        graph,
        rows,
        specs,
        &text::AnalyzerSpec::default_spec(),
        text::analyzer(),
    )
}

/// Use one versioned text analyzer alongside either legacy or revision 3 slots.
pub fn seal_with_analyzer(
    graph: UnifiedSegment,
    rows: &[v2::FieldChange],
    specs: &BTreeMap<SlotKey, SlotSpec>,
    spec: &text::AnalyzerSpec,
    analyzer: tantivy::tokenizer::TextAnalyzer,
) -> Result<UnifiedSegment> {
    let mut legacy_layout = rows.iter().all(|f| FieldFormat::try_from(f.format).is_ok());
    if legacy_layout {
        // An imported dense/L2 slot may have a non-default rotation. Revision 2
        // would select its own seed; preserve the imported physical definition.
        for spec in specs.values() {
            let standard = SlotSpec::new(spec.predicate, spec.model_id, spec.format, None)
                .map_err(physical)?;
            if standard.digest() != spec.digest() {
                legacy_layout = false;
                break;
            }
        }
    }
    if legacy_layout {
        let legacy = rows
            .iter()
            .cloned()
            .map(TryInto::try_into)
            .collect::<Result<Vec<_>>>()?;
        return search_fields::seal_with_analyzer(graph, &legacy, spec, analyzer);
    }
    let nodes = SegmentReader::open(&graph).map_err(physical)?;
    let mut groups = BTreeMap::<SlotKey, Vec<SlotRow<'_>>>::new();
    let mut text = Vec::new();
    for row in rows {
        if row.format == v2::FieldFormat::Text {
            text.push(row.clone().try_into()?);
            continue;
        }
        let ordinal = nodes
            .ordinal(row.fact.subject)
            .map_err(physical)?
            .ok_or_else(|| corrupt("missing vector owner"))?;
        groups.entry(slot_key(row)).or_default().push(SlotRow {
            ordinal,
            change: row,
        });
    }
    let mut slots = Vec::new();
    for (key, mut group) in groups {
        group.sort_unstable_by_key(|row| (row.ordinal, row.change.fact.valid.start()));
        slots.push(SlotField {
            spec: specs
                .get(&key)
                .ok_or_else(|| corrupt("missing vector definition"))?,
            rows: group,
        });
    }
    let blocks = encode_slots(nodes.header().tenant, graph.node_count, &slots).map_err(physical)?;
    let graph = if text.is_empty() {
        // Vector-only additions may extend an existing sealed text index.
        spec.validate()
            .map_err(|e| backend("validate text analyzer", e))?;
        graph
    } else {
        search_fields::seal_with_analyzer(graph, &text, spec, analyzer)?
    };
    attach_extensions(&graph, blocks).map_err(physical)
}
