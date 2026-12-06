use ontobase_id::Value;
use ontobase_segment::witness::read_fact;
use std::sync::Arc;

use super::image::*;
use super::*;
use crate::{Published, manifest, overlay::Overlay};

type Rows<'a> = BTreeMap<(u8, &'a [u8]), &'a [u8]>;
type LakeFiles = BTreeMap<Digest, Vec<(String, Bytes)>>;
struct Image<'a> {
    root: Digest,
    streams: BTreeMap<Digest, Vec<&'a [u8]>>,
    rows: Rows<'a>,
    facts: Vec<(CommitEpoch, FactChange)>,
    segments: BTreeMap<SegmentId, UnifiedSegment>,
    lakes: LakeFiles,
    state: SemanticSnapshot,
}

impl<'a> Image<'a> {
    fn parse(m: &BundleManifest, objects: &'a Objects, target: &BranchVersion) -> Result<Self> {
        let header = coverage(&m.source, m.rules, m.segment_checkpoint)?;
        let mut rows = Rows::new();
        let mut component_digests = [[0u8; 32]; 6];
        let mut facts = Vec::new();
        let mut fact_digests = BTreeSet::new();
        let mut lake_files = BTreeSet::new();
        let mut segments = BTreeMap::new();
        for o in &m.objects {
            let raw = objects
                .get(&o.digest)
                .ok_or_else(|| corrupt("missing object"))?;
            match o.kind {
                BundleObjectKind::Manifest => continue,
                BundleObjectKind::Segment { id, node_count } => {
                    let s = UnifiedSegment {
                        id,
                        node_count,
                        contents: raw.clone(),
                    };
                    ontobase_segment::verify(&s)
                        .map_err(|e| backend("validate bundle segment", e))?;
                    if ontobase_segment::inspect(raw)
                        .map_err(|e| backend("bundle segment header", e))?
                        .tenant
                        != target.branch.tenant
                    {
                        return Err(Error::PermissionDenied);
                    }
                    segments.insert(id, s);
                }
                BundleObjectKind::LakeFile => {
                    lake_files.insert(o.digest);
                }
                ref kind => {
                    let mut r = Cursor(
                        raw.strip_prefix(header.as_slice())
                            .ok_or_else(|| corrupt("component snapshot mismatch"))?,
                    );
                    let g = group(kind)?;
                    component_digests[usize::from(g) - 1] = digest(raw);
                    if r.array::<1>()? != [g] {
                        return Err(corrupt("bundle payload group mismatch"));
                    }
                    while !r.0.is_empty() {
                        let position = raw.len() - r.0.len();
                        let [tag] = r.array()?;
                        if table_group(tag)? != g {
                            return Err(corrupt("bundle row outside declared group"));
                        }
                        let k = r.frame()?;
                        let v = r.frame()?;
                        if tag == CONFIG && k == b"component-coverage/1" {
                            if !r.0.is_empty() {
                                return Err(corrupt("coverage must close the source directory"));
                            }
                            component_digests[usize::from(g) - 1] = digest(&raw[..position]);
                        }
                        if k.len() > u16::MAX as usize - 10 {
                            return Err(corrupt("oversized bundle key"));
                        }
                        if tag == FACT {
                            let epoch = CommitEpoch(int(k)?);
                            let mut c = Cursor(v);
                            let change = read_fact(&mut c, m.source.branch.tenant)?;
                            if !c.0.is_empty() || !fact_digests.insert((epoch, digest(v))) {
                                return Err(corrupt("duplicate or invalid fact mutation"));
                            }
                            facts.push((epoch, change));
                        } else if rows.insert((tag, k), v).is_some() {
                            return Err(corrupt("duplicate scoped bundle row"));
                        }
                    }
                }
            }
        }
        if get(&rows, CONFIG, b"component-coverage/1")? != component_digests.as_flattened() {
            return Err(corrupt(
                "source coverage does not match transferred row streams",
            ));
        }
        let mut img = Self {
            root: m.root,
            streams: BTreeMap::new(),
            state: manifest::decode(
                &target.branch,
                m.source.head,
                get(&rows, HISTORY, &m.source.head.0.to_be_bytes())?,
            )?,
            rows,
            facts,
            segments,
            lakes: BTreeMap::new(),
        };
        if img.state.schema != m.source.schema
            || img.state.segment_checkpoint != m.segment_checkpoint
        {
            return Err(corrupt("source coverage differs from manifest"));
        }
        let mut used_segments = BTreeSet::new();
        let mut used_schemas = BTreeSet::new();
        let mut journals = BTreeSet::new();
        let mut pubs = Vec::new();
        let mut used_lakes = BTreeSet::new();
        let mut file_refs = BTreeSet::new();
        let mut checkpoints = BTreeMap::new();
        let mut journal_facts = BTreeSet::new();
        let mut used_models = BTreeSet::new();
        let mut manifest_epochs = BTreeSet::new();
        let mut declared_lakes = Vec::new();
        let mut refs = BTreeSet::new();
        let native_ids = img
            .facts
            .iter()
            .map(|(_, c)| c.fact.handle.id)
            .collect::<BTreeSet<_>>();
        let inferred_ids = img
            .rows
            .keys()
            .filter_map(|(tag, k)| match (*tag, *k) {
                (INFERENCE, [b'I', tail @ ..]) if tail.len() == 24 => Some(&tail[..8]),
                _ => None,
            })
            .collect::<BTreeSet<_>>();
        let mut members = BTreeMap::new();
        for (&(tag, k), &v) in &img.rows {
            match tag {
                STREAM_INPUT => {
                    let (partition, seq) = k
                        .split_first_chunk::<32>()
                        .ok_or_else(|| corrupt("invalid stream identity"))?;
                    let seq = int(seq)?;
                    let rows = img.streams.entry(*partition).or_default();
                    if seq != rows.len() as u64
                        || v.len() != 25
                        || v[..8] != seq.to_be_bytes()
                        || v[24] > 1
                    {
                        return Err(corrupt("incomplete or malformed stream input"));
                    }
                    if let Some(prev) = rows.last()
                        && i64::from_be_bytes(crate::record::fixed(&v[8..16])?)
                            <= i64::from_be_bytes(crate::record::fixed(&prev[8..16])?)
                    {
                        return Err(corrupt("stream event time regressed"));
                    }
                    rows.push(v);
                }
                HISTORY => {
                    let e = CommitEpoch(int(k)?);
                    let s = manifest::decode(&target.branch, e, v)?;
                    if e > m.source.head
                        || s.segments.len() > crate::compaction::MAX_SEGMENTS
                        || s.segments.iter().collect::<BTreeSet<_>>().len() != s.segments.len()
                    {
                        return Err(corrupt("invalid history coverage"));
                    }
                    manifest_epochs.insert(e);
                    let gs = s
                        .segments
                        .iter()
                        .map(|id| {
                            img.segments
                                .get(id)
                                .cloned()
                                .ok_or_else(|| corrupt("missing historical segment"))
                        })
                        .collect::<Result<Vec<_>>>()?;
                    if !gs.is_empty() {
                        ontobase_segment::verify_graph_set(&gs)
                            .map_err(|e| backend("validate historical graph", e))?;
                    }
                    used_segments.extend(s.segments.iter().copied());
                    if s.schema.0 != 0 {
                        used_schemas.insert(s.schema.0);
                    }
                    if let Some(l) = s.lake {
                        declared_lakes.push((e.0, l));
                    }
                }
                JOURNAL => {
                    let e = CommitEpoch(int(k)?);
                    journals.insert(e);
                    let mut c = Cursor(v);
                    let [format] = c.array()?;
                    if !(1..=4).contains(&format) || (format >= 3 && !c.0.is_empty()) {
                        return Err(corrupt("bad journal format"));
                    }
                    if format == 4 {
                        get(&img.rows, RDF_JOURNAL, k)?;
                    }
                    if format == 2 {
                        get(&img.rows, MEDIA, k)?;
                    }
                    while !c.0.is_empty() {
                        let bytes = c.0;
                        let change = read_fact(&mut c, target.branch.tenant)?;
                        journal_facts.insert((e, digest(&bytes[..bytes.len() - c.0.len()])));
                        check_fact_refs(&img.rows, &change.fact, e)?;
                    }
                }
                RDF_JOURNAL => {
                    if get(&img.rows, JOURNAL, k)? != [4]
                        || get(&img.rows, CONFIG, b"format-pos")?.first() != Some(&3)
                    {
                        return Err(corrupt("unbound RDF member journal or format"));
                    }
                    let epoch = CommitEpoch(int(k)?);
                    for member in crate::rdf::decode_journal(target.branch.tenant, v)? {
                        check_fact_refs(&img.rows, &member.change.fact, epoch)?;
                        let id = member.change.fact.handle.id;
                        if native_ids.contains(&id)
                            || inferred_ids.contains(id.to_be_bytes().as_slice())
                            || !crate::rdf::valid_transition(members.get(&id), &member)
                        {
                            return Err(corrupt("invalid or ambiguous RDF member history"));
                        }
                        members.insert(id, member);
                    }
                }
                MEDIA => {
                    if get(&img.rows, JOURNAL, k)?.first() != Some(&2) {
                        return Err(corrupt("unbound media journal"));
                    }
                }
                INFERENCE => match k {
                    [b'C', tail @ ..] => {
                        let e = CommitEpoch(int(tail)?);
                        let (h, _) = v
                            .split_first_chunk::<73>()
                            .ok_or_else(|| corrupt("truncated inference checkpoint"))?;
                        let s =
                            manifest::decode(&target.branch, e, get(&img.rows, HISTORY, tail)?)?;
                        if h[0] != 1 || int(&h[1..9])? != s.schema.0 {
                            return Err(corrupt("inference schema mismatch"));
                        }
                        checkpoints.insert(e, crate::record::fixed::<32>(&h[9..41])?);
                    }
                    [b'I', tail @ ..] if tail.len() == 24 => {
                        let mut c = Cursor(v);
                        let f = read_fact(&mut c, target.branch.tenant)?.fact;
                        let e = CommitEpoch(!int(&tail[16..])?);
                        let key = [b"C".as_slice(), &e.0.to_be_bytes()].concat();
                        get(&img.rows, INFERENCE, &key)?;
                        if !c.0.is_empty()
                            || f.handle.kind != FactKind::Inferred
                            || tail[..8] != f.handle.id.to_be_bytes()
                            || tail[8..16] != f.valid.start().0.to_be_bytes()
                        {
                            return Err(corrupt("inference fact identity"));
                        }
                        check_fact_refs(&img.rows, &f, e)?;
                    }
                    b"S" if v == [1] => {}
                    b"U" if int(v)? <= m.source.head.0 => {}
                    _ => return Err(corrupt("unknown inference record")),
                },
                PROPERTIES => {
                    int(k)?;
                    verify_properties(v, m.source.head)?;
                }
                PUBLICATION => {
                    if k.len() != 40 || int(&k[..8])? > m.source.head.0 {
                        return Err(corrupt("invalid publication key"));
                    }
                    let root = crate::lake::lake_publication_root(v)?;
                    used_lakes.insert(root);
                    pubs.push((int(&k[..8])?, k, v, root));
                }
                LAKE_TREE => {
                    let (root, name) = k
                        .split_first_chunk::<32>()
                        .ok_or_else(|| corrupt("lake path"))?;
                    let name =
                        std::str::from_utf8(name).map_err(|e| backend("lake bundle path", e))?;
                    let id = crate::record::fixed(v)?;
                    if !lake_files.contains(&id) {
                        return Err(corrupt("missing lake file"));
                    }
                    file_refs.insert(id);
                    img.lakes.entry(*root).or_default().push((
                        name.to_owned(),
                        objects
                            .get(&id)
                            .ok_or_else(|| corrupt("missing lake file"))?
                            .clone(),
                    ));
                }
                SCHEMA => {
                    let n = int(k)?;
                    manifest::decode_schema(SchemaEpoch(n), v)?;
                    refs.insert(n);
                }
                MODEL => {
                    let n = int(k)?;
                    let model = ontobase_metamodel::OntologyDefinition::from_bytes(v)
                        .map_err(|e| backend("bundle ontology", e))?;
                    if model.epoch != n
                        || manifest::encode_schema(
                            &model
                                .immutable_tbox()
                                .map_err(|e| backend("bundle TBox", e))?,
                        )?
                        .as_slice()
                            != get(&img.rows, SCHEMA, k)?
                    {
                        return Err(corrupt("ontology/TBox mismatch"));
                    }
                    crate::ontology::PreparedOntology::new(&model)?;
                    used_models.insert(n);
                }
                CONFIG if k != b"format-pos" && k != b"component-coverage/1" => {
                    return Err(corrupt("unknown storage setting"));
                }
                _ => {}
            }
        }
        if members.is_empty() && get(&img.rows, CONFIG, b"format-pos")?.first() == Some(&3) {
            return Err(corrupt("RDF format gate disagrees with branch history"));
        }
        if journals != manifest_epochs
            || !manifest_epochs.contains(&CommitEpoch(0))
            || fact_digests != journal_facts
            || checkpoints.values().any(|d| *d != m.rules)
            || checkpoints.last_key_value().map_or([0; 32], |(_, v)| *v) != m.rules
            || used_segments != img.segments.keys().copied().collect()
            || used_schemas != refs
            || !used_models.is_subset(&refs)
            || used_lakes != img.lakes.keys().copied().collect()
            || file_refs != lake_files
        {
            return Err(corrupt(
                "incomplete or unreferenced history, journal, schema, graph or recovery object",
            ));
        }
        if !img.streams.is_empty()
            && (target.branch != m.source.branch || target.generation != m.source.generation)
        {
            return Err(invalid(
                "stream partition",
                "restore requires the original stream branch and generation",
            ));
        }
        super::certificates::verify(&img.rows, &manifest_epochs, &m.source.branch, m.rules)?;
        for (&(tag, key), &value) in &img.rows {
            if tag == MEMORY_CHECKPOINTS && key.len() == 32 {
                let p = crate::record::fixed(key)?;
                super::stream::verify_checkpoint(
                    &p,
                    img.streams
                        .get(&p)
                        .ok_or_else(|| corrupt("missing raw input for bridge checkpoint"))?,
                    value,
                )?;
            }
        }
        for &(_, key, value, root) in &pubs {
            let directory = img
                .lakes
                .get(&root)
                .and_then(|files| files.iter().find(|(name, _)| name == "archive.json"))
                .ok_or_else(|| corrupt("missing portable lake directory"))?;
            crate::lake::verify_lake_domain(value, key, &directory.1, target.branch.tenant)?;
        }
        for (e, l) in declared_lakes {
            let mut found = false;
            for &(p, _, v, _) in &pubs {
                if p <= e && crate::lake::matches_publication(v, &l)? {
                    found = true;
                    break;
                }
            }
            if !found {
                return Err(corrupt("missing historical lake publication"));
            }
        }
        Ok(img)
    }

