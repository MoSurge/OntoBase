//! A committed Tantivy index mounted directly on immutable OSEG file slices.
//!
//! The default schema, capabilities and TD01/TM01 encodings are unchanged.
//! Earlier writers embedded Tantivy's random UUIDs and unordered managed-file
//! list. We canonicalize only those choices when sealing, so independent builds
//! of the same inputs can be compared byte for byte. Readers accept either.
mod analyzer;
#[cfg(test)]
mod analyzer_tests;
mod seal;

pub(crate) use analyzer::analyzer;
pub use analyzer::{AnalyzerSpec, TextAnalyzerRegistry};
/// Tokenizer types compatible with this registry's analyzer factories.
pub use tantivy::tokenizer;

use std::{
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
    sync::Arc,
};

use crate::{SegmentReader, format::ExtensionBlock};
use ontobase_traits::{Bytes, LocalOrdinal, UnifiedSegment};
use tantivy::{
    Directory, DocAddress, DocSet, Index, ReloadPolicy, Searcher, TERMINATED, TantivyDocument,
    Term,
    directory::{
        DirectoryLock, FileHandle, Lock, META_LOCK, OwnedBytes, RamDirectory, WatchCallback,
        WatchHandle, WritePtr,
        error::{DeleteError, LockError, OpenReadError, OpenWriteError},
    },
    postings::Postings,
    schema::{FAST, Field, IndexRecordOption, STORED, Schema, TEXT, TextFieldIndexing, Value},
    tokenizer::{MAX_TOKEN_LEN, TextAnalyzer, TokenStream},
};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum TextError {
    #[error("invalid immutable text index: {0}")]
    Invalid(&'static str),
    #[error(transparent)]
    Search(#[from] tantivy::TantivyError),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Read(#[from] OpenReadError),
    #[error(transparent)]
    Segment(#[from] crate::SegmentError),
}
type Result<T> = std::result::Result<T, TextError>;
use TextError::Invalid;

fn bounded_u32(n: usize) -> Result<u32> {
    u32::try_from(n).map_err(|_| Invalid("value exceeds u32"))
}

fn take<'a>(raw: &mut &'a [u8], len: usize) -> Result<&'a [u8]> {
    let (first, tail) = raw
        .split_at_checked(len)
        .ok_or(Invalid("truncated text directory"))?;
    *raw = tail;
    Ok(first)
}
fn word(raw: &mut &[u8]) -> Result<u32> {
    Ok(u32::from_be_bytes(
        take(raw, 4)?.try_into().map_err(|_| Invalid("u32 field"))?,
    ))
}
fn wide(raw: &mut &[u8]) -> Result<usize> {
    let n = u64::from_be_bytes(take(raw, 8)?.try_into().map_err(|_| Invalid("u64 field"))?);
    usize::try_from(n).map_err(|_| Invalid("file offset exceeds address space"))
}

#[derive(Clone, Debug)]
struct SegmentDirectory {
    files: Arc<BTreeMap<PathBuf, Bytes>>,
}
impl SegmentDirectory {
    fn mount(directory: &ExtensionBlock, data: &ExtensionBlock) -> Result<Self> {
        let mut raw = directory.bytes.as_ref();
        if take(&mut raw, 4)? != b"TD01"
            || word(&mut raw)? as usize != directory.count
            || data.count != data.bytes.len()
        {
            return Err(Invalid("file directory dimensions"));
        }
        let mut files = BTreeMap::new();
        let mut end = 0;
        for _ in 0..directory.count {
            let name_len = word(&mut raw)? as usize;
            let name = std::str::from_utf8(take(&mut raw, name_len)?)
                .map_err(|_| Invalid("file name UTF-8"))?;
            if name.is_empty()
                || name == "."
                || name == ".."
                || !name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
            {
                return Err(Invalid("invalid virtual file name"));
            }
            let start = wide(&mut raw)?;
            let length = wide(&mut raw)?;
            if start != end {
                return Err(Invalid("file directory offset"));
            }
            end = start
                .checked_add(length)
                .filter(|&e| e <= data.bytes.len())
                .ok_or(Invalid("file extent"))?;
            let path = PathBuf::from(name);
            if files
                .last_key_value()
                .is_some_and(|(prev, _)| prev >= &path)
            {
                return Err(Invalid("duplicate or unordered file path"));
            }
            files.insert(path, data.bytes.slice(start..end));
        }
        if !raw.is_empty() || end != data.bytes.len() || !files.contains_key(Path::new("meta.json"))
        {
            return Err(Invalid("incomplete file directory"));
        }
        Ok(Self {
            files: Arc::new(files),
        })
    }
    fn file(&self, path: &Path) -> std::result::Result<&Bytes, OpenReadError> {
        self.files
            .get(path)
            .ok_or_else(|| OpenReadError::FileDoesNotExist(path.into()))
    }
}

fn read_only() -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, "immutable OSEG")
}

