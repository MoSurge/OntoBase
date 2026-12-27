//! Search rows retain the original fact witness for each logical field version.
//! A witness block stores no vector components or document body.
use crate::{
    ExtensionBlock, SegmentReader, attach_extensions, backend, corrupt, format::TEXT, invalid,
    text, vector, witness,
};
use ontobase_traits::*;
use std::{collections::BTreeMap, sync::Arc};

const VECTOR_WITNESS: u32 = 0x105;
const TEXT_WITNESS: u32 = 0x183;
type FieldId = (PredId, u32);
type DenseInput<'a> = (LocalOrdinal, &'a FieldChange, &'a [f32]);

fn physical(e: crate::SegmentError) -> Error {
    backend("read OSEG search index", e)
}
fn text_error(e: text::TextError) -> Error {
    backend("read OSEG text index", e)
}

pub(crate) struct StoredFields {
    pub(crate) vectors: BTreeMap<FieldId, Vec<FieldChange>>,
    pub(crate) texts: Vec<FieldChange>,
}

fn read_rows(r: &SegmentReader<'_>, kind: u32) -> Result<Vec<FieldChange>> {
    let block = r
        .extension(kind)
        .ok_or_else(|| corrupt("missing field authorization witnesses"))?;
    let mut c = witness::Cursor(&block.bytes);
    let mut fields = Vec::new();
    for _ in 0..block.count {
        let field = witness::read_witness(&mut c, r.header().tenant)?;
        if (kind == TEXT_WITNESS) != (field.format == FieldFormat::Text)
            || r.ordinal(field.fact.subject).map_err(physical)?.is_none()
        {
            return Err(corrupt("field binding outside owner or modality"));
        }
        fields.push(field);
    }
    if !c.0.is_empty() {
        return Err(corrupt("trailing field witnesses"));
    }
    Ok(fields)
}

impl StoredFields {
    pub(crate) fn open(r: &SegmentReader<'_>) -> Result<Self> {
        let caps = r.header().capabilities;
        let mut vectors: BTreeMap<FieldId, Vec<FieldChange>> = BTreeMap::new();
        if caps & 4 != 0 && caps & 0x10 == 0 {
            for field in read_rows(r, VECTOR_WITNESS)? {
                vectors
                    .entry((field.fact.predicate, field.model_id))
                    .or_default()
                    .push(field);
            }
        }
        let texts = if caps & TEXT != 0 {
            read_rows(r, TEXT_WITNESS)?
        } else {
            Vec::new()
        };
        Ok(Self { vectors, texts })
    }
    pub(crate) fn check(
        &self,
        r: &SegmentReader<'_>,
        vectors: Option<&vector::VectorIndex>,
        text: Option<&text::TextIndex>,
    ) -> Result<()> {
        if vectors.map_or(0, |v| v.fields().count()) != self.vectors.len() {
            return Err(corrupt("missing vector witness group"));
        }
        for (&(predicate, model), witnesses) in &self.vectors {
            let field = vectors
                .and_then(|v| v.field(predicate, model))
                .ok_or_else(|| corrupt("unbound vector witnesses"))?;
            let spec = field.spec;
            let format = FieldFormat::Dense {
                dim: spec.dim,
                bit_width: spec.bit_width,
                metric: spec.metric,
            };
            if field.rows() != witnesses.len() {
                return Err(corrupt("vector witness count"));
            }
            for (i, witness) in witnesses.iter().enumerate() {
                let (ord, start) = field.identity(i as u32).map_err(physical)?;
                if witness.format != format
                    || witness.fact.subject != r.node(ord).map_err(physical)?
                    || witness.fact.valid.start() != start
                {
                    return Err(corrupt("vector witness binding"));
                }
            }
        }
        if text.map_or(0, |index| index.rows()) != self.texts.len() {
            return Err(corrupt("invalid text witness count"));
        }
        if let Some(index) = text {
            let mut prior = None;
            for (row, witness) in self.texts.iter().enumerate() {
                let key = witness.key();
                let ord = index.ordinal(row as u32).map_err(text_error)?;
                if prior.is_some_and(|p| p >= key)
                    || witness.fact.subject != r.node(ord).map_err(physical)?
                {
                    return Err(corrupt("invalid text witness binding"));
                }
                prior = Some(key);
            }
        }
        Ok(())
    }
}