    fn write(&self, db: &LocalStorage, scope: &[u8; 10], batch: &mut crate::Batch) -> Result<()> {
        db.stage_streams(scope, &self.root, &self.streams, batch)?;
        // A new branch starts with two coverage certificates. Restore only
        // those actually present at the source, including pre-index histories.
        if !self.rows.contains_key(&(INFERENCE, b"S".as_slice())) {
            batch.remove(&db.inference, [scope.as_slice(), b"S"].concat());
        }
        if !self.rows.contains_key(&(ACTION_IDS, b"".as_slice())) {
            batch.remove(&db.action_ids, scope.as_slice());
        }
        for (&(tag, k), &v) in &self.rows {
            match tag {
                CONFIG if k == b"component-coverage/1" => {}
                CONFIG => {
                    let prior = db
                        .settings
                        .get(b"format-pos")
                        .map_err(|e| backend("bundle physical format", e))?
                        .ok_or_else(|| corrupt("missing storage format"))?;
                    if !matches!(v.first(), Some(1..=3)) || v[1..] != prior[1..] {
                        return Err(invalid(
                            "bundle POS",
                            "destination predicate configuration differs",
                        ));
                    }
                    if v[0] > prior[0] {
                        batch.insert(&db.settings, b"format-pos".as_slice(), v);
                    }
                }
                SCHEMA | MODEL => {
                    let key = [&scope[..2], k].concat();
                    let space = db.table(tag)?;
                    if tag == SCHEMA
                        && !self.rows.contains_key(&(MODEL, k))
                        && db
                            .models
                            .contains_key(&key)
                            .map_err(|e| backend("existing tenant ontology", e))?
                    {
                        return Err(corrupt(
                            "destination has an incompatible model at this schema epoch",
                        ));
                    }
                    if space
                        .get(&key)
                        .map_err(|e| backend("existing ontology", e))?
                        .is_some_and(|x| x.as_ref() != v)
                    {
                        return Err(corrupt("conflicting tenant schema epoch"));
                    }
                    batch.insert(space, key, v);
                }
                MEDIA => {
                    crate::rdf::stage_liveness(
                        &db.scoped_liveness,
                        scope,
                        CommitEpoch(int(k)?),
                        v,
                        batch,
                    )?;
                    batch.insert(&db.media_journal, [scope.as_slice(), k].concat(), v);
                }
                RDF_JOURNAL => {
                    let epoch = CommitEpoch(int(k)?);
                    for member in crate::rdf::decode_journal(self.state.branch.tenant, v)? {
                        db.stage_rdf_member(
                            batch,
                            scope,
                            self.state.branch.tenant,
                            epoch,
                            &member,
                        )?;
                    }
                    batch.insert(&db.rdf_journal, [scope.as_slice(), k].concat(), v);
                }
                LAKE_TREE | STREAM_INPUT => {}
                _ => batch.insert(db.table(tag)?, [scope.as_slice(), k].concat(), v),
            }
        }
        for (e, change) in &self.facts {
            db.indexes.write(
                batch,
                scope,
                *e,
                change,
                db.pos.contains(&change.fact.predicate),
            )?;
        }
        Ok(())
    }
}
fn get<'a>(rows: &Rows<'a>, t: u8, k: &[u8]) -> Result<&'a [u8]> {
    rows.get(&(t, k))
        .copied()
        .ok_or_else(|| corrupt("missing semantic bundle reference"))
}

