//! Semantic records from a SNOMED CT RF2 Snapshot.

use serde::{Deserialize, Serialize};

pub const IS_A: u64 = 116680003;
pub const ICD10_MAP_REFSET: u64 = 447562003;
pub const ARGENTINE_MEDICINE_REFSET: u64 = 331101000221109;

/// Record groups in a prepared RF2 semantic index, in serialization order.
#[derive(Clone, Copy, Debug)]
#[repr(u8)]
pub enum SemanticTable {
    Inactive,
    Relationship,
    Concrete,
    Membership,
    Association,
    Map,
}

#[derive(Debug, Default)]
pub struct Snapshot {
    pub version: String,
    pub inactive: Vec<u64>,
    pub relationships: Vec<(u64, Relationship)>,
    pub concrete: Vec<(u64, ConcreteRelationship)>,
    pub memberships: Vec<(u64, u64)>,
    pub associations: Vec<(u64, Association)>,
    pub icd10_map: Vec<(u64, MapRule)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Relationship {
    pub group: u32,
    pub kind: u64,
    pub target: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ConcreteRelationship {
    pub group: u32,
    pub kind: u64,
    /// RF2 lexical representation, including its type marker.
    pub value: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Association {
    pub refset: u64,
    pub target: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MapRule {
    pub member_id: String,
    pub effective_time: String,
    pub group: u32,
    pub priority: u32,
    pub rule: String,
    pub advice: String,
    pub target: String,
    pub correlation_id: u64,
    pub category_id: u64,
}
