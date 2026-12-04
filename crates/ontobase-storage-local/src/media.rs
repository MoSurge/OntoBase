//! Reconcile immutable model definitions across the journal and segment manifests.
use std::collections::BTreeMap;

use crate::{LocalStorage, backend, corrupt, invalid};
use ontobase_segment::{
    SegmentReader, search_fields,
    vector::VectorSpec,
    vector::v3::{SlotIndex, SlotSpec},
};
use ontobase_traits::{media_v2 as v2, *};

pub(crate) type SlotKey = (PredId, u32, v2::Modality);
pub(crate) type Specs = BTreeMap<SlotKey, SlotSpec>;

pub(crate) fn physical(e: ontobase_segment::SegmentError) -> Error {
    backend("read or encode vector slot", e)
}
pub(crate) fn slot_key(f: &v2::FieldChange) -> SlotKey {
    (f.fact.predicate, f.model_id, f.format.modality())
}

pub(crate) enum RegisteredSpec {
    Legacy(VectorSpec),
    Extended(SlotSpec),
}

fn legacy(predicate: PredId, model_id: u32, format: v2::FieldFormat) -> Option<VectorSpec> {
    let FieldFormat::Dense {
        dim,
        bit_width,
        metric,
    } = FieldFormat::try_from(format).ok()?
    else {
        return None;
    };
    Some(VectorSpec {
        predicate,
        model_id,
        dim,
        bit_width,
        metric,
    })
}

/// A compatible logical dense format can still carry custom coarse geometry.
fn legacy_geometry(s: &SlotSpec) -> Result<Option<VectorSpec>> {
    let Some(native) = legacy(s.predicate, s.model_id, s.format) else {
        return Ok(None);
    };
    let standard = SlotSpec::new(s.predicate, s.model_id, s.format, None).map_err(physical)?;
    Ok((standard.digest() == s.digest()).then_some(native))
}

pub(crate) fn vector_specs(segment: &UnifiedSegment) -> Result<Vec<RegisteredSpec>> {
    let reader = SegmentReader::open(segment).map_err(physical)?;
    // Validate the publication witnesses even for externally imported segments.
    let mut specs = search_fields::vector_specs(segment)?
        .into_iter()
        .map(RegisteredSpec::Legacy)
        .collect::<Vec<_>>();
    if let Some(index) = SlotIndex::open(&reader).map_err(physical)? {
        for field in index.fields() {
            specs.push(RegisteredSpec::Extended(field.spec.clone()));
        }
    }
    Ok(specs)
}

fn definition_key(scope: &[u8; 10], tag: u8, (p, model, modality): SlotKey) -> Vec<u8> {
    [
        scope.as_slice(),
        &[tag],
        &p.to_be_bytes(),
        &model.to_be_bytes(),
        &[modality.witness_tag()],
    ]
    .concat()
}
fn legacy_key(scope: &[u8; 10], p: PredId, model: u32) -> Vec<u8> {
    [
        scope.as_slice(),
        b"F",
        &p.to_be_bytes(),
        &model.to_be_bytes(),
    ]
    .concat()
}

impl LocalStorage {
    pub(crate) fn definition_at(&self, view: &SnapshotView, key: SlotKey) -> Result<Option<Bytes>> {
        let (branch, _) = self.pin(&view.branch, view.commit)?;
        let Some(epoch) = self
            .compaction_index
            .get(definition_key(&branch.scope, b'g', key))
            .map_err(|e| backend("read slot registration epoch", e))?
        else {
            return Ok(None);
        };
        if u64::from_be_bytes(crate::record::fixed(&epoch)?) > view.commit.0 {
            return Ok(None);
        }
        let spec = self
            .registered_slot(&branch.scope, key)?
            .ok_or_else(|| corrupt("definition missing at registered epoch"))?;
        Ok(Some(spec.canonical_definition().into()))
    }
    pub(crate) fn registered_slot(
        &self,
        scope: &[u8; 10],
        key: SlotKey,
    ) -> Result<Option<SlotSpec>> {
        let Some(bytes) = self
            .compaction_index
            .get(definition_key(scope, b'G', key))
            .map_err(|e| backend("read vector definition", e))?
        else {
            return Ok(None);
        };
        let Some((prefix, payload)) = bytes.split_at_checked(33) else {
            return Err(corrupt("truncated slot definition"));
        };
        if prefix[0] != 1 {
            return Err(corrupt("unknown slot definition version"));
        }
        let spec = SlotSpec::from_definition(payload).map_err(physical)?;
        if prefix[1..] != spec.digest()
            || (spec.predicate, spec.model_id, spec.format.modality()) != key
        {
            return Err(corrupt("slot definition digest or identity"));
        }
        Ok(Some(spec))
    }

    fn specs_for_fields(&self, scope: &[u8; 10], fields: &[v2::FieldChange]) -> Result<Specs> {
        let mut specs = Specs::new();
        for field in fields.iter().filter(|f| f.format != v2::FieldFormat::Text) {
            let key = slot_key(field);
            let spec = match specs.entry(key) {
                std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::btree_map::Entry::Vacant(entry) => {
                    let prefix = match field.format {
                        v2::FieldFormat::Matryoshka { prefix_dim, .. } => Some(prefix_dim),
                        _ => None,
                    };
                    entry.insert(match self.registered_slot(scope, key)? {
                        Some(spec) => spec,
                        None => SlotSpec::new(key.0, key.1, field.format, prefix)
                            .map_err(|e| invalid("vector definition", e.to_string()))?,
                    })
                }
            };
            if spec.format != field.format {
                return Err(invalid(
                    "vector definition",
                    "format differs for a registered slot",
                ));
            }
            spec.validate_field(field)
                .map_err(|e| invalid("vector field", e.to_string()))?;
        }
        Ok(specs)
    }