fn check_fact_refs(rows: &Rows<'_>, f: &FactRecord, e: CommitEpoch) -> Result<()> {
    if let Value::DictRef(id) = f
        .object
        .decode(None)
        .map_err(|e| backend("bundle fact object", e))?
    {
        get(
            rows,
            DICTIONARY,
            &[b"R".as_slice(), &id.to_be_bytes()].concat(),
        )?;
    }
    if let Some(id) = f.props_ref {
        verify_properties(get(rows, PROPERTIES, &id.0.to_be_bytes())?, e)?;
    }
    Ok(())
}
fn verify_properties(v: &[u8], e: CommitEpoch) -> Result<()> {
    let mut r = Cursor(v);
    if u64::from_be_bytes(r.array()?) > e.0 {
        return Err(corrupt("future property reference"));
    }
    let n = r.read_len()?;
    let dir = r.take(
        n.checked_mul(8)
            .ok_or_else(|| corrupt("property directory overflow"))?,
    )?;
    let mut previous = None;
    for slot in dir.as_chunks::<8>().0 {
        let field = u32::from_be_bytes(crate::record::fixed(&slot[..4])?);
        let offset = u32::from_be_bytes(crate::record::fixed(&slot[4..])?) as usize;
        if offset > r.0.len() || previous.map_or(offset != 0, |(f, p)| field <= f || offset < p) {
            return Err(corrupt("invalid property directory"));
        }
        previous = Some((field, offset));
    }
    if n == 0 && !r.0.is_empty() {
        return Err(corrupt("trailing properties"));
    }
    Ok(())
}