impl Directory for SegmentDirectory {
    fn get_file_handle(
        &self,
        path: &Path,
    ) -> std::result::Result<Arc<dyn FileHandle>, OpenReadError> {
        // OwnedBytes holds the original Bytes owner, including the read-only mmap.
        let shared = anybytes::Bytes::from(self.file(path)?.clone());
        Ok(Arc::new(OwnedBytes::new(shared)))
    }
    fn exists(&self, path: &Path) -> std::result::Result<bool, OpenReadError> {
        Ok(self.files.contains_key(path))
    }
    fn atomic_read(&self, path: &Path) -> std::result::Result<Vec<u8>, OpenReadError> {
        // Tantivy requests owned buffers for its two small JSON metadata files only.
        if path != Path::new("meta.json") && path != Path::new(".managed.json") {
            return Err(OpenReadError::wrap_io_error(read_only(), path.into()));
        }
        Ok(self.file(path)?.to_vec())
    }
    fn delete(&self, path: &Path) -> std::result::Result<(), DeleteError> {
        Err(DeleteError::IoError {
            io_error: Arc::new(read_only()),
            filepath: path.into(),
        })
    }
    fn open_write(&self, path: &Path) -> std::result::Result<WritePtr, OpenWriteError> {
        Err(OpenWriteError::wrap_io_error(read_only(), path.into()))
    }
    fn atomic_write(&self, _: &Path, _: &[u8]) -> io::Result<()> {
        Err(read_only())
    }
    fn sync_directory(&self) -> io::Result<()> {
        Err(read_only())
    }
    fn acquire_lock(&self, lock: &Lock) -> std::result::Result<DirectoryLock, LockError> {
        if lock.filepath == META_LOCK.filepath {
            Ok(DirectoryLock::from(Box::new(())))
        } else {
            Err(LockError::wrap_io_error(read_only()))
        }
    }
    fn watch(&self, _: WatchCallback) -> tantivy::Result<WatchHandle> {
        Ok(WatchHandle::empty())
    }
}

fn schema(tokenizer_name: &str) -> (Schema, Field, Field) {
    let mut b = Schema::builder();
    let indexing = TextFieldIndexing::default()
        .set_tokenizer(tokenizer_name)
        .set_index_option(IndexRecordOption::WithFreqsAndPositions);
    let body = b.add_text_field("body", TEXT.set_indexing_options(indexing) | STORED);
    let source = b.add_u64_field("source_row", FAST);
    (b.build(), body, source)
}

/// The default Tantivy analyzer shared by sealed and hot documents.
pub fn tokenize(text: &str) -> Vec<String> {
    tokenize_with(&mut analyzer(), text)
}

/// Return the tokens that Tantivy can index. Its postings writer drops terms
/// above MAX_TOKEN_LEN even if a custom tokenizer emits them.
pub fn tokenize_with(analyzer: &mut TextAnalyzer, text: &str) -> Vec<String> {
    let mut output = Vec::new();
    analyzer.token_stream(text).process(&mut |token| {
        if token.text.len() <= MAX_TOKEN_LEN {
            output.push(token.text.clone());
        }
    });
    output
}
fn read_index(index: &Index) -> Result<Searcher> {
    Ok(index
        .reader_builder()
        .reload_policy(ReloadPolicy::Manual)
        .try_into()?
        .searcher())
}