    /// `F` remains an exact dense/SquaredL2 definition with its original six bytes.
    /// New semantic definitions under `G` include the actual FDE coefficients.
    pub(crate) fn stage_media_specs(
        &self,
        batch: &mut fjall::OwnedWriteBatch,
        scope: &[u8; 10],
        commit: CommitEpoch,
        specs: &[RegisteredSpec],
    ) -> Result<()> {
        let mut extended = false;
        let mut formats = BTreeMap::new();
        for def in specs {
            let (key, format, fingerprint) = match def {
                RegisteredSpec::Legacy(s) => (
                    (s.predicate, s.model_id, v2::Modality::Dense),
                    v2::FieldFormat::Dense {
                        dim: s.dim,
                        bit_width: s.bit_width,
                        metric: s.metric.into(),
                    },
                    None,
                ),
                RegisteredSpec::Extended(s) => (
                    (s.predicate, s.model_id, s.format.modality()),
                    s.format,
                    legacy_geometry(s)?.is_none().then(|| s.digest()),
                ),
            };
            if formats
                .insert(key, (format, fingerprint))
                .is_some_and(|prior| prior != (format, fingerprint))
            {
                return Err(invalid(
                    "vector model",
                    "conflicting formats within transaction",
                ));
            }
            let old = match def {
                RegisteredSpec::Legacy(s) => {
                    if let Some(previous) = self.registered_slot(scope, key)?
                        && legacy_geometry(&previous)? != Some(*s)
                    {
                        return Err(invalid("vector model", "stored definition differs"));
                    }
                    Some(*s)
                }
                RegisteredSpec::Extended(s) => {
                    let key = (s.predicate, s.model_id, s.format.modality());
                    let digest = s.digest();
                    extended = true;
                    let old = legacy_geometry(s)?;
                    if old.is_none()
                        && key.2 == v2::Modality::Dense
                        && self
                            .compaction_index
                            .contains_key(legacy_key(scope, key.0, key.1))
                            .map_err(|e| backend("read legacy definition", e))?
                    {
                        return Err(invalid(
                            "vector model",
                            "legacy dense specification conflicts",
                        ));
                    }
                    let gkey = definition_key(scope, b'G', key);
                    match self
                        .compaction_index
                        .get(&gkey)
                        .map_err(|e| backend("read registered definition", e))?
                    {
                        Some(stored)
                            if stored.first() != Some(&1) || stored.get(1..33) != Some(&digest) =>
                        {
                            return Err(invalid("vector model", "stored definition differs"));
                        }
                        Some(_) => {}
                        None => {
                            let mut value = vec![1];
                            value.extend(digest);
                            value.extend(s.canonical_definition());
                            crate::check_value_size("slot definition", value.len())?;
                            batch.insert(&self.compaction_index, gkey, value);
                            batch.insert(
                                &self.compaction_index,
                                definition_key(scope, b'g', key),
                                commit.0.to_be_bytes(),
                            );
                        }
                    }
                    old
                }
            };
            if let Some(s) = old {
                let key = legacy_key(scope, s.predicate, s.model_id);
                let value = [s.dim.to_be_bytes().as_slice(), &[s.bit_width, 1]].concat();
                match self
                    .compaction_index
                    .get(&key)
                    .map_err(|e| backend("read legacy definition", e))?
                {
                    Some(old) if old.as_ref() != value => {
                        return Err(invalid("vector model", "stored definition differs"));
                    }
                    Some(_) => {}
                    None => batch.insert(&self.compaction_index, key, value),
                }
            }
        }
        if extended {
            let mut config = vec![2];
            for p in &self.pos {
                config.extend(p.to_be_bytes());
            }
            batch.insert(&self.settings, "format-pos", config);
        }
        Ok(())
    }

    pub(crate) fn prepare_media(
        &self,
        scope: &[u8; 10],
        tenant: TenantId,
        media: &v2::MediaBatch,
    ) -> Result<(Vec<u8>, Vec<RegisteredSpec>)> {
        let specs = self.specs_for_fields(scope, &media.fields)?;
        let mut compatible = Vec::with_capacity(specs.len());
        for spec in specs.values() {
            if let Some(native) = legacy_geometry(spec)? {
                compatible.push(RegisteredSpec::Legacy(native));
            }
        }
        if compatible.len() == specs.len() {
            let old = MediaBatch {
                nodes: media.nodes.clone(),
                fields: media
                    .fields
                    .iter()
                    .cloned()
                    .map(TryInto::try_into)
                    .collect::<Result<_>>()?,
            };
            return Ok((crate::journal::encode_media(tenant, &old)?, compatible));
        }
        let bytes = crate::media_wal::encode(tenant, media, &specs)?;
        Ok((
            bytes,
            specs.into_values().map(RegisteredSpec::Extended).collect(),
        ))
    }

    pub(crate) fn seal_fields(
        &self,
        scope: &[u8; 10],
        graph: UnifiedSegment,
        rows: &[v2::FieldChange],
    ) -> Result<UnifiedSegment> {
        let specs = self.specs_for_fields(scope, rows)?;
        ontobase_segment::search_fields_v2::seal(graph, rows, &specs)
    }
}