impl LocalStorage {
    pub(crate) fn lookup_import_receipt(
        &self,
        target: &BranchVersion,
        root: Digest,
        request: &str,
    ) -> Result<Option<SemanticSnapshot>> {
        let branch = self.active_branch(&target.branch)?;
        let key = [b"R".as_slice(), &branch.scope, &digest(request.as_bytes())].concat();
        self.bundle_receipt(&branch, target, root, &key)
    }
    fn bundle_receipt(
        &self,
        branch: &crate::Branch,
        target: &BranchVersion,
        root: Digest,
        key: &[u8],
    ) -> Result<Option<SemanticSnapshot>> {
        if branch.version()?.generation != target.generation {
            return Err(Error::Fenced);
        }
        let Some(bytes) = self
            .bundle_io
            .get(key)
            .map_err(|e| backend("bundle receipt", e))?
        else {
            return Ok(None);
        };
        let mut r = Cursor(&bytes);
        if r.array::<32>()? != root
            || u64::from_be_bytes(r.array()?) != target.head.0
            || u64::from_be_bytes(r.array()?) != target.schema.0
        {
            return Err(Error::IdempotencyConflict);
        }
        let epoch = CommitEpoch(u64::from_be_bytes(r.array()?));
        Ok(Some(manifest::decode(&target.branch, epoch, r.0)?))
    }

