//! Incremental compaction of manifest-owned, disjoint NodeId ranges.
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    sync::atomic::Ordering,
};

use ontobase_id::Value;
use ontobase_segment::{Direction, SegmentReader, encode_segment};
use ontobase_traits::*;

use crate::{
    LocalStorage, Published, backend, check_head, corrupt, invalid, overlay::Overlay, persist,
    record,
};

pub(crate) const MAX_SEGMENTS: usize = 8;

use crate::journal::CommitDelta;
pub use ontobase_traits::{CompactionOptions, CompactionReport};

fn segment_error(e: ontobase_segment::SegmentError) -> Error {
    backend("compact immutable graph", e)
}
fn check_limit(n: usize, max: usize) -> Result<()> {
    if n > max {
        return Err(invalid(
            "compaction budget",
            "work exceeds the supplied bound",
        ));
    }
    Ok(())
}
type EdgeKey = (u8, NodeId, PredId, NodeId, TimestampNs);
use ontobase_traits::media_v2::{FieldChange, FieldValue, ScopedFieldKey as FieldKey};
fn edge_key(f: &FactRecord) -> Result<Option<EdgeKey>> {
    match f
        .object
        .decode(None)
        .map_err(|e| backend("read compaction object", e))?
    {
        Value::Node(o) => Ok(Some((
            f.handle.kind as u8,
            f.subject,
            f.predicate,
            o,
            f.valid.start(),
        ))),
        _ => Ok(None),
    }
}

#[derive(Default)]
struct Edits {
    touched: BTreeSet<NodeId>,
    nodes: BTreeMap<NodeId, Option<bool>>,
    edges: BTreeMap<EdgeKey, Option<FactRecord>>,
    fields: BTreeMap<FieldKey, FieldChange>,
}
impl Edits {
    fn fact(&mut self, change: FactChange) -> Result<()> {
        let f = change.fact;
        let insert = change.kind == ChangeKind::Insert;
        if insert {
            self.touch_node(f.subject);
        }
        if let Some(key) = edge_key(&f)? {
            self.touched.extend([f.subject, key.3]);
            if insert {
                self.touch_node(key.3);
            }
            self.edges.insert(key, insert.then_some(f));
        }
        Ok(())
    }
    fn touch_node(&mut self, node: NodeId) {
        self.touched.insert(node);
        self.nodes.entry(node).or_default();
    }
    fn delta(&mut self, delta: CommitDelta, include_facts: bool) -> Result<()> {
        if include_facts {
            for change in delta.changes {
                self.fact(change)?;
            }
        }
        for (node, alive) in delta.nodes {
            self.touch_node(node);
            self.nodes.insert(node, Some(alive));
        }
        for change in delta.fields {
            let node = change.fact.subject;
            self.touched.insert(node);
            if change.value.is_some() {
                self.touch_node(node);
            }
            self.fields.insert(change.scoped_key(), change);
        }
        Ok(())
    }
}

/// Row for one active immutable run. The ranges in a certificate are disjoint.
#[derive(Debug, Clone)]
struct Run {
    id: SegmentId,
    first: NodeId,
    last: NodeId,
    bytes: u64,
    level: u8,
}
pub(crate) fn layout_key(scope: &[u8; 10]) -> Vec<u8> {
    [scope.as_slice(), b"L"].concat()
}

/// The checksum also covers range endpoints and level assignment, which are
/// consulted before any data pages of unchanged segments are opened.
fn encode_layout(runs: &[Run]) -> Vec<u8> {
    let mut bytes = vec![1];
    for r in runs {
        bytes.extend(r.id.0);
        bytes.extend(r.first.to_be_bytes());
        bytes.extend(r.last.to_be_bytes());
        bytes.extend(r.bytes.to_be_bytes());
        bytes.push(r.level);
    }
    let digest = *blake3::hash(&bytes).as_bytes();
    bytes.extend(digest);
    bytes
}

