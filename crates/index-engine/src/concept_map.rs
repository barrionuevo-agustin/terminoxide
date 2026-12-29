//! Directional FHIR R4 ConceptMaps with a memory-mapped source-code index.

use std::{
    collections::BTreeMap,
    fs::File,
    io::{BufWriter, Read, Write},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use tantivy::directory::{Directory, OwnedBytes};
use tantivy_fst::{Map, MapBuilder, raw::Fst};
use terminoxide_core_model::CodeSystem;

use crate::{IndexError, IndexedSource};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConceptMapDescription {
    pub url: String,
    pub version: String,
    pub source: CodeSystem,
    pub source_version: String,
    pub target: CodeSystem,
    pub target_version: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Target {
    pub(crate) code: Option<String>,
    pub(crate) equivalence: String,
    pub(crate) conditional: bool,
}

pub struct ConceptMap {
    pub(crate) description: ConceptMapDescription,
    entries: BTreeMap<String, Vec<Target>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Resource {
    resource_type: String,
    url: String,
    version: String,
    status: String,
    group: Vec<Group>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Group {
    source: String,
    source_version: String,
    target: String,
    target_version: String,
    element: Vec<Element>,
    unmapped: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct Element {
    code: String,
    #[serde(default)]
    target: Vec<FhirTarget>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FhirTarget {
    code: Option<String>,
    equivalence: String,
    depends_on: Option<serde_json::Value>,
    product: Option<serde_json::Value>,
}

impl ConceptMap {
    /// Reads an active explicit FHIR R4 ConceptMap with a single directional release pair.
    pub fn from_fhir(reader: impl Read) -> Result<Self, IndexError> {
        let resource: Resource = serde_json::from_reader(reader)?;
        let invalid = || IndexError::InvalidConceptMap(resource.url.clone());
        let first = resource.group.first().ok_or_else(invalid)?;
        let source = CodeSystem::from_canonical(&first.source).ok_or_else(invalid)?;
        let target = CodeSystem::from_canonical(&first.target).ok_or_else(invalid)?;
        if resource.resource_type != "ConceptMap"
            || resource.status != "active"
            || [
                &resource.url,
                &resource.version,
                &first.source_version,
                &first.target_version,
            ]
            .iter()
            .any(|value| value.is_empty() || value.trim() != *value)
        {
            return Err(invalid());
        }
        let mut entries = BTreeMap::<_, Vec<_>>::new();
        for group in &resource.group {
            if group.source != first.source
                || group.source_version != first.source_version
                || group.target != first.target
                || group.target_version != first.target_version
                || group.unmapped.is_some()
            {
                return Err(invalid());
            }
            for element in &group.element {
                if element.code.is_empty() || element.code.trim() != element.code {
                    return Err(invalid());
                }
                let targets = entries.entry(element.code.clone()).or_default();
                for target in &element.target {
                    if !matches!(
                        target.equivalence.as_str(),
                        "relatedto"
                            | "equivalent"
                            | "equal"
                            | "wider"
                            | "subsumes"
                            | "narrower"
                            | "specializes"
                            | "inexact"
                            | "unmatched"
                            | "disjoint"
                    ) || target
                        .code
                        .as_ref()
                        .is_some_and(|code| code.is_empty() || code.trim() != code)
                        || (target.code.is_none() && target.equivalence != "unmatched")
                    {
                        return Err(invalid());
                    }
                    targets.push(Target {
                        code: target.code.clone(),
                        equivalence: target.equivalence.clone(),
                        conditional: target.depends_on.is_some() || target.product.is_some(),
                    });
                }
            }
        }
        Ok(Self {
            description: ConceptMapDescription {
                url: resource.url,
                version: resource.version,
                source,
                source_version: first.source_version.clone(),
                target,
                target_version: first.target_version.clone(),
            },
            entries,
        })
    }

    pub(crate) fn build(
        self,
        path: &Path,
        ordinal: usize,
    ) -> Result<ConceptMapDescription, IndexError> {
        let (values, keys) = files(ordinal);
        let mut values = BufWriter::new(File::create(path.join(values))?);
        let mut keys = MapBuilder::new(BufWriter::new(File::create(path.join(keys))?))
            .map_err(|_| IndexError::InvalidConceptMap(self.description.url.clone()))?;
        let mut offset = 0u64;
        for (code, targets) in self.entries {
            let payload = serde_json::to_vec(&targets)?;
            let len = u32::try_from(payload.len())
                .map_err(|_| IndexError::InvalidConceptMap(self.description.url.clone()))?;
            keys.insert(code, offset)
                .map_err(|_| IndexError::InvalidConceptMap(self.description.url.clone()))?;
            values.write_all(&len.to_le_bytes())?;
            values.write_all(&payload)?;
            offset += u64::from(len) + 4;
        }
        // Keep the sidecar mappable even when the map contains no source codes.
        values.write_all(&[0])?;
        sync(values)?;
        sync(
            keys.into_inner()
                .map_err(|_| IndexError::InvalidConceptMap(self.description.url.clone()))?,
        )?;
        Ok(self.description)
    }
}

impl ConceptMapDescription {
    pub(crate) fn validate(&self, sources: &[IndexedSource]) -> Result<(), IndexError> {
        let matches = |system, version: &str| {
            sources.iter().any(|entry| {
                let source = &entry.source;
                source.system == system
                    && source.release_version.as_deref().is_some_and(|loaded| {
                        loaded == version
                            || (system == CodeSystem::SnomedCt
                                && source.file_name.contains("Argentina-Edition")
                                && version
                                    .strip_prefix("http://snomed.info/sct/11000221109/version/")
                                    == Some(loaded.replace('-', "").as_str()))
                    })
            })
        };
        if !matches(self.source, &self.source_version)
            || !matches(self.target, &self.target_version)
        {
            return Err(IndexError::InvalidConceptMap(self.url.clone()));
        }
        Ok(())
    }
}

pub(crate) struct MapReader {
    keys: Map<OwnedBytes>,
    values: OwnedBytes,
}

impl MapReader {
    pub(crate) fn open(directory: &dyn Directory, ordinal: usize) -> Result<Self, IndexError> {
        let (values, keys) = files(ordinal);
        let read = |file: &Path| -> Result<_, IndexError> {
            Ok(directory
                .open_read(file)
                .map_err(tantivy::TantivyError::from)?
                .read_bytes()?)
        };
        Ok(Self {
            keys: Map::from(
                Fst::new(read(&keys)?)
                    .map_err(|_| IndexError::InvalidConceptMap(keys.display().to_string()))?,
            ),
            values: read(&values)?,
        })
    }

    pub(crate) fn copy(&self, path: &Path, ordinal: usize) -> Result<(), IndexError> {
        let (values, keys) = files(ordinal);
        let key_bytes = self.keys.as_fst().to_vec();
        for (name, bytes) in [(values, &*self.values), (keys, key_bytes.as_slice())] {
            let mut file = File::create(path.join(name))?;
            file.write_all(bytes)?;
            file.sync_all()?;
        }
        Ok(())
    }

    pub(crate) fn targets(&self, code: &str) -> Result<Vec<Target>, IndexError> {
        let Some(offset) = self.keys.get(code) else {
            return Ok(Vec::new());
        };
        let invalid = || IndexError::InvalidConceptMap("invalid source offset".into());
        let offset = usize::try_from(offset).map_err(|_| invalid())?;
        let header = self.values.get(offset..).ok_or_else(invalid)?;
        let (length, rest) = header.split_first_chunk::<4>().ok_or_else(invalid)?;
        let payload = rest
            .get(..u32::from_le_bytes(*length) as usize)
            .ok_or_else(invalid)?;
        Ok(serde_json::from_slice(payload)?)
    }
}

fn files(ordinal: usize) -> (PathBuf, PathBuf) {
    (
        format!("concept-map-{ordinal}.bin").into(),
        format!("concept-map-{ordinal}.fst").into(),
    )
}

fn sync(mut file: BufWriter<File>) -> std::io::Result<()> {
    file.flush()?;
    file.get_ref().sync_all()
}