// Storage admission checks schema, metadata and ACL bindings without running
// an analyzer. Querying or rewriting still requires the exact registry entry.
fn validate_text(segment: &UnifiedSegment, caps: u32) -> Result<Option<text::TextIndex>> {
    if caps & TEXT == 0 {
        return Ok(None);
    }
    text::TextIndex::open_for_validation(segment)
        .map(Some)
        .map_err(text_error)
}

pub(crate) fn validate(segment: &UnifiedSegment, r: &SegmentReader<'_>) -> Result<()> {
    if let Some(index) = vector::v3::SlotIndex::open(r).map_err(physical)? {
        index.validate(r).map_err(physical)?;
    }
    let index = vector::VectorIndex::open(r).map_err(physical)?;
    if let Some(index) = &index {
        index.validate().map_err(physical)?;
    }
    let caps = r.header().capabilities;
    let text = validate_text(segment, caps)?;
    // Index builders may authenticate standalone physical blocks. Publishing
    // or reading a field-bearing snapshot additionally requires the ACL rows.
    if r.extension(VECTOR_WITNESS).is_some() || r.extension(TEXT_WITNESS).is_some() {
        StoredFields::open(r)?.check(r, index.as_ref(), text.as_ref())?;
    }
    Ok(())
}

fn block<'a>(
    kind: u32,
    tenant: TenantId,
    fields: impl Iterator<Item = &'a FieldChange>,
) -> Result<ExtensionBlock> {
    let mut bytes = Vec::new();
    let mut count = 0;
    for field in fields {
        witness::write_witness(&mut bytes, tenant, field)?;
        count += 1;
    }
    Ok(ExtensionBlock {
        kind,
        count,
        bytes: bytes.into(),
    })
}

/// A published field index must bind every search row to a fact witness.
/// Called when admitting an externally assembled manifest.
pub fn vector_specs(segment: &UnifiedSegment) -> Result<Vec<vector::VectorSpec>> {
    let r = SegmentReader::open(segment).map_err(physical)?;
    let fields = StoredFields::open(&r)?;
    let idx = vector::VectorIndex::open(&r).map_err(physical)?;
    let text = validate_text(segment, r.header().capabilities)?;
    fields.check(&r, idx.as_ref(), text.as_ref())?;
    Ok(idx
        .iter()
        .flat_map(|index| index.fields())
        .map(|f| f.spec)
        .collect())
}

pub fn seal(graph: UnifiedSegment, fields: &[FieldChange]) -> Result<UnifiedSegment> {
    seal_with_analyzer(
        graph,
        fields,
        &text::AnalyzerSpec::default_spec(),
        text::analyzer(),
    )
}

