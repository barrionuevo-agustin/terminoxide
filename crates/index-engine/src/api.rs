//! Shared query semantics for JSON and gRPC clients.

use serde::{Deserialize, Serialize};
use terminoxide_core_model::{CodeSystem, Concept, Designation};
use thiserror::Error;

use crate::{IndexError, TerminologyEngine};

mod snomed;
pub use snomed::*;

#[derive(Debug, Deserialize)]
pub struct TranslateRequest {
    pub url: String,
    pub version: String,
    pub system: CodeSystem,
    pub source_version: String,
    pub code: String,
    pub language: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct Translation {
    pub status: ClassificationStatus,
    pub map: crate::ConceptMapDescription,
    pub concept: Option<QueryConcept>,
    pub equivalence: Option<String>,
}

const MAX_QUERY_BYTES: usize = 1024;
const MAX_CODE_BYTES: usize = 128;
const DEFAULT_LIMIT: u32 = 10;
const MAX_LIMIT: u32 = 100;

#[derive(Debug, Deserialize)]
pub struct SearchRequest {
    #[serde(alias = "q")]
    pub query: String,
    pub system: Option<CodeSystem>,
    pub limit: Option<u32>,
    pub language: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct LookupRequest {
    pub system: CodeSystem,
    pub code: String,
    pub language: Option<String>,
    pub version: Option<String>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueryConcept {
    pub system: CodeSystem,
    pub code: String,
    pub display: String,
    pub designations: Vec<Designation>,
    pub display_language: String,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchResponse {
    pub concepts: Vec<QueryConcept>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LookupResponse {
    pub concept: QueryConcept,
}

#[derive(Debug, Deserialize)]
pub struct ScopedSearchRequest {
    pub scope: String,
    #[serde(alias = "q")]
    pub query: Option<String>,
    pub version: Option<String>,
    pub offset: Option<u32>,
    pub limit: Option<u32>,
    pub language: Option<String>,
    pub include_total: Option<bool>,
}

#[derive(Debug, Serialize)]
pub struct ScopedSearchResponse {
    pub version: String,
    pub offset: u32,
    pub total: Option<usize>,
    pub concepts: Vec<QueryConcept>,
}

#[derive(Debug, Deserialize)]
pub struct ValidateRequest {
    pub system: CodeSystem,
    pub code: String,
    pub version: Option<String>,
    pub scope: Option<String>,
    pub display: Option<String>,
    pub language: Option<String>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ValidationStatus {
    Valid,
    UnknownCode,
    InactiveCode,
    OutsideScope,
    DisplayMismatch,
}

#[derive(Debug, Serialize)]
pub struct ValidateResponse {
    pub status: ValidationStatus,
    pub version: Option<String>,
    pub concept: Option<QueryConcept>,
}

#[derive(Debug, Error)]
pub enum QueryError {
    #[error("{0}")]
    InvalidArgument(&'static str),
    #[error("concept not found")]
    NotFound,
    #[error("the requested release is not loaded")]
    VersionUnavailable,
    #[error("no terminology edition has been imported")]
    IndexUnavailable,
    #[error("the index does not contain the data for this operation")]
    CapabilityUnavailable,
    #[error("index query failed")]
    Index(#[from] IndexError),
}

pub fn search(
    engine: &TerminologyEngine,
    request: SearchRequest,
) -> Result<SearchResponse, QueryError> {
    let query = request.query.trim();
    if query.is_empty() || query.len() > MAX_QUERY_BYTES {
        return Err(QueryError::InvalidArgument(
            "query must contain 1 to 1024 bytes",
        ));
    }
    let limit = request.limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIMIT).contains(&limit) {
        return Err(QueryError::InvalidArgument(
            "limit must be between 1 and 100",
        ));
    }
    let language = preferred_languages(request.language.as_deref())?;
    let concepts = engine
        .search_system(query, limit as usize, request.system)?
        .into_iter()
        .map(|concept| localize(concept, language))
        .collect();
    Ok(SearchResponse { concepts })
}

pub fn lookup(
    engine: &TerminologyEngine,
    request: LookupRequest,
) -> Result<LookupResponse, QueryError> {
    let code = request.code.trim();
    if code.is_empty() || code.len() > MAX_CODE_BYTES {
        return Err(QueryError::InvalidArgument(
            "code must contain 1 to 128 bytes",
        ));
    }
    if request.version.is_some() {
        require_version(
            request.version.as_deref(),
            engine.manifest().release_version(request.system),
        )?;
    }
    let language = preferred_languages(request.language.as_deref())?;
    let concept = engine
        .lookup(request.system, code)?
        .ok_or(QueryError::NotFound)?;
    Ok(LookupResponse {
        concept: localize(concept, language),
    })
}

pub fn scoped_search(
    engine: &TerminologyEngine,
    request: ScopedSearchRequest,
) -> Result<ScopedSearchResponse, QueryError> {
    let scope = find_scope(engine, &request.scope)?;
    require_version(request.version.as_deref(), Some(&scope.version))?;
    let query = request.query.as_deref().unwrap_or("").trim();
    if query.len() > MAX_QUERY_BYTES {
        return Err(QueryError::InvalidArgument(
            "query must contain at most 1024 bytes",
        ));
    }
    let limit = request.limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIMIT).contains(&limit) {
        return Err(QueryError::InvalidArgument(
            "limit must be between 1 and 100",
        ));
    }
    let offset = request.offset.unwrap_or_default();
    if offset > 10_000 && !query.is_empty() {
        return Err(QueryError::InvalidArgument("offset must be at most 10000"));
    }
    let languages = preferred_languages(request.language.as_deref())?;
    let (concepts, total) = engine.scoped_page(
        scope,
        query,
        offset as usize,
        limit as usize,
        request.include_total.unwrap_or(false),
    )?;
    Ok(ScopedSearchResponse {
        version: scope.version.clone(),
        offset,
        total,
        concepts: concepts
            .into_iter()
            .map(|concept| localize(concept, languages))
            .collect(),
    })
}

pub fn validate(
    engine: &TerminologyEngine,
    request: ValidateRequest,
) -> Result<ValidateResponse, QueryError> {
    let code = request.code.trim();
    if code.is_empty() || code.len() > MAX_CODE_BYTES {
        return Err(QueryError::InvalidArgument(
            "code must contain 1 to 128 bytes",
        ));
    }
    let version = engine.manifest().release_version(request.system);
    if engine.manifest().source_for(request.system).is_none() {
        return Err(QueryError::VersionUnavailable);
    }
    require_version(request.version.as_deref(), version)?;
    let languages = preferred_languages(request.language.as_deref())?;
    let scope = request
        .scope
        .as_deref()
        .map(|id| find_scope(engine, id))
        .transpose()?;
    if scope.is_some_and(|scope| scope.system != request.system) {
        return Err(QueryError::InvalidArgument(
            "scope and code system must match",
        ));
    }
    let concept = engine.lookup(request.system, code)?;
    let status = match &concept {
        Some(concept) => {
            if let Some(scope) = scope
                && !engine.scope_contains(&scope.id, request.system, code)?
            {
                ValidationStatus::OutsideScope
            } else if request.display.as_deref().is_some_and(|display| {
                display != concept.display
                    && !concept
                        .designations
                        .iter()
                        .any(|term| display == term.value)
            }) {
                ValidationStatus::DisplayMismatch
            } else {
                ValidationStatus::Valid
            }
        }
        None => {
            if request.system == CodeSystem::SnomedCt
                && let (Some(semantic), Ok(code)) = (&engine.snomed, code.parse::<u64>())
                && semantic.inactive(code)?
            {
                ValidationStatus::InactiveCode
            } else {
                ValidationStatus::UnknownCode
            }
        }
    };
    Ok(ValidateResponse {
        status,
        version: version.map(str::to_owned),
        concept: concept.map(|concept| localize(concept, languages)),
    })
}

fn find_scope<'a>(engine: &'a TerminologyEngine, id: &str) -> Result<&'a crate::Scope, QueryError> {
    engine
        .manifest()
        .scopes
        .iter()
        .find(|scope| scope.id == id)
        .ok_or(QueryError::NotFound)
}

fn require_version(requested: Option<&str>, loaded: Option<&str>) -> Result<(), QueryError> {
    if requested.is_some() && requested != loaded {
        return Err(QueryError::VersionUnavailable);
    }
    Ok(())
}

pub fn translate(
    engine: &TerminologyEngine,
    request: TranslateRequest,
) -> Result<Translation, QueryError> {
    let languages = preferred_languages(request.language.as_deref())?;
    let code = request.code.trim();
    if code.is_empty() || code.len() > MAX_CODE_BYTES {
        return Err(QueryError::InvalidArgument(
            "code must contain 1 to 128 bytes",
        ));
    }
    let (ordinal, map) = engine
        .manifest()
        .concept_maps
        .iter()
        .enumerate()
        .find(|(_, map)| map.url == request.url && map.version == request.version)
        .ok_or(QueryError::NotFound)?;
    if map.source != request.system {
        return Err(QueryError::InvalidArgument(
            "the code system must match the direction of the ConceptMap",
        ));
    }
    require_version(Some(&request.source_version), Some(&map.source_version))?;
    if engine.lookup(map.source, code)?.is_none() {
        return Err(QueryError::NotFound);
    }
    let targets = engine.concept_maps[ordinal].targets(code)?;
    let mut response = Translation {
        status: ClassificationStatus::Unmapped,
        map: map.clone(),
        concept: None,
        equivalence: None,
    };
    let mut relevant = targets
        .iter()
        .filter(|target| target.equivalence != "unmatched");
    let Some(first) = relevant.next() else {
        return Ok(response);
    };
    response.status = ClassificationStatus::RequiresReview;
    if first.conditional
        || !matches!(first.equivalence.as_str(), "equal" | "equivalent")
        || relevant.any(|target| {
            target.code != first.code
                || target.conditional
                || !matches!(target.equivalence.as_str(), "equal" | "equivalent")
        })
    {
        return Ok(response);
    }
    if let Some(code) = &first.code
        && let Some(concept) = engine.lookup(map.target, code)?
    {
        response.status = ClassificationStatus::Mapped;
        response.concept = Some(localize(concept, languages));
        response.equivalence = Some(first.equivalence.clone());
    }
    Ok(response)
}

fn preferred_languages(requested: Option<&str>) -> Result<&'static [&'static str], QueryError> {
    match requested
        .unwrap_or("en")
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "en" | "en-us" | "en-gb" => Ok(&[]),
        "es" | "es-419" | "es-mx" => Ok(&["es-MX", "es-AR", "es", "es-ES"]),
        "es-ar" => Ok(&["es-AR", "es", "es-MX", "es-ES"]),
        "es-es" => Ok(&["es-ES", "es", "es-MX", "es-AR"]),
        _ => Err(QueryError::InvalidArgument(
            "language must be en, en-US, en-GB, es, es-419, es-MX, es-AR, or es-ES",
        )),
    }
}

fn localize(concept: Concept, languages: &[&str]) -> QueryConcept {
    let fallbacks: &[&str] = match concept.system {
        CodeSystem::SnomedCt => &["en", "es-AR", "es"],
        CodeSystem::Icd10 | CodeSystem::Icd11 => &["en", "en-US", "en-GB"],
        _ => &[],
    };
    let mut languages = languages.iter().chain(fallbacks).copied();
    let preferred = languages.find_map(|language| {
        concept
            .designations
            .iter()
            .find(|designation| {
                designation
                    .language
                    .as_deref()
                    .is_some_and(|tag| tag.eq_ignore_ascii_case(language))
            })
            .map(|designation| (&designation.value, language))
    });
    let (display, display_language) = match preferred {
        Some((term, language)) => (term.clone(), language.to_owned()),
        None if matches!(concept.system, CodeSystem::Icd10 | CodeSystem::Icd11) => {
            let language = concept
                .designations
                .iter()
                .find(|designation| {
                    designation.value == concept.display && designation.language.is_some()
                })
                .and_then(|designation| designation.language.as_deref())
                .unwrap_or("und");
            (concept.display, language.to_owned())
        }
        None => (concept.display, "en".into()),
    };
    QueryConcept {
        system: concept.system,
        code: concept.code,
        display,
        designations: concept.designations,
        display_language,
    }
}