/// The input position is a stable source row within this segment. Several fields
/// or valid intervals may belong to the same local ordinal.
pub fn build_text_blocks(
    node_count: u32,
    documents: &[(LocalOrdinal, &str)],
) -> Result<Vec<ExtensionBlock>> {
    build_text_blocks_with_analyzer(
        node_count,
        documents,
        &AnalyzerSpec::default_spec(),
        analyzer(),
    )
}

/// Seal with a caller-provided analyzer for a custom profile and epoch.
/// The default identity always uses the built-in pipeline, even if passed a
/// different analyzer, to preserve the implicit schema understood by old readers.
pub fn build_text_blocks_with_analyzer(
    node_count: u32,
    documents: &[(LocalOrdinal, &str)],
    spec: &AnalyzerSpec,
    analyzer: TextAnalyzer,
) -> Result<Vec<ExtensionBlock>> {
    spec.validate()?;
    bounded_u32(documents.len())?;
    let name = spec.tokenizer_name();
    let (schema, body, source) = schema(&name);
    let dir = RamDirectory::create();
    let index = Index::create(dir.clone(), schema, Default::default())?;
    if !spec.is_default() {
        index.tokenizers().register(&name, analyzer);
    }
    let mut tokenizer = index.tokenizer_for_field(body)?;
    let mut writer = index.writer_with_num_threads::<TantivyDocument>(1, 20_000_000)?;
    writer.set_merge_policy(Box::new(tantivy::merge_policy::NoMergePolicy));
    let mut lengths = Vec::with_capacity(documents.len());
    for (row, &(ordinal, text)) in documents.iter().enumerate() {
        if ordinal.0 >= node_count {
            return Err(Invalid("text ordinal outside segment"));
        }
        let mut count = 0usize;
        tokenizer.token_stream(text).process(&mut |token| {
            count += usize::from(token.text.len() <= MAX_TOKEN_LEN);
        });
        lengths.push(bounded_u32(count)?);
        writer.add_document(tantivy::doc!(body=>text,source=>row as u64))?;
    }
    writer.commit()?;
    writer.wait_merging_threads()?;
    let mut blocks = seal::blocks(&index, &dir, &name, documents, &lengths)?;
    if !spec.is_default() {
        blocks.push(spec.encode()?);
    }
    Ok(blocks)
}

#[derive(Clone, Copy)]
struct DocRow {
    source: u32,
    ordinal: LocalOrdinal,
    length: u32,
}

pub struct TextIndex {
    spec: AnalyzerSpec,
    searcher: Searcher,
    body: Field,
    rows: Vec<Vec<DocRow>>,
    addresses: Vec<DocAddress>,
}
impl TextIndex {
    pub fn open(segment: &UnifiedSegment) -> Result<Self> {
        Self::open_with_registry(segment, &TextAnalyzerRegistry::default())
    }

    /// Require a registered analyzer with precisely the identity used at seal.
    pub fn open_with_registry(
        segment: &UnifiedSegment,
        registry: &TextAnalyzerRegistry,
    ) -> Result<Self> {
        Self::open_inner(segment, Some(registry))
    }

    /// Validate storage and document bindings without interpreting any terms.
    /// Only the host performing a search can supply its analyzer registry.
    pub(crate) fn open_for_validation(segment: &UnifiedSegment) -> Result<Self> {
        Self::open_inner(segment, None)
    }