fn decode_layout(bytes: &[u8], ids: &[SegmentId]) -> Result<Vec<Run>> {
    let (data, sum) = bytes
        .split_last_chunk::<32>()
        .ok_or_else(|| corrupt("short compaction layout"))?;
    if &blake3::hash(data).as_bytes()[..] != sum || data.first() != Some(&1) {
        return Err(corrupt("compaction layout checksum or version"));
    }
    let (rows, remainder) = data[1..].as_chunks::<57>();
    if rows.len() != ids.len() || !remainder.is_empty() || rows.len() > MAX_SEGMENTS {
        return Err(corrupt("compaction layout count"));
    }
    let mut runs = Vec::with_capacity(rows.len());
    let mut prior = None;
    for (row, id) in rows.iter().zip(ids) {
        let node = |b: &[u8]| {
            NodeId::from_be_bytes(record::fixed(b)?).map_err(|e| backend("read segment range", e))
        };
        let first = node(&row[32..40])?;
        let last = node(&row[40..48])?;
        if row[..32] != id.0 || first > last || prior.is_some_and(|p| p >= first) {
            return Err(corrupt("compaction layout does not describe this manifest"));
        }
        runs.push(Run {
            id: *id,
            first,
            last,
            bytes: u64::from_be_bytes(record::fixed(&row[48..56])?),
            level: row[56],
        });
        prior = Some(last);
    }
    Ok(runs)
}

#[derive(Debug)]
struct Group {
    first: NodeId,
    last: NodeId,
    bytes: u64,
    level: u8,
    dirty: bool,
    inputs: Vec<Run>,
}
impl Group {
    fn old(run: Run, edits: &Edits) -> Self {
        let dirty = edits.touched.range(run.first..=run.last).next().is_some();
        Self {
            first: run.first,
            last: run.last,
            bytes: run.bytes,
            level: run.level,
            dirty,
            inputs: vec![run],
        }
    }
    fn merge(&mut self, other: Self) {
        self.last = other.last;
        self.level = self.level.max(other.level).saturating_add(1);
        self.bytes = self.bytes.saturating_add(other.bytes);
        self.dirty = true;
        self.inputs.extend(other.inputs);
    }
}
fn groups(runs: Vec<Run>, edits: &Edits, target: usize) -> Vec<Group> {
    let mut groups = runs
        .into_iter()
        .map(|r| Group::old(r, edits))
        .collect::<Vec<_>>();
    let mut gaps = vec![Vec::new(); groups.len() + 1];
    // Add the raw size of hot search fields to the fixed node footprint.
    // In particular, a 1024d dense vector must not be sized like an empty node.
    let mut field_bytes = BTreeMap::<NodeId, usize>::new();
    for f in edits.fields.values() {
        let size = match &f.value {
            Some(FieldValue::Dense(v)) => std::mem::size_of_val(v.as_ref()),
            Some(FieldValue::Text(t)) => t.len(),
            Some(FieldValue::Binary(v)) => v.len(),
            Some(FieldValue::MultiVector(v)) => v.iter().fold(0usize, |len, row| {
                len.saturating_add(std::mem::size_of_val(row.as_ref()))
            }),
            None => continue,
            Some(_) => 0,
        };
        let n = field_bytes.entry(f.fact.subject).or_default();
        *n = n.saturating_add(size);
    }
    for &id in edits.nodes.keys() {
        let pos = groups.partition_point(|g| g.last < id);
        if groups.get(pos).is_none_or(|g| id < g.first) {
            gaps[pos].push((
                id,
                64usize.saturating_add(field_bytes.get(&id).copied().unwrap_or_default()),
            ));
        }
    }
    for gap in gaps {
        let bytes = gap
            .iter()
            .fold(0usize, |sum, (_, len)| sum.saturating_add(*len));
        let target = if gap.len() > MAX_SEGMENTS {
            target.max(bytes.div_ceil(MAX_SEGMENTS))
        } else {
            target
        };
        let mut pending = gap.as_slice();
        while let Some(&(first, _)) = pending.first() {
            let mut len = 0;
            let mut weight = 0usize;
            while let Some((_, next)) = pending.get(len) {
                if len != 0 && weight.saturating_add(*next) > target {
                    break;
                }
                weight = weight.saturating_add(*next);
                len += 1;
            }
            groups.push(Group {
                first,
                last: pending[len - 1].0,
                bytes: weight as u64,
                level: 0,
                dirty: true,
                inputs: Vec::new(),
            });
            pending = &pending[len..];
        }
    }
    groups.sort_by_key(|g| g.first);
    while groups.len() > 1 {
        let pressure = groups.len() > MAX_SEGMENTS;
        let pair = groups
            .windows(2)
            .enumerate()
            .filter_map(|(i, p)| {
                let (a, b) = (&p[0], &p[1]);
                let size = a.bytes.saturating_add(b.bytes);
                let limit = (target as u64)
                    .saturating_mul(1u64.checked_shl(u32::from(a.level)).unwrap_or(u64::MAX));
                let same = a.level == b.level;
                if (a.dirty || b.dirty) && (pressure || (same && size <= limit)) {
                    Some((!same, size, i))
                } else {
                    None
                }
            })
            .min();
        let Some((_, _, i)) = pair else { break };
        let right = groups.remove(i + 1);
        groups[i].merge(right);
    }
    groups
}

