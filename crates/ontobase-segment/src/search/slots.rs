//! Authorized multi-slot search, shared by MCP and the embedded runtime.
use super::*;
use std::cmp::Ordering;

#[cfg(test)]
mod tests;

struct Eligible<'a> {
    witness: &'a FieldChange,
    original: Original<'a>,
}
enum Original<'a> {
    Slot(&'a v3::Slot, u32),
    Legacy(&'a vector::DenseField, u32),
    Hot(&'a FieldValue),
}
impl Original<'_> {
    fn score(&self, format: FieldFormat, query: &FieldValue) -> Result<f64> {
        match self {
            Self::Slot(slot, i) => slot.exact(*i, query).map_err(physical),
            Self::Legacy(field, i) => {
                let FieldValue::Dense(q) = query else {
                    return Err(corrupt("legacy binding is not dense"));
                };
                vector::squared_l2(q, &field.values(*i).map_err(physical)?).map_err(physical)
            }
            Self::Hot(value) => v3::exact_score_for(format, query, value).map_err(physical),
        }
    }
    fn items(&self) -> Result<u32> {
        match self {
            Self::Slot(slot, row) => slot.item_count(*row).map_err(physical),
            Self::Hot(FieldValue::MultiVector(tokens)) => {
                u32::try_from(tokens.len()).map_err(|_| corrupt("token count overflow"))
            }
            _ => Ok(1),
        }
    }
}
fn spend(remaining: &mut usize, amount: usize) -> Result<()> {
    *remaining = remaining.checked_sub(amount).ok_or_else(|| {
        invalid(
            "vector budget",
            "authorized scoring exceeds component budget",
        )
    })?;
    Ok(())
}
fn compare(a: f64, b: f64, ascending: bool) -> Ordering {
    if ascending {
        a.total_cmp(&b)
    } else {
        b.total_cmp(&a)
    }
}

fn nominate<'a>(
    rows: Vec<Eligible<'a>>,
    spec: &v3::SlotSpec,
    query: &FieldValue,
    ascending: bool,
    remaining: &mut usize,
) -> Result<Vec<Eligible<'a>>> {
    let budget = spec.search_budget();
    let hard_cap = budget.max_rerank.min(budget.max_scores);
    if rows.len() <= spec.rerank_limit(rows.len()).min(hard_cap) {
        return Ok(rows);
    }
    if rows.len() > budget.max_scores {
        return Err(invalid(
            "vector budget",
            "visible coarse scoring exceeds limit",
        ));
    }
    let query_items = match query {
        FieldValue::MultiVector(tokens) => tokens.len(),
        _ => 1,
    };
    spend(
        remaining,
        spec.encoding_work(query_items).map_err(query_error)?,
    )?;
    let prepared = v3::PreparedCoarse::new(spec, query).map_err(query_error)?;
    let mut best = BTreeMap::<NodeId, (f64, Eligible<'_>)>::new();
    for row in rows {
        spend(remaining, spec.index_dim as usize)?;
        let score = match &row.original {
            Original::Slot(slot, index) => prepared.estimate(slot, *index).map_err(physical)?,
            Original::Hot(value) => {
                spend(
                    remaining,
                    spec.encoding_work(row.original.items()? as usize)
                        .map_err(physical)?,
                )?;
                prepared.estimate_hot(value).map_err(physical)?
            }
            Original::Legacy(field, i) => {
                spend(remaining, spec.encoding_work(1).map_err(physical)?)?;
                let value = FieldValue::Dense(field.values(*i).map_err(physical)?.into());
                prepared.estimate_hot(&value).map_err(physical)?
            }
        };
        let id = row.witness.fact.subject;
        let stable = |r: &Eligible<'_>| (r.witness.fact.valid.start(), r.witness.fact.handle.id);
        if best.get(&id).is_none_or(|(old, other)| {
            compare(score, *old, ascending)
                .then_with(|| stable(&row).cmp(&stable(other)))
                .is_lt()
        }) {
            best.insert(id, (score, row));
        }
    }
    let limit = spec.rerank_limit(best.len()).min(hard_cap);
    let mut selected: Vec<_> = best.into_values().collect();
    selected.sort_unstable_by(|(a, x), (b, y)| {
        compare(*a, *b, ascending).then_with(|| x.witness.fact.subject.cmp(&y.witness.fact.subject))
    });
    Ok(selected
        .into_iter()
        .take(limit)
        .map(|(_, row)| row)
        .collect())
}