    fn empty_target(&self, branch: &crate::Branch, target: &BranchVersion) -> Result<()> {
        branch.compare(target)?;
        if self.bundle_streams.prefix(branch.scope).next().is_some() {
            return Err(invalid(
                "bundle target",
                "destination already has a raw input partition",
            ));
        }
        if target.head.0 != 0 || target.schema.0 != 0 {
            return Err(invalid(
                "bundle target",
                "restore requires an empty destination branch",
            ));
        }
        for tag in [
            DICTIONARY,
            PROPERTIES,
            COMPACTION,
            ACTION_RECEIPTS,
            RDF_JOURNAL,
            RDF_RECEIPTS,
            ORIGINS,
            MEMORY_SLOTS,
            MEMORY_RECEIPTS,
            MEMORY_CHECKPOINTS,
            MEMORY_DEPENDENTS,
            PUBLICATION,
        ] {
            if self.table(tag)?.prefix(branch.scope).next().is_some() {
                return Err(invalid(
                    "bundle target",
                    "destination already contains branch-local state",
                ));
            }
        }
        if self
            .inference
            .prefix([branch.scope.as_slice(), b"C"].concat())
            .next()
            .is_some()
            || self
                .bundle_io
                .prefix([b"R".as_slice(), &branch.scope].concat())
                .next()
                .is_some()
        {
            return Err(invalid("bundle target", "destination already initialized"));
        }
        Ok(())
    }