    fn open_inner(
        segment: &UnifiedSegment,
        registry: Option<&TextAnalyzerRegistry>,
    ) -> Result<Self> {
        let segment_reader = SegmentReader::open(segment)?;
        let block = |kind| {
            segment_reader
                .extension(kind)
                .ok_or(Invalid("required text block missing"))
        };
        let spec =
            if segment_reader.header().capabilities & crate::format::TEXT_CUSTOM_ANALYZER != 0 {
                AnalyzerSpec::decode(&block(ExtensionBlock::TEXT_ANALYZER)?)?
            } else {
                AnalyzerSpec::default_spec()
            };
        let tokenizer = registry.map(|registry| registry.get(&spec)).transpose()?;
        let dir = SegmentDirectory::mount(
            &block(ExtensionBlock::TEXT_DIRECTORY)?,
            &block(ExtensionBlock::TEXT_FILES)?,
        )?;
        let index = Index::open(dir)?;
        let name = spec.tokenizer_name();
        let (expected, body, _) = schema(&name);
        if index.schema() != expected {
            return Err(Invalid("unexpected Tantivy schema"));
        }
        if let Some(tokenizer) = tokenizer {
            index.tokenizers().register(&name, tokenizer);
        }
        let searcher = read_index(&index)?;
        let map = block(ExtensionBlock::TEXT_DOC_MAP)?;
        let mut raw = map.bytes.as_ref();
        if take(&mut raw, 4)? != b"TM01"
            || word(&mut raw)? as usize != searcher.segment_readers().len()
            || map.count > raw.len() / 12
        {
            return Err(Invalid("DocId map dimensions"));
        }
        let mut groups = BTreeMap::new();
        for _ in searcher.segment_readers() {
            let uuid =
                std::str::from_utf8(take(&mut raw, 32)?).map_err(|_| Invalid("Tantivy UUID"))?;
            let n = word(&mut raw)? as usize;
            let records = take(
                &mut raw,
                n.checked_mul(12).ok_or(Invalid("DocId table overflow"))?,
            )?;
            if groups.insert(uuid, (n, records)).is_some() {
                return Err(Invalid("duplicate Tantivy UUID"));
            }
        }
        if !raw.is_empty() {
            return Err(Invalid("trailing DocId records"));
        }
        let mut rows = Vec::new();
        let mut addresses = vec![None; map.count];
        for (seg, reader) in searcher.segment_readers().iter().enumerate() {
            let (count, mut records) = groups
                .remove(reader.segment_id().uuid_string().as_str())
                .ok_or(Invalid("DocId map refers to another index"))?;
            if count != reader.max_doc() as usize || reader.has_deletes() {
                return Err(Invalid("immutable document count or tombstones"));
            }
            let mut group = Vec::with_capacity(count);
            let source_rows = reader.fast_fields().u64("source_row")?;
            for doc in 0..reader.max_doc() {
                let source = word(&mut records)?;
                let ordinal = LocalOrdinal(word(&mut records)?);
                let length = word(&mut records)?;
                if ordinal.0 >= segment.node_count || source_rows.first(doc) != Some(source.into())
                {
                    return Err(Invalid("invalid document identity"));
                }
                let addr = addresses
                    .get_mut(source as usize)
                    .ok_or(Invalid("unknown source row"))?;
                if addr
                    .replace(DocAddress::new(bounded_u32(seg)?, doc))
                    .is_some()
                {
                    return Err(Invalid("duplicate source row"));
                }
                group.push(DocRow {
                    source,
                    ordinal,
                    length,
                });
            }
            rows.push(group);
        }
        let addresses = addresses
            .into_iter()
            .collect::<Option<Vec<_>>>()
            .ok_or(Invalid("missing document identity"))?;
        Ok(Self {
            spec,
            searcher,
            body,
            rows,
            addresses,
        })
    }
    pub fn analyzer_spec(&self) -> &AnalyzerSpec {
        &self.spec
    }
    pub fn rows(&self) -> usize {
        self.addresses.len()
    }
    pub fn ordinal(&self, row: u32) -> Result<LocalOrdinal> {
        let address = self
            .addresses
            .get(row as usize)
            .ok_or(Invalid("unknown source row"))?;
        Ok(self.rows[address.segment_ord as usize][address.doc_id as usize].ordinal)
    }
    /// Read one stored original document when rewriting an affected segment.
    pub fn document(&self, row: u32) -> Result<String> {
        let address = *self
            .addresses
            .get(row as usize)
            .ok_or(Invalid("unknown source row"))?;
        let doc: TantivyDocument = self.searcher.doc(address)?;
        doc.get_first(self.body)
            .and_then(|value| value.as_str())
            .map(str::to_owned)
            .ok_or(Invalid("missing document body"))
    }
    /// Collect postings for visible rows and the matching snapshot's corpus statistics.
    /// The caller applies the same visibility predicate to its hot rows.
    pub fn candidates(
        &self,
        terms: &[String],
        mut allow: impl FnMut(u32, LocalOrdinal) -> bool,
    ) -> Result<TextCandidates> {
        let mut output = TextCandidates::new(terms.len());
        for (reader, rows) in self.searcher.segment_readers().iter().zip(&self.rows) {
            let mut visible = ontobase_traits::RoaringBitmap::new();
            for (doc, row) in rows.iter().enumerate() {
                if allow(row.source, row.ordinal) {
                    visible.insert(bounded_u32(doc)?);
                    output.stats.documents += 1;
                    output.stats.tokens += u64::from(row.length);
                }
            }
            let inverted = reader.inverted_index(self.body)?;
            let mut matches = BTreeMap::new();
            for (i, term) in terms.iter().enumerate() {
                let term = Term::from_field_text(self.body, term);
                let Some(mut postings) =
                    inverted.read_postings(&term, IndexRecordOption::WithFreqs)?
                else {
                    continue;
                };
                while postings.doc() != TERMINATED {
                    let doc = postings.doc();
                    if visible.contains(doc) {
                        output.stats.document_frequencies[i] += 1;
                        let row = rows[doc as usize];
                        let candidate = matches
                            .entry(doc)
                            .or_insert_with(|| TextMatch::new(row, terms.len()));
                        candidate.term_frequencies[i] = postings.term_freq();
                    }
                    postings.advance();
                }
            }
            output.matches.extend(matches.into_values());
        }
        Ok(output)
    }
}