impl SnapshotSearch {
    /// Opt-in dense/MRL scan over the authorized, version-resolved snapshot.
    /// One score cap and one shortlist span all segments and L0. The exact
    /// option evaluates every eligible version, retaining historical slices.
    pub fn dense_with_options(
        &self,
        predicate: PredId,
        model: u32,
        format: FieldFormat,
        query: &FieldValue,
        k: usize,
        options: v3::DenseSearchOptions,
    ) -> Result<Vec<SearchHit>> {
        let metric = match format {
            FieldFormat::Dense { metric, .. } | FieldFormat::Matryoshka { metric, .. } => metric,
            _ => {
                return Err(invalid(
                    "dense search",
                    "dense or Matryoshka field required",
                ));
            }
        };
        v3::validate_query(format, query).map_err(query_error)?;
        let key = (predicate, model, Modality::Dense);
        let hot = self
            .hot
            .iter()
            .filter(|f| (f.fact.predicate, f.model_id, f.format.modality()) == key);
        let count = self
            .parts
            .iter()
            .filter_map(|p| p.vector_mask.get(&key))
            .try_fold(hot.clone().count(), |n, m| n.checked_add(m.len() as usize))
            .ok_or_else(|| invalid("dense search", "population overflow"))?;
        let limit = options.shortlist(count, k).map_err(query_error)?;
        if limit == 0 {
            return Ok(Vec::new());
        }
        let ascending = metric == VectorMetric::SquaredL2;
        let spec = v3::SlotSpec::new(predicate, model, format, None).map_err(query_error)?;
        let coarse = (limit < count)
            .then(|| v3::PreparedCoarse::new(&spec, query))
            .transpose()
            .map_err(query_error)?;
        let estimate = |v: &FieldValue| -> Result<f64> {
            match &coarse {
                None => Ok(0.),
                Some(q) => {
                    let x = q.estimate_hot(v).map_err(physical)?;
                    Ok(if ascending { x } else { -x })
                }
            }
        };
        let mut rows = Vec::new();
        for part in &self.parts {
            let Some(mask) = part.vector_mask.get(&key).filter(|m| !m.is_empty()) else {
                continue;
            };
            let fields = &part.fields.vectors[&key];
            if let Some(slot) = part
                .slots
                .as_ref()
                .and_then(|s| s.field(predicate, model, key.2))
            {
                if slot.spec.format != format {
                    return Err(corrupt("snapshot slot format mismatch"));
                }
                // A global top-C row is necessarily in its local top-C.
                // Slot ordinals and starts are in canonical witness order.
                let local = if let Some(q) = &coarse {
                    slot.dense_candidates(q, mask, limit).map_err(physical)?
                } else {
                    mask.iter().map(|i| (i, 0.)).collect()
                };
                for (i, cost) in local {
                    rows.push((
                        cost,
                        Eligible {
                            witness: &fields[i as usize],
                            original: Original::Slot(slot, i),
                        },
                    ));
                }
            } else {
                let legacy = part
                    .vectors
                    .as_ref()
                    .and_then(|v| v.field(predicate, model))
                    .ok_or_else(|| corrupt("missing dense field"))?;
                for i in mask {
                    let witness = &fields[i as usize];
                    if witness.format != format {
                        return Err(corrupt("legacy slot format mismatch"));
                    }
                    let cost = if coarse.is_some() {
                        estimate(&FieldValue::Dense(
                            legacy.values(i).map_err(physical)?.into(),
                        ))?
                    } else {
                        0.
                    };
                    rows.push((
                        cost,
                        Eligible {
                            witness,
                            original: Original::Legacy(legacy, i),
                        },
                    ));
                }
            }
        }
        for f in hot {
            if f.format != format {
                return Err(corrupt("L0 slot format mismatch"));
            }
            let v = f
                .value
                .as_ref()
                .ok_or_else(|| corrupt("missing L0 field"))?;
            rows.push((
                estimate(v)?,
                Eligible {
                    witness: f,
                    original: Original::Hot(v),
                },
            ));
        }
        if rows.len() > limit {
            let stable = |r: &Eligible<'_>| {
                let f = &r.witness.fact;
                (f.subject, f.valid.start(), f.handle.id)
            };
            rows.select_nth_unstable_by(limit, |(a, x), (b, y)| {
                a.total_cmp(b).then_with(|| stable(x).cmp(&stable(y)))
            });
            rows.truncate(limit);
        }
        let mut hits = Vec::new();
        for (_, row) in rows {
            let score = row.original.score(row.witness.format, query)?;
            self.visible.emit(&mut hits, row.witness, score);
        }
        Ok(ranked(hits, k, ascending))
    }

    /// Apply a catalog type filter to a single already-authorized ranking.
    pub fn restrict_slot(
        &mut self,
        predicate: PredId,
        model: u32,
        modality: Modality,
        mut keep: impl FnMut(&FactRecord) -> bool,
    ) {
        let key = (predicate, model, modality);
        self.hot.retain(|f| {
            (f.fact.predicate, f.model_id, f.format.modality()) != key || keep(&f.fact)
        });
        for part in &mut self.parts {
            if let Some(mask) = part.vector_mask.get_mut(&key) {
                let witnesses = &part.fields.vectors[&key];
                let removed: Vec<_> = mask
                    .iter()
                    .filter(|&i| !keep(&witnesses[i as usize].fact))
                    .collect();
                for i in removed {
                    mask.remove(i);
                }
            }
        }
    }
    /// Bind all authorized field versions consulted in shortlisting, including
    /// alternatives removed by the candidate cap. Traversal order and physical
    /// placement must not change the decision transcript.
    pub fn slot_evidence(
        &self,
        predicate: PredId,
        model: u32,
        modality: Modality,
    ) -> ([u8; 32], TrustTier) {
        let key = (predicate, model, modality);
        let mut ids = BTreeSet::new();
        let mut trust = TrustTier::SystemVerified;
        let mut record = |field: &FieldChange| {
            ids.insert(field.fact.handle.id);
            trust = trust.combine(field.fact.handle.trust);
        };
        for part in &self.parts {
            if let Some(mask) = part.vector_mask.get(&key) {
                for i in mask {
                    record(&part.fields.vectors[&key][i as usize]);
                }
            }
        }
        for field in &self.hot {
            if (
                field.fact.predicate,
                field.model_id,
                field.format.modality(),
            ) == key
            {
                record(field);
            }
        }
        let mut digest = blake3::Hasher::new();
        digest.update(b"OntoBase/authorized-slot/v1");
        digest
            .update(&predicate.to_be_bytes())
            .update(&model.to_be_bytes())
            .update(&[modality.witness_tag()]);
        for id in ids {
            digest.update(&id.to_be_bytes());
        }
        (*digest.finalize().as_bytes(), trust)
    }
    /// Score only authorized field versions. Even a graph masked at scoring time can
    /// expose hidden geometry through its entry points and pruning decisions.
    pub async fn grounded_slot(
        &self,
        storage: &dyn StorageBackend,
        predicate: PredId,
        model: u32,
        format: FieldFormat,
        query: &FieldValue,
        remaining: &mut usize,
    ) -> Result<Vec<SearchHit>> {
        v3::validate_query(format, query).map_err(query_error)?;
        let key = (predicate, model, format.modality());
        let sealed_count = self
            .parts
            .iter()
            .filter_map(|p| p.vector_mask.get(&key))
            .map(|m| m.len() as usize)
            .sum::<usize>();
        let hot_count = self
            .hot
            .iter()
            .filter(|f| (f.fact.predicate, f.model_id, f.format.modality()) == key)
            .count();
        // A plugin can provide originals without a canonical parameter family.
        // In that case use budgeted exact scoring on both hot and sealed rows.
        let count = sealed_count.saturating_add(hot_count);
        let needs_definition = match format {
            FieldFormat::MultiVector { .. } => count > 1,
            FieldFormat::Dense { .. } | FieldFormat::Matryoshka { .. } => count > 128,
            _ => false,
        };
        let spec = if matches!(self.visible, HitIntervals::Point(_)) && needs_definition {
            match storage
                .media_slot_definition(&self.snapshot, predicate, model, key.2)
                .await
            {
                Ok(Some(bytes)) => {
                    let stored = v3::SlotSpec::from_definition(&bytes).map_err(physical)?;
                    if stored.predicate != predicate
                        || stored.model_id != model
                        || stored.format != format
                    {
                        return Err(corrupt("snapshot vector definition mismatch"));
                    }
                    Some(stored)
                }
                Ok(None) | Err(Error::Unsupported { .. }) => None,
                Err(e) => return Err(e),
            }
        } else {
            None
        };
        self.grounded_field(
            predicate,
            model,
            Some(format),
            query,
            remaining,
            spec.as_ref(),
        )
    }

    /// Legacy catalogs bind the dimension and squared-L2 metric; the original
    /// v1 wire format allows the code width to differ between model IDs.
    pub fn grounded_vectors(
        &self,
        predicate: PredId,
        model: u32,
        query: &[f32],
        max_components: usize,
    ) -> Result<Vec<SearchHit>> {
        let mut remaining = max_components;
        self.grounded_legacy(predicate, model, query, &mut remaining)
    }

    pub fn grounded_legacy(
        &self,
        predicate: PredId,
        model: u32,
        query: &[f32],
        remaining: &mut usize,
    ) -> Result<Vec<SearchHit>> {
        self.grounded_field(
            predicate,
            model,
            None,
            &FieldValue::Dense(query.into()),
            remaining,
            None,
        )
    }

    fn grounded_field(
        &self,
        predicate: PredId,
        model: u32,
        requested: Option<FieldFormat>,
        query: &FieldValue,
        remaining: &mut usize,
        registered: Option<&v3::SlotSpec>,
    ) -> Result<Vec<SearchHit>> {
        let format = match (requested, query) {
            (Some(f), _) => f,
            (None, FieldValue::Dense(v)) => FieldFormat::Dense {
                dim: u32::try_from(v.len())
                    .map_err(|_| invalid("vector", "dimension exceeds bound"))?,
                bit_width: 4,
                metric: VectorMetric::SquaredL2,
            },
            _ => return Err(invalid("vector", "legacy dense query expected")),
        };
        v3::validate_query(format, query).map_err(query_error)?;
        let key = (predicate, model, format.modality());
        let accepts = |f: FieldFormat| {
            if let Some(exact) = requested {
                return exact == f;
            }
            matches!(f, FieldFormat::Dense { dim, metric: VectorMetric::SquaredL2, .. } if matches!(query, FieldValue::Dense(q) if q.len() == dim as usize))
        };
        let ascending = matches!(
            format,
            FieldFormat::Dense {
                metric: VectorMetric::SquaredL2,
                ..
            } | FieldFormat::Matryoshka {
                metric: VectorMetric::SquaredL2,
                ..
            } | FieldFormat::Binary {
                metric: VectorMetric::Hamming,
                ..
            }
        );
        let mut rows = Vec::new();
        for part in &self.parts {
            let Some(mask) = part.vector_mask.get(&key) else {
                continue;
            };
            if mask.is_empty() {
                continue;
            }
            let witnesses = &part.fields.vectors[&key];
            if let Some(slot) = part
                .slots
                .as_ref()
                .and_then(|s| s.field(predicate, model, key.2))
            {
                if !accepts(slot.spec.format) {
                    return Err(corrupt("catalog vector slot definition differs"));
                }
                for i in mask {
                    rows.push(Eligible {
                        witness: &witnesses[i as usize],
                        original: Original::Slot(slot, i),
                    });
                }
            } else {
                let field = part
                    .vectors
                    .as_ref()
                    .and_then(|idx| idx.field(predicate, model))
                    .ok_or_else(|| corrupt("missing vector slot"))?;
                for i in mask {
                    let witness = &witnesses[i as usize];
                    if !accepts(witness.format) {
                        return Err(corrupt("catalog vector slot definition differs"));
                    }
                    rows.push(Eligible {
                        witness,
                        original: Original::Legacy(field, i),
                    });
                }
            }
        }
        for f in &self.hot {
            if (f.fact.predicate, f.model_id, f.format.modality()) != key {
                continue;
            }
            if !accepts(f.format) {
                return Err(corrupt("catalog L0 slot definition differs"));
            }
            let value = f
                .value
                .as_ref()
                .ok_or_else(|| corrupt("L0 field missing its value"))?;
            rows.push(Eligible {
                witness: f,
                original: Original::Hot(value),
            });
        }
        let mut hits = Vec::new();
        // Bound the shortlist across L0 and all segments using the stored
        // policy and authorized population. Keep historical fragments intact.
        if let Some(spec) = registered {
            rows = nominate(rows, spec, query, ascending, remaining)?;
        }
        for row in rows {
            let items = row.original.items()?;
            spend(
                remaining,
                v3::component_work(format, query, items).map_err(query_error)?,
            )?;
            let score = row.original.score(row.witness.format, query)?;
            self.visible.emit(&mut hits, row.witness, score);
        }
        Ok(ranked(hits, usize::MAX, ascending))
    }
}