    pub(crate) fn restore_bundle(
        &self,
        target: &BranchVersion,
        m: &BundleManifest,
        limits: BundleLimits,
        lease: Option<&WriteLease>,
        request: &[u8],
        control: Option<&ActionControl>,
    ) -> Result<SemanticSnapshot> {
        matches_tenant(target, m)?;
        validate_manifest(m, limits)?;
        if request.is_empty() || request.len() > 4096 {
            return Err(invalid("bundle idempotency key", "length must be 1..=4096"));
        }
        let branch = self.active_branch(&target.branch)?;
        let key = [b"R".as_slice(), &branch.scope, &digest(request)].concat();
        {
            let guard = self.writer()?;
            self.check_fence(&branch, &guard, lease)?;
            if let Some(state) = self.bundle_receipt(&branch, target, m.root, &key)? {
                return Ok(state);
            }
            if let Some(c) = control {
                c.check()?;
            }
            self.empty_target(&branch, target)?;
        }
        let objects = self.staged_objects(&branch.scope, target, m)?;
        let image = Image::parse(m, &objects, target)?;
        // Read the proposed image using the normal dictionary, journal and L0
        // readers in a disposable DB before allowing a destination mutation.
        std::fs::create_dir_all(&self.bundle_dir)
            .map_err(|e| backend("bundle validation directory", e))?;
        let validation = tempfile::tempdir_in(&self.bundle_dir)
            .map_err(|e| backend("private bundle validation store", e))?;
        let probe = Self::open(validation.path(), self.pos.iter().copied())?;
        let name = probe.ensure_main(target.branch.tenant)?;
        let pb = probe.active_branch(&name)?;
        let mut batch = probe.batch();
        image.write(&probe, &pb.scope, &mut batch)?;
        crate::persist(batch)?;
        probe.dictionary.validate(&pb.scope)?;
        for &(tag, k) in image.rows.keys() {
            if tag == DICTIONARY {
                match k {
                    [b'R', id @ ..] => {
                        probe.dictionary.resolve(&pb.scope, int(id)?)?;
                    }
                    b"M" => {}
                    _ => return Err(corrupt("unknown dictionary row")),
                }
            }
        }
        let mut probe_state = image.state.clone();
        probe_state.branch = name.clone();
        let overlay = Arc::new(Overlay::recover(
            &probe.indexes,
            &probe.db.snapshot(),
            &pb.scope,
            probe_state.segment_checkpoint,
            probe_state.commit,
        )?);
        pb.published.store(Arc::new(Published {
            state: probe_state,
            overlay: overlay.clone(),
        }));
        probe.read_deltas(&name, CommitEpoch(0), image.state.commit)?;
        for (root, files) in &image.lakes {
            probe.install_lake_files(root, files)?;
        }
        drop(pb);
        drop(probe);
        drop(validation);
        if let Some(c) = control {
            c.check()?;
        }
        let mut clock = self.writer()?;
        self.check_fence(&branch, &clock, lease)?;
        if let Some(state) = self.bundle_receipt(&branch, target, m.root, &key)? {
            return Ok(state);
        }
        self.empty_target(&branch, target)?;
        for s in image.segments.values() {
            self.segments.install(&self.db, s, false)?;
        }
        for (root, files) in &image.lakes {
            self.install_lake_files(root, files)?;
        }
        let mut batch = self.batch();
        image.write(self, &branch.scope, &mut batch)?;
        let mut receipt = m.root.to_vec();
        for n in [target.head.0, target.schema.0, image.state.commit.0] {
            receipt.extend(n.to_be_bytes());
        }
        receipt.extend(manifest::encode(&image.state)?);
        batch.insert(&self.bundle_io, key, receipt);
        self.check_fence(&branch, &clock, lease)?;
        if let Some(c) = control {
            c.check()?;
        }
        #[cfg(test)]
        crate::recovery_tests::crash_at("before-bundle");
        crate::persist(batch)?;
        #[cfg(test)]
        crate::recovery_tests::crash_at("after-bundle");
        clock.epoch = clock.epoch.max(image.state.commit.0);
        branch.published.store(Arc::new(Published {
            state: image.state.clone(),
            overlay,
        }));
        Ok(image.state)
    }
}