#[derive(Default)]
struct Data {
    nodes: BTreeMap<NodeId, bool>,
    edges: BTreeMap<EdgeKey, FactRecord>,
    fields: BTreeMap<FieldKey, FieldChange>,
}

impl Data {
    fn apply(&mut self, edits: Edits, options: CompactionOptions) -> Result<()> {
        for (id, live) in edits.nodes {
            let previous = self.nodes.entry(id).or_insert(true);
            if let Some(live) = live {
                *previous = live;
            }
        }
        for (key, value) in edits.edges {
            if let Some(f) = value {
                self.edges.insert(key, f);
            } else {
                self.edges.remove(&key);
            }
        }
        for (key, field) in edits.fields {
            if field.value.is_some() {
                self.fields.insert(key, field);
            } else {
                self.fields.remove(&key);
            }
        }
        check_limit(self.nodes.len(), options.max_nodes)?;
        check_limit(self.edges.len(), options.max_edges)?;

        Ok(())
    }
}

/// For each projection, include every field that could affect security or
/// visibility. The key already carries kind, S, P, O and validity start.
fn witness(f: &FactRecord) -> Result<[u8; 32]> {
    let posting = record::fact_posting(f, ChangeKind::Insert);
    Ok(*blake3::hash(&record::primary(f, &posting)?).as_bytes())
}
type Boundary = BTreeMap<EdgeKey, (u8, [u8; 32])>;
fn observe(proof: &mut Boundary, key: EdgeKey, mask: u8, f: &FactRecord) -> Result<()> {
    let digest = witness(f)?;
    let entry = proof.entry(key).or_insert((0, digest));
    if entry.0 & mask != 0 || entry.1 != digest {
        return Err(corrupt(
            "duplicate or inconsistent compacted edge projection",
        ));
    }
    entry.0 |= mask;
    Ok(())
}

fn collect_segment(
    seg: &UnifiedSegment,
    data: &mut Data,
    proof: &mut Boundary,
    options: CompactionOptions,
) -> Result<()> {
    // Rewriting a damaged data page would otherwise bless it with a fresh
    // content address. Unselected segment files are never opened here.
    ontobase_segment::verify(seg).map_err(segment_error)?;
    let r = SegmentReader::open(seg).map_err(segment_error)?;
    for i in 0..seg.node_count {
        let ord = LocalOrdinal(i);
        let node = r.node(ord).map_err(segment_error)?;
        let alive = r.is_alive(ord).map_err(segment_error)?;
        if data
            .nodes
            .insert(node, alive)
            .is_some_and(|prior| prior != alive)
        {
            return Err(corrupt("inconsistent compaction ownership"));
        }
        check_limit(data.nodes.len(), options.max_nodes)?;
        for (dir, mask) in [(Direction::Out, 1), (Direction::In, 2)] {
            for row in r.neighbors(ord, dir).map_err(segment_error)? {
                let f = row.map_err(segment_error)?;
                let key = edge_key(&f)?.ok_or_else(|| corrupt("literal CSR neighbor"))?;
                observe(proof, key, mask, &f)?;
                data.edges.entry(key).or_insert(f);
                check_limit(data.edges.len(), options.max_edges)?;
            }
        }
    }
    for field in ontobase_segment::search_fields_v2::fields(seg)? {
        data.fields.insert(field.scoped_key(), field);
    }
    Ok(())
}

fn required_slot(groups: &[Group], node: NodeId) -> Option<usize> {
    let i = groups.partition_point(|g| g.last < node);
    groups
        .get(i)
        .filter(|g| g.first <= node && g.dirty)
        .map(|_| i)
}

