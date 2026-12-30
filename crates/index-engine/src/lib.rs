//! Build-once terminology indexes with memory-mapped, read-only search.

use std::{
    collections::{HashMap, HashSet},
    error::Error,
    fs::{self, File},
    io::{self, BufReader, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

use arc_swap::ArcSwapOption;
use serde::{Deserialize, Serialize};
use tantivy::{
    DocAddress, Index, IndexReader, IndexWriter, Order, ReloadPolicy, Searcher, TantivyDocument,
    TantivyError, Term,
    collector::TopDocs,
    directory::MmapDirectory,
    merge_policy::NoMergePolicy,
    query::{Query, TermQuery},
    schema::{FAST, Field, IndexRecordOption, STORED, STRING, Schema, TextOptions, Value},
    tokenizer::MAX_TOKEN_LEN,
};
use terminoxide_core_model::{CodeSystem, Concept};
use thiserror::Error;
use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

pub mod api;
mod concept_map;
mod scope;
mod search;
mod snomed;

use concept_map::MapReader;
pub use concept_map::{ConceptMap, ConceptMapDescription};
use scope::PreparedScope;
pub use scope::{Scope, ScopeDefinition};
use snomed::SemanticIndex;
use terminoxide_core_model::snomed::{IS_A, Snapshot};

const LEGACY_FORMAT_VERSION: u32 = 1;
const RANKED_FORMAT_VERSION: u32 = 2;
const MULTI_SYSTEM_FORMAT_VERSION: u32 = 3;
const PREFIX_FORMAT_VERSION: u32 = 4;
const SCOPE_FORMAT_VERSION: u32 = 5;
const HEAD_FORMAT_VERSION: u32 = 6;
const FORMAT_VERSION: u32 = 7;
const INDEXED_PREFIX_CHARS: usize = 8;
const MANIFEST: &str = "manifest.json";
const WRITER_MEMORY_BUDGET: usize = 50_000_000;
const CODE_KEY_FIELD: &str = "code_key";
const EXACT_TERM_FIELD: &str = "exact_term";
const CONCEPT_FIELD: &str = "concept";
const TERM_TOKEN_FIELD: &str = "term_token";
const SYSTEM_FIELD: &str = "system";
const SHORT_PREFIX_FIELD: &str = "short_prefix";
const SCOPE_FIELD: &str = "scope";
const LEADING_TOKEN_FIELD: &str = "leading_token";
const SHORTEST_LABEL_FIELD: &str = "shortest_label";
const SUBTYPE_COUNT_FIELD: &str = "subtype_count";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexSource {
    pub system: CodeSystem,
    pub file_name: String,
    pub release_version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexManifest {
    pub format_version: u32,
    pub source: IndexSource,
    pub concept_count: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<IndexedSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snomed_semantic_version: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scopes: Vec<Scope>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub concept_maps: Vec<ConceptMapDescription>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexedSource {
    #[serde(flatten)]
    pub source: IndexSource,
    pub concept_count: u64,
}

impl IndexManifest {
    pub fn source_for(&self, system: CodeSystem) -> Option<&IndexSource> {
        self.sources
            .iter()
            .find(|entry| entry.source.system == system)
            .map(|entry| &entry.source)
            .or_else(|| (self.source.system == system).then_some(&self.source))
    }

    pub fn release_version(&self, system: CodeSystem) -> Option<&str> {
        self.source_for(system)?.release_version.as_deref()
    }

    fn contains_system(&self, system: CodeSystem) -> bool {
        self.source_for(system).is_some()
    }
}

#[derive(Debug, Error)]
pub enum IndexError {
    #[error("index output already exists: {0}")]
    OutputExists(PathBuf),
    #[error("invalid terminology input")]
    Input(#[source] Box<dyn Error + Send + Sync>),
    #[error("release contains no concepts")]
    EmptyRelease,
    #[error("more than one release was supplied for {0}")]
    DuplicateSource(&'static str),
    #[error("duplicate concept code {0:?}")]
    DuplicateCode(String),
    #[error("expected concepts from {expected}, found {actual}")]
    UnexpectedCodeSystem {
        expected: &'static str,
        actual: &'static str,
    },
    #[error("unsupported index format version {0}")]
    UnsupportedFormat(u32),
    #[error("ranked search requires index format 2; reindex to a new directory")]
    RankedSearchRequiresReindex,
    #[error("index schema does not match the manifest format")]
    SchemaMismatch,
    #[error("manifest reports {expected} concepts, but the index contains {actual}")]
    CountMismatch { expected: u64, actual: u64 },
    #[error("index document has no stored concept")]
    MissingConcept,
    #[error("RF2 semantic version does not match the indexed SNOMED CT terms")]
    SemanticVersionMismatch,
    #[error("invalid RF2 semantic index")]
    InvalidSemanticIndex,
    #[error("invalid or unmatched terminology scope {0:?}")]
    InvalidScope(String),
    #[error("invalid or unmatched ConceptMap {0:?}")]
    InvalidConceptMap(String),
    #[error("index I/O error")]
    Io(#[from] io::Error),
    #[error("invalid index JSON")]
    Json(#[from] serde_json::Error),
    #[error("Tantivy index error")]
    Tantivy(#[from] TantivyError),
}

/// Builds and validates an index in a sibling temporary directory before publishing it.
/// The destination must be absent.
pub fn build_index<E>(
    destination: &Path,
    source: IndexSource,
    concepts: impl IntoIterator<Item = Result<Concept, E>>,
) -> Result<IndexManifest, IndexError>
where
    E: Error + Send + Sync + 'static,
{
    build_with_sources(destination, vec![source], concepts, BuildAssets::default())
}

/// Builds one read-only index from multiple terminology releases.
pub fn build_combined_index<E>(
    destination: &Path,
    sources: Vec<IndexSource>,
    concepts: impl IntoIterator<Item = Result<Concept, E>>,
) -> Result<IndexManifest, IndexError>
where
    E: Error + Send + Sync + 'static,
{
    build_with_sources(destination, sources, concepts, BuildAssets::default())
}

/// Builds a new generation by adding or replacing one terminology release.
pub fn build_release_index<E>(
    destination: &Path,
    previous: Option<&TerminologyEngine>,
    source: IndexSource,
    concepts: impl IntoIterator<Item = Result<Concept, E>>,
    snomed: Option<Snapshot>,
) -> Result<IndexManifest, IndexError>
where
    E: Error + Send + Sync + 'static,
{
    let semantic = snomed.map(|snapshot| (snapshot.version.clone(), SemanticInput::New(snapshot)));
    build_release(destination, previous, source, concepts, semantic, false)
}

/// Builds a managed RF2 generation using disk-backed, ordered semantic records.
pub fn build_bounded_snomed_index<E>(
    destination: &Path,
    previous: Option<&TerminologyEngine>,
    source: IndexSource,
    concepts: impl IntoIterator<Item = Result<Concept, E>>,
    semantic_rows: impl IntoIterator<Item = io::Result<(u8, u64, Vec<u8>)>>,
    scratch: &Path,
) -> Result<IndexManifest, IndexError>
where
    E: Error + Send + Sync + 'static,
{
    let version = source
        .release_version
        .clone()
        .ok_or(IndexError::SemanticVersionMismatch)?;
    let files = tempfile::tempdir_in(scratch)?;
    SemanticIndex::build_ordered(files.path(), semantic_rows)?;
    let directory = MmapDirectory::open(files.path()).map_err(tantivy::TantivyError::from)?;
    let semantic = SemanticIndex::open(&directory)?;
    build_release(
        destination,
        previous,
        source,
        concepts,
        Some((version, SemanticInput::Copy(&semantic))),
        true,
    )
}

fn build_release<E>(
    destination: &Path,
    previous: Option<&TerminologyEngine>,
    source: IndexSource,
    concepts: impl IntoIterator<Item = Result<Concept, E>>,
    semantic: Option<(String, SemanticInput<'_>)>,
    bounded: bool,
) -> Result<IndexManifest, IndexError>
where
    E: Error + Send + Sync + 'static,
{
    let system = source.system;
    let incoming = concepts.into_iter().map(|result| {
        let concept = result.map_err(|error| IndexError::Input(Box::new(error)))?;
        if concept.system != system {
            return Err(IndexError::UnexpectedCodeSystem {
                expected: system.as_str(),
                actual: concept.system.as_str(),
            });
        }
        Ok(concept)
    });
    let Some(previous) = previous else {
        return build_with_sources(
            destination,
            vec![source],
            incoming,
            BuildAssets {
                semantic,
                bounded,
                ..BuildAssets::default()
            },
        );
    };

    let mut sources = previous.index_sources();
    if let Some(current) = sources.iter_mut().find(|entry| entry.system == system) {
        *current = source;
    } else {
        sources.push(source);
    }
    let retained = previous.stored_concepts().filter(|result| {
        !result
            .as_ref()
            .is_ok_and(|concept| concept.system == system)
    });
    let semantic = semantic.or_else(|| {
        (system != CodeSystem::SnomedCt)
            .then(|| previous.semantic_input())
            .flatten()
    });
    build_with_sources(
        destination,
        sources,
        retained.chain(incoming),
        BuildAssets {
            semantic,
            scopes: previous.stored_scopes()?,
            maps: previous.map_inputs(),
            bounded,
        },
    )
}

enum SemanticInput<'a> {
    New(Snapshot),
    Copy(&'a SemanticIndex),
}

enum MapInput<'a> {
    New(ConceptMap),
    Copy(&'a ConceptMapDescription, &'a MapReader),
}

impl MapInput<'_> {
    fn description(&self) -> &ConceptMapDescription {
        match self {
            Self::New(map) => &map.description,
            Self::Copy(description, _) => description,
        }
    }
}

#[derive(Default)]
struct BuildAssets<'a> {
    semantic: Option<(String, SemanticInput<'a>)>,
    scopes: Vec<PreparedScope>,
    maps: Vec<MapInput<'a>>,
    bounded: bool,
}

fn build_with_sources<E>(
    destination: &Path,
    sources: Vec<IndexSource>,
    concepts: impl IntoIterator<Item = Result<Concept, E>>,
    assets: BuildAssets<'_>,
) -> Result<IndexManifest, IndexError>
where
    E: Error + Send + Sync + 'static,
{
    let BuildAssets {
        semantic,
        mut scopes,
        maps,
        bounded,
    } = assets;
    require_absent(destination)?;
    let source = sources.first().cloned().ok_or(IndexError::EmptyRelease)?;
    let mut counts = Vec::new();
    for source in sources {
        if counts
            .iter()
            .any(|entry: &IndexedSource| entry.source.system == source.system)
        {
            return Err(IndexError::DuplicateSource(source.system.as_str()));
        }
        counts.push(IndexedSource {
            source,
            concept_count: 0,
        });
    }
    if let Some((version, _)) = &semantic
        && !counts.iter().any(|entry| {
            entry.source.system == CodeSystem::SnomedCt
                && entry.source.release_version.as_ref() == Some(version)
        })
    {
        return Err(IndexError::SemanticVersionMismatch);
    }
    for scope in &scopes {
        scope.validate(&counts)?;
    }
    let mut ids = HashSet::new();
    for map in &maps {
        let description = map.description();
        description.validate(&counts)?;
        if !ids.insert((&description.url, &description.version)) {
            return Err(IndexError::InvalidConceptMap(description.url.clone()));
        }
    }
    let parent = destination
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let staging = tempfile::Builder::new()
        .prefix(".terminoxide-build-")
        .tempdir_in(parent)?;

    let mut subtype_counts = HashMap::new();
    if scopes
        .iter()
        .any(|scope| scope.scope.system == CodeSystem::SnomedCt)
    {
        let mut edges = match &semantic {
            Some((_, SemanticInput::New(snapshot))) => snapshot
                .relationships
                .iter()
                .filter_map(|&(source, row)| (row.kind == IS_A).then_some((row.target, source)))
                .collect(),
            Some((_, SemanticInput::Copy(index))) => index.subtype_edges()?,
            None => Vec::new(),
        };
        edges.sort_unstable();
        edges.dedup();
        for (parent, _) in edges {
            *subtype_counts.entry(parent).or_default() += 1;
        }
    }
    write_index(
        staging.path(),
        &mut counts,
        concepts,
        &mut scopes,
        &subtype_counts,
        bounded,
    )?;
    let snomed_semantic_version = match semantic {
        Some((version, SemanticInput::New(snapshot))) => {
            SemanticIndex::build(staging.path(), snapshot)?;
            Some(version)
        }
        Some((version, SemanticInput::Copy(index))) => {
            index.copy(staging.path())?;
            Some(version)
        }
        None => None,
    };
    let mut concept_maps = Vec::new();
    for (ordinal, map) in maps.into_iter().enumerate() {
        concept_maps.push(match map {
            MapInput::New(map) => map.build(staging.path(), ordinal)?,
            MapInput::Copy(description, map) => {
                map.copy(staging.path(), ordinal)?;
                description.clone()
            }
        });
    }
    let manifest = IndexManifest {
        format_version: FORMAT_VERSION,
        source,
        concept_count: counts.iter().map(|entry| entry.concept_count).sum(),
        sources: counts,
        snomed_semantic_version,
        scopes: scopes.into_iter().map(|entry| entry.scope).collect(),
        concept_maps,
    };
    let mut manifest_file = File::create(staging.path().join(MANIFEST))?;
    serde_json::to_writer_pretty(&mut manifest_file, &manifest)?;
    writeln!(manifest_file)?;
    manifest_file.sync_all()?;
    drop(manifest_file);

    // Reopen the index as a reader, then close its mappings before renaming on Windows.
    drop(TerminologyEngine::open(staging.path())?);
    require_absent(destination)?;
    fs::rename(staging.path(), destination)?;
    Ok(manifest)
}

fn require_absent(path: &Path) -> Result<(), IndexError> {
    match fs::symlink_metadata(path) {
        Ok(_) => Err(IndexError::OutputExists(path.to_path_buf())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn write_index<E>(
    path: &Path,
    sources: &mut [IndexedSource],
    concepts: impl IntoIterator<Item = Result<Concept, E>>,
    scopes: &mut [PreparedScope],
    subtype_counts: &HashMap<u64, u64>,
    bounded: bool,
) -> Result<(), IndexError>
where
    E: Error + Send + Sync + 'static,
{
    let (schema, fields) = Fields::define(FORMAT_VERSION);
    let token_field = fields.term_token.ok_or(IndexError::SchemaMismatch)?;
    let prefix_field = fields.short_prefix.ok_or(IndexError::SchemaMismatch)?;
    let scope_field = fields.scope.ok_or(IndexError::SchemaMismatch)?;
    let leading_field = fields.leading_token.ok_or(IndexError::SchemaMismatch)?;
    let label_length_field = fields.shortest_label.ok_or(IndexError::SchemaMismatch)?;
    let subtype_field = fields.subtype_count.ok_or(IndexError::SchemaMismatch)?;
    let index = Index::create_in_dir(path, schema)?;
    let budget = if bounded {
        24_000_000
    } else {
        WRITER_MEMORY_BUDGET
    };
    let mut writer: IndexWriter<TantivyDocument> = index.writer_with_num_threads(1, budget)?;
    // Consolidate this immutable snapshot after indexing to avoid expanding
    // every fuzzy token independently against many Lucene-style segments.
    writer.set_merge_policy(Box::new(NoMergePolicy));

    let mut codes = HashSet::new();
    for concept in concepts {
        let concept = concept.map_err(|error| IndexError::Input(Box::new(error)))?;
        let entry = sources
            .iter_mut()
            .find(|entry| entry.source.system == concept.system)
            .ok_or(IndexError::UnexpectedCodeSystem {
                expected: "a declared source",
                actual: concept.system.as_str(),
            })?;

        let mut document = TantivyDocument::default();
        document.add_text(fields.code_key, code_key(concept.system, &concept.code));
        if let Some(field) = fields.system {
            document.add_text(field, concept.system.as_str());
        }
        document.add_text(fields.concept, serde_json::to_string(&concept)?);
        let mut scoped = false;
        for scope in scopes
            .iter_mut()
            .filter(|scope| scope.scope.system == concept.system)
        {
            if scope.take_membership(&concept) {
                document.add_text(scope_field, &scope.scope.id);
                scoped = true;
            }
        }
        let mut shortest_label = u64::MAX;
        let mut preferred_languages = HashSet::new();
        for (term, language) in std::iter::once((concept.display.as_str(), None)).chain(
            concept
                .designations
                .iter()
                .map(|term| (term.value.as_str(), term.language.as_deref())),
        ) {
            let normalized = normalize(term);
            if !normalized.is_empty() {
                document.add_text(fields.exact_term, &normalized);
                let mut words = search::tokens(&normalized).peekable();
                let preferred = scoped && preferred_languages.insert(language);
                if preferred && let Some(first) = words.peek() {
                    document.add_text(leading_field, *first);
                }
                let mut word_count = 0;
                for token in words {
                    document.add_text(token_field, token);
                    word_count += 1;
                }
                if preferred && word_count != 0 {
                    // Prefer fewer words, then a shorter normalized label.
                    let length = ((word_count as u64) << 32) | normalized.len() as u64;
                    shortest_label = shortest_label.min(length);
                }
                if normalized.len() <= MAX_TOKEN_LEN {
                    for (start, character) in normalized.char_indices().take(INDEXED_PREFIX_CHARS) {
                        document
                            .add_text(prefix_field, &normalized[..start + character.len_utf8()]);
                    }
                }
            }
        }
        if shortest_label != u64::MAX {
            document.add_u64(label_length_field, shortest_label);
            let count = if concept.system == CodeSystem::SnomedCt {
                concept
                    .code
                    .parse::<u64>()
                    .ok()
                    .and_then(|code| subtype_counts.get(&code))
                    .copied()
                    .unwrap_or_default()
            } else {
                0
            };
            document.add_u64(subtype_field, count);
        }
        if !codes.insert((concept.system, concept.code.clone())) {
            return Err(IndexError::DuplicateCode(concept.code));
        }
        writer.add_document(document)?;
        entry.concept_count += 1;
    }

    if sources.iter().any(|entry| entry.concept_count == 0) {
        return Err(IndexError::EmptyRelease);
    }
    if let Some(unmatched) = scopes.iter().find(|scope| !scope.codes.is_empty()) {
        return Err(IndexError::InvalidScope(unmatched.scope.id.clone()));
    }
    writer.commit()?;
    let segments = index.searchable_segment_ids()?;
    let document_count: u64 = sources.iter().map(|source| source.concept_count).sum();
    if segments.len() > 1 && document_count < u64::from(i32::MAX as u32) {
        writer.merge(&segments).wait()?;
    }
    writer.wait_merging_threads()?;
    Ok(())
}

struct Fields {
    code_key: Field,
    exact_term: Field,
    concept: Field,
    term_token: Option<Field>,
    system: Option<Field>,
    short_prefix: Option<Field>,
    scope: Option<Field>,
    leading_token: Option<Field>,
    shortest_label: Option<Field>,
    subtype_count: Option<Field>,
}

impl Fields {
    fn define(version: u32) -> (Schema, Self) {
        let ranked = version >= RANKED_FORMAT_VERSION;
        let mut schema = Schema::builder();
        let code_options = if ranked {
            TextOptions::from(STRING | FAST)
        } else {
            TextOptions::from(STRING)
        };
        let fields = Self {
            code_key: schema.add_text_field(CODE_KEY_FIELD, code_options),
            exact_term: schema.add_text_field(EXACT_TERM_FIELD, STRING),
            concept: schema.add_text_field(CONCEPT_FIELD, STORED),
            term_token: ranked.then(|| schema.add_text_field(TERM_TOKEN_FIELD, STRING)),
            system: (version >= MULTI_SYSTEM_FORMAT_VERSION)
                .then(|| schema.add_text_field(SYSTEM_FIELD, STRING)),
            short_prefix: (version >= PREFIX_FORMAT_VERSION)
                .then(|| schema.add_text_field(SHORT_PREFIX_FIELD, STRING)),
            scope: (version >= SCOPE_FORMAT_VERSION)
                .then(|| schema.add_text_field(SCOPE_FIELD, STRING)),
            leading_token: (version >= HEAD_FORMAT_VERSION)
                .then(|| schema.add_text_field(LEADING_TOKEN_FIELD, STRING)),
            shortest_label: (version >= HEAD_FORMAT_VERSION)
                .then(|| schema.add_u64_field(SHORTEST_LABEL_FIELD, FAST)),
            subtype_count: (version >= FORMAT_VERSION)
                .then(|| schema.add_u64_field(SUBTYPE_COUNT_FIELD, FAST)),
        };
        (schema.build(), fields)
    }
}

/// A fixed search snapshot of an on-disk index.
pub struct TerminologyEngine {
    searcher: Searcher,
    fields: Fields,
    manifest: IndexManifest,
    fuzzy_postings: Arc<search::FuzzyCache>,
    snomed: Option<SemanticIndex>,
    concept_maps: Vec<MapReader>,
}

#[derive(Clone, Copy)]
struct SearchFilter<'a> {
    system: Option<CodeSystem>,
    scope: Option<&'a str>,
}

/// The immutable index generation observed by both query transports.
#[derive(Clone, Default)]
pub struct ActiveIndex(Arc<ArcSwapOption<TerminologyEngine>>);

impl ActiveIndex {
    pub fn load(&self) -> Result<Arc<TerminologyEngine>, api::QueryError> {
        self.0.load_full().ok_or(api::QueryError::IndexUnavailable)
    }

    pub fn publish(&self, engine: Arc<TerminologyEngine>) {
        self.0.store(Some(engine));
    }
}

impl From<Arc<TerminologyEngine>> for ActiveIndex {
    fn from(engine: Arc<TerminologyEngine>) -> Self {
        Self(Arc::new(ArcSwapOption::from(Some(engine))))
    }
}

impl TerminologyEngine {
    /// Opens a published index from disk without starting an index writer or file watcher.
    pub fn open(path: &Path) -> Result<Self, IndexError> {
        let manifest: IndexManifest =
            serde_json::from_reader(BufReader::new(File::open(path.join(MANIFEST))?))?;
        if !matches!(
            manifest.format_version,
            LEGACY_FORMAT_VERSION
                | RANKED_FORMAT_VERSION
                | MULTI_SYSTEM_FORMAT_VERSION
                | PREFIX_FORMAT_VERSION
                | SCOPE_FORMAT_VERSION
                | HEAD_FORMAT_VERSION
                | FORMAT_VERSION
        ) {
            return Err(IndexError::UnsupportedFormat(manifest.format_version));
        }

        let index = Index::open_in_dir(path)?;
        let mut snomed = None;
        let mut concept_maps = Vec::new();
        if manifest.snomed_semantic_version.is_some() || !manifest.concept_maps.is_empty() {
            let directory = MmapDirectory::open(path).map_err(TantivyError::from)?;
            if let Some(version) = &manifest.snomed_semantic_version {
                if manifest.release_version(CodeSystem::SnomedCt) != Some(version.as_str()) {
                    return Err(IndexError::SemanticVersionMismatch);
                }
                snomed = Some(SemanticIndex::open(&directory)?);
            }
            for (ordinal, description) in manifest.concept_maps.iter().enumerate() {
                description.validate(&manifest.sources)?;
                concept_maps.push(MapReader::open(&directory, ordinal)?);
            }
        }
        let (expected_schema, fields) = Fields::define(manifest.format_version);
        if index.schema() != expected_schema {
            return Err(IndexError::SchemaMismatch);
        }
        let reader: IndexReader = index
            .reader_builder()
            .reload_policy(ReloadPolicy::Manual)
            .try_into()?;
        let searcher = reader.searcher();
        let actual = searcher.num_docs();
        if actual != manifest.concept_count {
            return Err(IndexError::CountMismatch {
                expected: manifest.concept_count,
                actual,
            });
        }
        Ok(Self {
            searcher,
            fields,
            manifest,
            fuzzy_postings: Arc::default(),
            snomed,
            concept_maps,
        })
    }

    pub fn manifest(&self) -> &IndexManifest {
        &self.manifest
    }

    /// Builds the current format from the stored concepts in this read-only index.
    pub fn reindex(&self, destination: &Path) -> Result<IndexManifest, IndexError> {
        self.reindex_with_assets(destination, None, None, Vec::new())
    }

    /// Publishes stored terms and semantic data from the same SNOMED CT release.
    pub fn reindex_with_assets(
        &self,
        destination: &Path,
        snomed: Option<(&str, Snapshot)>,
        scopes: Option<Vec<ScopeDefinition>>,
        maps: Vec<ConceptMap>,
    ) -> Result<IndexManifest, IndexError> {
        if let Some((source_file_name, _)) = &snomed
            && self
                .manifest
                .source_for(CodeSystem::SnomedCt)
                .map(|source| source.file_name.as_str())
                != Some(*source_file_name)
        {
            return Err(IndexError::SemanticVersionMismatch);
        }
        let scopes = match scopes {
            Some(scopes) => {
                PreparedScope::prepare(scopes, snomed.as_ref().map(|(_, snapshot)| snapshot))?
            }
            None => self.stored_scopes()?,
        };
        let semantic = snomed
            .map(|(_, snapshot)| (snapshot.version.clone(), SemanticInput::New(snapshot)))
            .or_else(|| self.semantic_input());
        let mut retained = self.map_inputs();
        retained.retain(|entry| {
            !maps.iter().any(|map| {
                entry.description().url == map.description.url
                    && entry.description().version == map.description.version
            })
        });
        retained.extend(maps.into_iter().map(MapInput::New));
        build_with_sources(
            destination,
            self.index_sources(),
            self.stored_concepts(),
            BuildAssets {
                semantic,
                scopes,
                maps: retained,
                bounded: false,
            },
        )
    }

    fn map_inputs(&self) -> Vec<MapInput<'_>> {
        self.manifest
            .concept_maps
            .iter()
            .zip(&self.concept_maps)
            .map(|(description, reader)| MapInput::Copy(description, reader))
            .collect()
    }

    fn stored_scopes(&self) -> Result<Vec<PreparedScope>, IndexError> {
        use tantivy::{DocSet, TERMINATED, query::EnableScoring};

        self.manifest
            .scopes
            .iter()
            .map(|scope| {
                let field = self.fields.scope.ok_or(IndexError::SchemaMismatch)?;
                let weight = term_query(field, &scope.id)
                    .weight(EnableScoring::disabled_from_searcher(&self.searcher))?;
                let mut codes = HashSet::new();
                for (ordinal, segment) in self.searcher.segment_readers().iter().enumerate() {
                    let mut scorer = weight.scorer(segment, 1.0)?;
                    while scorer.doc() != TERMINATED {
                        if !segment.is_deleted(scorer.doc()) {
                            codes.insert(
                                self.concept(DocAddress::new(ordinal as u32, scorer.doc()))?
                                    .code,
                            );
                        }
                        scorer.advance();
                    }
                }
                Ok(PreparedScope {
                    scope: scope.clone(),
                    codes,
                })
            })
            .collect()
    }

    fn semantic_input(&self) -> Option<(String, SemanticInput<'_>)> {
        self.manifest
            .snomed_semantic_version
            .clone()
            .zip(self.snomed.as_ref().map(SemanticInput::Copy))
    }

    /// Publishes a new snapshot that includes one additional terminology release.
    pub fn extend_index(
        &self,
        destination: &Path,
        source: IndexSource,
        concepts: impl IntoIterator<Item = Concept>,
    ) -> Result<IndexManifest, IndexError> {
        let system = source.system;
        let mut sources = self.index_sources();
        sources.push(source);
        let added = concepts.into_iter().map(|concept| {
            if concept.system == system {
                Ok(concept)
            } else {
                Err(IndexError::UnexpectedCodeSystem {
                    expected: system.as_str(),
                    actual: concept.system.as_str(),
                })
            }
        });
        build_with_sources(
            destination,
            sources,
            self.stored_concepts().chain(added),
            BuildAssets {
                semantic: self.semantic_input(),
                scopes: self.stored_scopes()?,
                maps: self.map_inputs(),
                bounded: false,
            },
        )
    }

    fn index_sources(&self) -> Vec<IndexSource> {
        if self.manifest.sources.is_empty() {
            vec![self.manifest.source.clone()]
        } else {
            self.manifest
                .sources
                .iter()
                .map(|entry| entry.source.clone())
                .collect()
        }
    }

    fn stored_concepts(&self) -> impl Iterator<Item = Result<Concept, IndexError>> + '_ {
        self.searcher
            .segment_readers()
            .iter()
            .enumerate()
            .flat_map(|(segment, reader)| {
                reader
                    .doc_ids_alive()
                    .map(move |doc| DocAddress::new(segment as u32, doc))
            })
            .map(|address| self.concept(address))
    }

    /// Looks up a code within its code system.
    pub fn lookup(&self, system: CodeSystem, code: &str) -> Result<Option<Concept>, IndexError> {
        let query = term_query(self.fields.code_key, &code_key(system, code));
        self.searcher
            .search(&query, &TopDocs::with_limit(1).order_by_score())?
            .into_iter()
            .next()
            .map(|(_, address)| self.concept(address))
            .transpose()
    }

    /// Matches a whole preferred term or designation after case and accent normalization.
    pub fn search_exact(&self, text: &str, limit: usize) -> Result<Vec<Concept>, IndexError> {
        let normalized = normalize(text);
        let limit = self.result_limit(limit);
        if normalized.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }

        let query = term_query(self.fields.exact_term, &normalized);
        if self.fields.term_token.is_some() {
            return self.matches_by_code(&query, limit);
        }
        self.searcher
            .search(&query, &TopDocs::with_limit(limit).order_by_score())?
            .into_iter()
            .map(|(_, address)| self.concept(address))
            .collect()
    }

    fn result_limit(&self, limit: usize) -> usize {
        limit.min(usize::try_from(self.searcher.num_docs()).unwrap_or(usize::MAX))
    }

    fn filtered_query(&self, query: Box<dyn Query>, filter: SearchFilter<'_>) -> Box<dyn Query> {
        let term = self.fields.scope.zip(filter.scope).or_else(|| {
            self.fields
                .system
                .zip(filter.system.map(CodeSystem::as_str))
        });
        match term {
            Some((field, value)) => Box::new(search::SystemFilter {
                query,
                system: Term::from_field_text(field, value),
            }),
            None => query,
        }
    }

    fn matches_by_code(
        &self,
        query: &dyn tantivy::query::Query,
        limit: usize,
    ) -> Result<Vec<Concept>, IndexError> {
        self.resolve_addresses(self.addresses_by_code(query, limit)?)
    }

    fn addresses_by_code(
        &self,
        query: &dyn Query,
        limit: usize,
    ) -> Result<Vec<DocAddress>, IndexError> {
        let collector =
            TopDocs::with_limit(limit).order_by_string_fast_field(CODE_KEY_FIELD, Order::Asc);
        Ok(self
            .searcher
            .search(query, &collector)?
            .into_iter()
            .map(|(_, address)| address)
            .collect())
    }

    fn resolve_addresses(&self, addresses: Vec<DocAddress>) -> Result<Vec<Concept>, IndexError> {
        addresses
            .into_iter()
            .map(|address| self.concept(address))
            .collect()
    }

    fn concept(&self, address: DocAddress) -> Result<Concept, IndexError> {
        let document: TantivyDocument = self.searcher.doc(address)?;
        let value = document
            .get_first(self.fields.concept)
            .and_then(|value| value.as_str())
            .ok_or(IndexError::MissingConcept)?;
        Ok(serde_json::from_str(value)?)
    }
}

fn code_key(system: CodeSystem, code: &str) -> String {
    format!("{}:{}", system.as_str(), code)
}

fn term_query(field: Field, text: &str) -> TermQuery {
    TermQuery::new(Term::from_field_text(field, text), IndexRecordOption::Basic)
}

fn normalize(text: &str) -> String {
    let text = text.trim();
    if text.is_ascii() {
        return text.to_ascii_lowercase();
    }
    text.nfd()
        .filter(|&character| !is_combining_mark(character))
        .flat_map(char::to_lowercase)
        .collect()
}
