//! Domain types shared by ingestion, indexing, and query transports.

use serde::{Deserialize, Serialize};

pub mod snomed;

/// Identifies the vocabulary to which a concept code belongs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CodeSystem {
    SnomedCt,
    Loinc,
    #[serde(rename = "icd-10")]
    Icd10,
    #[serde(rename = "icd-11")]
    Icd11,
}

impl CodeSystem {
    pub fn from_canonical(url: &str) -> Option<Self> {
        match url {
            "http://snomed.info/sct" => Some(Self::SnomedCt),
            "http://loinc.org" => Some(Self::Loinc),
            "http://hl7.org/fhir/sid/icd-10" => Some(Self::Icd10),
            "http://id.who.int/icd/release/11/mms" => Some(Self::Icd11),
            _ => None,
        }
    }

    /// Returns the canonical identifier shared by CLI arguments and index keys.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SnomedCt => "snomed-ct",
            Self::Loinc => "loinc",
            Self::Icd10 => "icd-10",
            Self::Icd11 => "icd-11",
        }
    }
}

/// A concept identified by the pair `(system, code)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Concept {
    pub system: CodeSystem,
    pub code: String,
    pub display: String,
    pub designations: Vec<Designation>,
}

/// An alternate term, optionally tagged with a BCP 47 language code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Designation {
    pub value: String,
    pub language: Option<String>,
}