impl LocalStorage {
    fn load_legacy(
        &self,
        state: &SemanticSnapshot,
        scope: &[u8; 10],
        gap: bool,
        baseline: &mut Data,
        edits: &mut Edits,
        options: CompactionOptions,
    ) -> Result<()> {
        // Preserve edges imported directly into an OSEG as well as node
        // bitmap and field state. Such edges need not exist in CF_SPO.
        let mut legacy_projections = Boundary::new();
        let mut opaque_baseline = false;
        for &id in state.segments.iter() {
            let s = self.segments.open(id)?;
            if !s.contents.starts_with(b"OSEG") {
                opaque_baseline = true;
                continue;
            }
            collect_segment(&s, baseline, &mut legacy_projections, options)?;
        }
        if legacy_projections.values().any(|&(mask, _)| mask != 3) {
            return Err(corrupt("incomplete legacy edge projections"));
        }
        for id in baseline.nodes.keys() {
            edits.touch_node(*id);
        }
        if gap || opaque_baseline {
            // The old primary index is ordered by fact interval, newest
            // version first. Consume a single winning version in the
            // uncertified range, including tombstones after sealing.
            let mut previous = None;
            let mut rows = 0usize;
            // An opaque Sprint 2 receipt carries no graph baseline at all.
            let after = if opaque_baseline {
                CommitEpoch(0)
            } else {
                state.segment_checkpoint
            };
            for row in self.indexes.versions(&self.db.snapshot(), scope) {
                let (epoch, change) = row?;
                if epoch <= after || epoch > state.commit {
                    continue;
                }
                rows = rows.saturating_add(1);
                check_limit(rows, options.max_changes)?;
                let f = &change.fact;
                let identity = (
                    f.handle.kind as u8,
                    f.subject,
                    f.predicate,
                    f.object,
                    f.valid.start(),
                );
                if previous == Some(identity) {
                    continue;
                }
                previous = Some(identity);
                edits.fact(change)?;
            }
        }
        Ok(())
    }

    async fn write_compacted_segments(
        &self,
        tenant: TenantId,
        scope: &[u8; 10],
        jobs: Vec<Group>,
        baseline: Data,
        prior_boundary: Boundary,
    ) -> Result<(Vec<Run>, usize, usize)> {
        let mut incident = vec![Vec::new(); jobs.len()];
        for (key, f) in baseline.edges {
            let src = required_slot(&jobs, key.1);
            let dst = required_slot(&jobs, key.3);
            match (src, dst) {
                (Some(left), Some(right)) if left != right => {
                    incident[left].push(f.clone());
                    incident[right].push(f);
                }
                (Some(i), _) | (_, Some(i)) => incident[i].push(f),
                (None, None) => return Err(corrupt("compacted edge without an affected endpoint")),
            }
        }
        let mut media = vec![Vec::new(); jobs.len()];
        for (key, field) in baseline.fields {
            let slot = required_slot(&jobs, key.0)
                .ok_or_else(|| corrupt("missing compacted field owner"))?;
            media[slot].push(field);
        }
        let mut boundary = Boundary::new();
        let mut output = Vec::new();
        let mut written = 0;
        let mut reused = 0;
        for ((job, facts), fields) in jobs.into_iter().zip(incident).zip(media) {
            if !job.dirty {
                output.extend(job.inputs);
                reused += 1;
                continue;
            }
            let nodes = baseline
                .nodes
                .range(job.first..=job.last)
                .map(|(&n, &b)| (n, b))
                .collect::<Vec<_>>();
            let (Some(&(first, _)), Some(&(last, _))) = (nodes.first(), nodes.last()) else {
                continue;
            };
            let segment = encode_segment(tenant, &nodes, &facts).map_err(segment_error)?;
            let segment = self.seal_fields(scope, segment, &fields)?;
            // Compare the actual emitted CSR projection at the unchanged boundary.
            // Interior edges must have exactly one matching row in each direction.
            let reader = SegmentReader::open(&segment).map_err(segment_error)?;
            for i in 0..segment.node_count {
                for (dir, mask) in [(Direction::Out, 1), (Direction::In, 2)] {
                    for row in reader
                        .neighbors(LocalOrdinal(i), dir)
                        .map_err(segment_error)?
                    {
                        let f = row.map_err(segment_error)?;
                        let key = edge_key(&f)?.ok_or_else(|| corrupt("literal CSR neighbor"))?;
                        observe(&mut boundary, key, mask, &f)?;
                    }
                }
            }
            self.import_segment(&segment).await?;
            let level = job.level;
            output.push(Run {
                id: segment.id,
                first,
                last,
                bytes: segment.contents.len() as u64,
                level,
            });
            written += 1;
        }
        boundary.retain(|_, entry| entry.0 != 3);
        if prior_boundary != boundary {
            return Err(corrupt(
                "inconsistent cross-segment projection after compaction",
            ));
        }
        Ok((output, written, reused))
    }