/// Seal every text field with the same analyzer and retain its fact witness.
/// Callers must bind the same implementation to this profile and epoch on read.
pub fn seal_with_analyzer(
    graph: UnifiedSegment,
    fields: &[FieldChange],
    spec: &text::AnalyzerSpec,
    analyzer: tantivy::tokenizer::TextAnalyzer,
) -> Result<UnifiedSegment> {
    spec.validate().map_err(text_error)?;
    let r = SegmentReader::open(&graph).map_err(physical)?;
    if r.header().capabilities != 3 {
        return Err(invalid(
            "graph",
            "expected a fresh graph segment when sealing fields",
        ));
    }
    if fields.is_empty() {
        return Ok(graph);
    }
    let mut vectors: BTreeMap<FieldId, Vec<DenseInput<'_>>> = BTreeMap::new();
    let mut docs = Vec::new();
    for field in fields {
        let ordinal = r
            .ordinal(field.fact.subject)
            .map_err(physical)?
            .ok_or_else(|| corrupt("unowned search field"))?;
        match (&field.value, field.format) {
            (Some(FieldValue::Dense(v)), FieldFormat::Dense { .. }) => vectors
                .entry((field.fact.predicate, field.model_id))
                .or_default()
                .push((ordinal, field, v)),
            (Some(FieldValue::Text(doc)), FieldFormat::Text) => {
                docs.push((ordinal, field, doc.as_ref()))
            }
            _ => {
                return Err(invalid(
                    "field",
                    "sealed row requires a payload matching its format",
                ));
            }
        }
    }
    let mut blocks = Vec::new();
    if !vectors.is_empty() {
        let mut batches = Vec::new();
        for (&(predicate, model_id), group) in &mut vectors {
            group.sort_unstable_by_key(|(ord, f, _)| (*ord, f.fact.valid.start()));
            let format = group[0].1.format;
            let FieldFormat::Dense {
                dim,
                bit_width,
                metric,
            } = format
            else {
                return Err(corrupt("unexpected vector format"));
            };
            if group.iter().any(|(_, f, _)| f.format != format) {
                return Err(invalid(
                    "vector",
                    "one predicate and model has incompatible formats",
                ));
            }
            let spec = vector::VectorSpec {
                predicate,
                model_id,
                dim,
                bit_width,
                metric,
            };
            let rows = group
                .iter()
                .map(|(ordinal, f, values)| vector::VectorRow {
                    ordinal: *ordinal,
                    valid_start: f.fact.valid.start(),
                    values,
                })
                .collect();
            batches.push(vector::VectorField { spec, rows });
        }
        blocks.extend(vector::encode_fields(graph.node_count, &batches).map_err(physical)?);
        blocks.push(block(
            VECTOR_WITNESS,
            r.header().tenant,
            vectors.values().flatten().map(|(_, f, _)| *f),
        )?);
    }
    if !docs.is_empty() {
        docs.sort_unstable_by_key(|(_, f, _)| f.key());
        let payloads = docs
            .iter()
            .map(|(ord, _, value)| (*ord, *value))
            .collect::<Vec<_>>();
        let text_blocks =
            text::build_text_blocks_with_analyzer(graph.node_count, &payloads, spec, analyzer)
                .map_err(text_error)?;
        blocks.extend(text_blocks);
        blocks.push(block(
            TEXT_WITNESS,
            r.header().tenant,
            docs.iter().map(|(_, f, _)| *f),
        )?);
    }
    attach_extensions(&graph, blocks).map_err(physical)
}

/// Read original payloads when rewriting affected runs. Search uses the
/// independently mapped indexes and only materializes witnesses.
pub fn fields(segment: &UnifiedSegment) -> Result<Vec<FieldChange>> {
    let r = SegmentReader::open(segment).map_err(physical)?;
    let stored = StoredFields::open(&r)?;
    let index = vector::VectorIndex::open(&r).map_err(physical)?;
    let mut out = Vec::new();
    for ((predicate, model_id), group) in stored.vectors {
        let dense = index
            .as_ref()
            .and_then(|i| i.field(predicate, model_id))
            .ok_or_else(|| corrupt("missing vector field"))?;
        if dense.rows() != group.len() {
            return Err(corrupt("vector witness count"));
        }
        for (i, mut field) in group.into_iter().enumerate() {
            let row = u32::try_from(i).map_err(|_| corrupt("vector row overflow"))?;
            let (ordinal, start) = dense.identity(row).map_err(physical)?;
            if r.node(ordinal).map_err(physical)? != field.fact.subject
                || field.fact.valid.start() != start
            {
                return Err(corrupt("vector witness identity"));
            }
            field.value = Some(FieldValue::Dense(
                dense.values(row).map_err(physical)?.into(),
            ));
            out.push(field);
        }
    }
    if r.header().capabilities & TEXT != 0 {
        let idx = text::TextIndex::open(segment).map_err(text_error)?;
        if idx.rows() != stored.texts.len() {
            return Err(corrupt("text witness count"));
        }
        for (i, mut field) in stored.texts.into_iter().enumerate() {
            let row = u32::try_from(i).map_err(|_| corrupt("text row overflow"))?;
            let ordinal = idx.ordinal(row).map_err(text_error)?;
            if r.node(ordinal).map_err(physical)? != field.fact.subject {
                return Err(corrupt("text witness identity"));
            }
            field.value = Some(FieldValue::Text(Arc::from(
                idx.document(row).map_err(text_error)?,
            )));
            out.push(field);
        }
    }
    Ok(out)
}
