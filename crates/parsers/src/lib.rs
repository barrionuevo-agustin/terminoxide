//! Streaming ingestion of locally supplied terminology releases.

pub mod icd;
pub mod loinc;
pub mod snomed;

pub mod icd10 {
    pub use crate::icd::{IcdError as Icd10Error, IcdRelease as Icd10Release};
}