/// Statistics for the same ordered query terms across all visible files and L0.
#[derive(Debug, Clone)]
pub struct CorpusStats {
    pub documents: u64,
    pub tokens: u64,
    pub document_frequencies: Vec<u64>,
}
impl CorpusStats {
    pub fn new(query_terms: usize) -> Self {
        Self {
            documents: 0,
            tokens: 0,
            document_frequencies: vec![0; query_terms],
        }
    }
    pub fn merge(&mut self, other: &Self) -> Result<()> {
        if self.document_frequencies.len() != other.document_frequencies.len() {
            return Err(Invalid("query statistics dimensions"));
        }
        self.documents = self
            .documents
            .checked_add(other.documents)
            .ok_or(Invalid("corpus size overflow"))?;
        self.tokens = self
            .tokens
            .checked_add(other.tokens)
            .ok_or(Invalid("corpus length overflow"))?;
        for (total, &count) in self
            .document_frequencies
            .iter_mut()
            .zip(&other.document_frequencies)
        {
            *total = total
                .checked_add(count)
                .ok_or(Invalid("document frequency overflow"))?;
        }
        Ok(())
    }
}

#[derive(Debug)]
pub struct TextMatch {
    pub source_row: u32,
    /// Only matches from an immutable OSEG have a local ordinal.
    pub ordinal: Option<LocalOrdinal>,
    length: u32,
    term_frequencies: Vec<u32>,
}
impl TextMatch {
    fn new(row: DocRow, query_terms: usize) -> Self {
        Self {
            source_row: row.source,
            ordinal: Some(row.ordinal),
            length: row.length,
            term_frequencies: vec![0; query_terms],
        }
    }
    pub fn score(&self, stats: &CorpusStats) -> Result<f32> {
        if stats.documents == 0
            || stats.tokens == 0
            || stats.document_frequencies.len() != self.term_frequencies.len()
        {
            return Err(Invalid("inconsistent BM25 corpus statistics"));
        }
        let n = stats.documents as f64;
        let avg = stats.tokens as f64 / n;
        let normalization = 1.2 * (0.25 + 0.75 * f64::from(self.length) / avg);
        let mut score = 0.0;
        for (&tf, &df) in self
            .term_frequencies
            .iter()
            .zip(&stats.document_frequencies)
        {
            if tf == 0 {
                continue;
            }
            if df == 0 || df > stats.documents {
                return Err(Invalid("inconsistent document frequency"));
            }
            let idf = ((n + 1.0) / (df as f64 + 0.5)).ln();
            score += idf * 2.2 * f64::from(tf) / (f64::from(tf) + normalization);
        }
        Ok(score as f32)
    }
}