    /// Counts both unbounded SPO scans and complete version-history walks.
    pub fn full_spo_scans(&self) -> u64 {
        self.indexes.full_spo_scans.load(Ordering::Relaxed)
    }

    /// Compact the current branch head. Installation precedes a single CAS of
    /// the manifest and range certificate. Readers remain pinned to old files.
    pub async fn compact(
        &self,
        branch_name: &BranchName,
        options: CompactionOptions,
    ) -> Result<CompactionReport> {
        if options.target_segment_bytes == 0 {
            return Err(invalid("target_segment_bytes", "must be positive"));
        }
        let branch = self.active_branch(branch_name)?;
        let state = branch.published.load_full().state.clone();
        let layout = self
            .compaction_index
            .get(layout_key(&branch.scope))
            .map_err(|e| backend("read compaction layout", e))?;
        check_head(state.commit, branch.published.load().state.commit)?;
        let runs = match layout {
            Some(raw) => Some(decode_layout(&raw, &state.segments)?),
            None if state.segments.is_empty() => Some(Vec::new()),
            None => None,
        };
        let deltas = self.read_deltas(branch_name, state.segment_checkpoint, state.commit);
        let gap = matches!(
            deltas,
            Err(Error::Unsupported {
                operation: "legacy change journal"
            })
        );
        let deltas = if gap {
            self.read_available_deltas(branch_name, state.segment_checkpoint, state.commit)?
        } else {
            deltas?
        };
        let mut edits = Edits::default();
        let mut changes = 0usize;
        for delta in deltas {
            changes = changes
                .saturating_add(delta.nodes.len())
                .saturating_add(delta.fields.len())
                .saturating_add(delta.changes.len());
            check_limit(changes, options.max_changes)?;
            edits.delta(delta, !gap)?;
        }
        let migrate = gap || runs.is_none();
        let mut baseline = Data::default();
        let mut reads = 0;
        if migrate {
            self.load_legacy(
                &state,
                &branch.scope,
                gap,
                &mut baseline,
                &mut edits,
                options,
            )?;
            reads = state.segments.len();
        }
        let jobs = groups(
            if migrate {
                Vec::new()
            } else {
                runs.unwrap_or_default()
            },
            &edits,
            options.target_segment_bytes,
        );
        let mut prior_boundary = Boundary::new();
        for job in jobs.iter().filter(|j| j.dirty) {
            for input in &job.inputs {
                let seg = self.segments.open(input.id)?;
                reads += 1;
                collect_segment(&seg, &mut baseline, &mut prior_boundary, options)?;
            }
        }
        // Only one direction of cut edges lives among the selected inputs.
        // Their peer files remain pinned by content address.
        prior_boundary.retain(|_, entry| entry.0 != 3);
        baseline.apply(edits, options)?;

        let (output, written, reused) = self
            .write_compacted_segments(
                branch_name.tenant,
                &branch.scope,
                jobs,
                baseline,
                prior_boundary,
            )
            .await?;
        let mut clock = self.writer()?;
        branch.ensure_live()?;
        check_head(state.commit, branch.published.load().state.commit)?;
        let publication = clock
            .epoch
            .checked_add(1)
            .ok_or_else(|| invalid("commit", "epoch exhausted"))?;
        let state = SemanticSnapshot {
            segments: output.iter().map(|r| r.id).collect(),
            segment_checkpoint: state.commit,
            commit: CommitEpoch(publication),
            ..state
        };
        let mut batch = self.batch();
        batch.insert(
            &self.compaction_index,
            layout_key(&branch.scope),
            encode_layout(&output),
        );
        self.stage_manifest_delta(
            &mut batch,
            &branch.scope,
            &state,
            crate::journal::COMPACTION,
        )?;
        persist(batch)?;
        branch.published.store(Arc::new(Published {
            overlay: Arc::new(Overlay::new(state.segment_checkpoint)),
            state: state.clone(),
        }));
        clock.epoch = publication;
        Ok(CompactionReport {
            snapshot: state,
            read_segments: reads,
            written_segments: written,
            reused_segments: reused,
            migrated: migrate,
        })
    }
}
