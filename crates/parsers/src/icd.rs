//! Imports local FHIR R4 CodeSystem JSON releases of ICD-10 and ICD-11 MMS.

use std::{fs::File, io::BufReader, path::Path};

use serde::Deserialize;
use terminoxide_core_model::{CodeSystem, Concept, Designation};
use thiserror::Error;

const ICD10_URI: &str = "http://hl7.org/fhir/sid/icd-10";
const ICD11_MMS_URI: &str = "http://id.who.int/icd/release/11/mms";

#[derive(Debug, Error)]
pub enum IcdError {
    #[error("could not read ICD release")]
    Io(#[from] std::io::Error),
    #[error("invalid FHIR CodeSystem JSON")]
    Json(#[from] serde_json::Error),
    #[error("expected a FHIR CodeSystem with canonical URL {0}")]
    UnexpectedSystem(&'static str),
    #[error("a complete {0} CodeSystem with concepts is required")]
    IncompleteRelease(&'static str),
    #[error("the ICD CodeSystem must specify its release version")]
    MissingVersion,
    #[error("the ICD CodeSystem declares {expected} codes, but contains {actual}")]
    CountMismatch { expected: usize, actual: usize },
    #[error("invalid ICD code or display for {0:?}")]
    InvalidConcept(String),
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FhirCodeSystem {
    resource_type: String,
    url: String,
    #[serde(default)]
    version: String,
    content: String,
    language: Option<String>,
    count: Option<usize>,
    #[serde(default)]
    concept: Vec<FhirConcept>,
}

#[derive(Deserialize)]
struct FhirConcept {
    code: String,
    #[serde(default)]
    display: String,
    #[serde(default)]
    designation: Vec<Designation>,
    #[serde(default)]
    concept: Vec<FhirConcept>,
}

/// One versioned ICD edition supplied by the operator.
pub struct IcdRelease {
    file_name: String,
    version: String,
    concepts: Vec<Concept>,
}

impl IcdRelease {
    /// Opens an ICD-10 release.
    pub fn open(path: &Path) -> Result<Self, IcdError> {
        Self::open_edition(path, CodeSystem::Icd10, "ICD-10", ICD10_URI)
    }

    /// Opens an ICD-11 Mortality and Morbidity Statistics release.
    pub fn open_mms(path: &Path) -> Result<Self, IcdError> {
        Self::open_edition(path, CodeSystem::Icd11, "ICD-11 MMS", ICD11_MMS_URI)
    }

    fn open_edition(
        path: &Path,
        system: CodeSystem,
        edition: &'static str,
        canonical: &'static str,
    ) -> Result<Self, IcdError> {
        let resource: FhirCodeSystem = serde_json::from_reader(BufReader::new(File::open(path)?))?;
        if resource.resource_type != "CodeSystem" || resource.url != canonical {
            return Err(IcdError::UnexpectedSystem(canonical));
        }
        if resource.content != "complete" || resource.concept.is_empty() {
            return Err(IcdError::IncompleteRelease(edition));
        }
        if resource.version.trim().is_empty() {
            return Err(IcdError::MissingVersion);
        }

        let language = resource.language.filter(|value| !value.trim().is_empty());
        let mut concepts = Vec::new();
        let mut pending = resource.concept;
        pending.reverse();
        while let Some(node) = pending.pop() {
            if node.code.trim().is_empty() || node.display.trim().is_empty() {
                return Err(IcdError::InvalidConcept(node.code));
            }
            let mut designations = Vec::new();
            if let Some(language) = &language {
                designations.push(Designation {
                    value: node.display.clone(),
                    language: Some(language.clone()),
                });
            }
            for mut designation in node.designation {
                designation.language = designation
                    .language
                    .filter(|value| !value.trim().is_empty());
                if !designation.value.trim().is_empty() && !designations.contains(&designation) {
                    designations.push(designation);
                }
            }
            concepts.push(Concept {
                system,
                code: node.code,
                display: node.display,
                designations,
            });
            pending.extend(node.concept.into_iter().rev());
        }
        if let Some(expected) = resource.count
            && expected != concepts.len()
        {
            return Err(IcdError::CountMismatch {
                expected,
                actual: concepts.len(),
            });
        }
        Ok(Self {
            file_name: path
                .file_name()
                .unwrap_or(path.as_os_str())
                .to_string_lossy()
                .into_owned(),
            version: resource.version,
            concepts,
        })
    }

    pub fn file_name(&self) -> &str {
        &self.file_name
    }

    pub fn release_version(&self) -> &str {
        &self.version
    }

    pub fn into_concepts(self) -> impl Iterator<Item = Concept> {
        self.concepts.into_iter()
    }
}