pub struct TextCandidates {
    pub stats: CorpusStats,
    pub matches: Vec<TextMatch>,
}
impl TextCandidates {
    pub fn new(query_terms: usize) -> Self {
        Self {
            stats: CorpusStats::new(query_terms),
            matches: Vec::new(),
        }
    }
    pub fn push_hot(&mut self, source_row: u32, text: &str, terms: &[String]) -> Result<()> {
        self.push_hot_with_analyzer(source_row, text, terms, &mut analyzer())
    }
    /// Accumulate an L0 document with the same pipeline used for query terms
    /// and the sealed documents in this corpus.
    pub fn push_hot_with_analyzer(
        &mut self,
        source_row: u32,
        text: &str,
        terms: &[String],
        analyzer: &mut TextAnalyzer,
    ) -> Result<()> {
        if terms.len() != self.stats.document_frequencies.len() {
            return Err(Invalid("query dimensions"));
        }
        let mut tokens = analyzer.token_stream(text);
        let mut candidate = TextMatch {
            source_row,
            ordinal: None,
            length: 0,
            term_frequencies: vec![0; terms.len()],
        };
        while tokens.advance() {
            if tokens.token().text.len() > MAX_TOKEN_LEN {
                continue;
            }
            candidate.length = candidate
                .length
                .checked_add(1)
                .ok_or(Invalid("document too long"))?;
            for (i, term) in terms.iter().enumerate() {
                if *term == tokens.token().text {
                    candidate.term_frequencies[i] += 1;
                }
            }
        }
        self.stats.documents += 1;
        self.stats.tokens += u64::from(candidate.length);
        let mut matched = false;
        for (df, &tf) in self
            .stats
            .document_frequencies
            .iter_mut()
            .zip(&candidate.term_frequencies)
        {
            if tf > 0 {
                *df += 1;
                matched = true;
            }
        }
        if matched {
            self.matches.push(candidate);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{attach_extensions, encode_segment};
    use ontobase_id::EntityId;
    use ontobase_traits::{NodeId, TenantId};

    #[test]
    fn mounted_files_retain_original_slice_address_and_owner() {
        let owner = Bytes::from(Vec::from(&b"prefixmetadata!"[..]));
        let target = owner.slice(6..14);
        let ptr = target.as_ptr();
        let mut directory = b"TD01".to_vec();
        directory.extend(1u32.to_be_bytes());
        directory.extend(9u32.to_be_bytes());
        directory.extend(b"meta.json");
        directory.extend(0u64.to_be_bytes());
        directory.extend(8u64.to_be_bytes());
        let dir = SegmentDirectory::mount(
            &ExtensionBlock {
                kind: ExtensionBlock::TEXT_DIRECTORY,
                count: 1,
                bytes: directory.into(),
            },
            &ExtensionBlock {
                kind: ExtensionBlock::TEXT_FILES,
                count: 8,
                bytes: target,
            },
        )
        .unwrap();
        let file = dir.open_read(Path::new("meta.json")).unwrap();
        assert_eq!(file.read_bytes().unwrap().as_ptr(), ptr);
        assert!(dir.open_write(Path::new("body")).is_err());
        assert!(dir.open_read(Path::new("missing")).is_err());
        drop(dir);
        drop(owner);
        assert_eq!(&*file.slice(1..5).read_bytes().unwrap(), b"etad");
    }

    #[test]
    fn visible_cold_postings_and_hot_text_share_bm25_statistics() {
        let nodes = [0, 1].map(|i| (NodeId::Entity(EntityId::new(1, i).unwrap()), true));
        let graph = encode_segment(TenantId(1), &nodes, &[]).unwrap();
        let docs = [
            (LocalOrdinal(0), "Red fox red"),
            (LocalOrdinal(0), "red stale fox"),
            (LocalOrdinal(1), "red bird"),
        ];
        let blocks = build_text_blocks(2, &docs).unwrap();
        let seg = attach_extensions(&graph, blocks).unwrap();
        let reader = SegmentReader::open(&seg).unwrap();
        let dir = SegmentDirectory::mount(
            &reader.extension(ExtensionBlock::TEXT_DIRECTORY).unwrap(),
            &reader.extension(ExtensionBlock::TEXT_FILES).unwrap(),
        )
        .unwrap();
        let payload = seg.contents.as_ptr_range();
        for (path, file) in dir.files.iter().filter(|(_, data)| !data.is_empty()) {
            let mapped = dir.open_read(path).unwrap().read_bytes().unwrap();
            assert_eq!(mapped.as_ptr(), file.as_ptr());
            assert!(payload.contains(&mapped.as_ptr()));
        }
        let index = TextIndex::open(&seg).unwrap();
        assert_eq!(index.rows(), 3);
        assert_eq!(index.ordinal(2).unwrap(), LocalOrdinal(1));
        assert_eq!(index.document(0).unwrap(), "Red fox red");
        assert!(index.document(3).is_err());
        let terms = tokenize("red FOX");
        let mut sealed = index.candidates(&terms, |row, _| row != 1).unwrap();
        let mut hot = TextCandidates::new(terms.len());
        hot.push_hot(3, "fox", &terms).unwrap();
        sealed.stats.merge(&hot.stats).unwrap();
        sealed.matches.extend(hot.matches);
        assert_eq!(sealed.stats.documents, 3);
        assert_eq!(sealed.stats.tokens, 6);
        assert_eq!(sealed.stats.document_frequencies, [2, 2]);
        let mut oracle = TextCandidates::new(terms.len());
        for (row, text) in [(0, docs[0].1), (2, docs[2].1), (3, "fox")] {
            oracle.push_hot(row, text, &terms).unwrap();
        }
        let scores = |hits: &TextCandidates| {
            hits.matches
                .iter()
                .map(|m| (m.source_row, m.score(&hits.stats).unwrap().to_bits()))
                .collect::<BTreeMap<_, _>>()
        };
        assert_eq!(scores(&sealed), scores(&oracle));
    }

    #[test]
    fn document_bindings_reject_mismatched_uuid_source_or_ordinal() {
        let node = NodeId::Entity(EntityId::new(1, 42).unwrap());
        let graph = encode_segment(TenantId(1), &[(node, true)], &[]).unwrap();
        let blocks = build_text_blocks(1, &[(LocalOrdinal(0), "audit")]).unwrap();
        for (offset, value) in [(8, b'X'), (44, 0xff), (48, 0xff)] {
            let mut changed = blocks.clone();
            let mapping = changed
                .iter_mut()
                .find(|b| b.kind == ExtensionBlock::TEXT_DOC_MAP)
                .unwrap();
            let mut bytes = mapping.bytes.to_vec();
            bytes[offset] = value;
            mapping.bytes = bytes.into();
            let segment = attach_extensions(&graph, changed).unwrap();
            assert!(matches!(
                TextIndex::open(&segment),
                Err(TextError::Invalid(_))
            ));
        }
    }

    #[test]
    fn empty_index_preserves_empty_visible_corpus() {
        let graph = encode_segment(TenantId(0), &[], &[]).unwrap();
        let segment = attach_extensions(&graph, build_text_blocks(0, &[]).unwrap()).unwrap();
        let index = TextIndex::open(&segment).unwrap();
        assert_eq!(index.rows(), 0);
        let hits = index.candidates(&tokenize("future"), |_, _| true).unwrap();
        assert!(hits.matches.is_empty());
        assert_eq!(hits.stats.document_frequencies, [0]);
    }
}
