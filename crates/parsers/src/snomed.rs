//! English and Spanish descriptions from a complete SNOMED CT RF2 Snapshot.

use std::{
    collections::HashMap,
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
};

use csv::{ReaderBuilder, StringRecord};
use terminoxide_core_model::{CodeSystem, Concept, Designation};
use thiserror::Error;
use zip::{ZipArchive, result::ZipError};

mod bounded;
mod extension;
mod semantics;
pub use bounded::BoundedRelease;

const CONCEPT: Table = Table("Terminology", "sct2_Concept_Snapshot");
const DESCRIPTION: Table = Table("Terminology", "sct2_Description_Snapshot");
const LANGUAGE: Table = Table("Refset/Language", "der2_cRefset_LanguageSnapshot");
const SYNONYM: &str = "900000000000013009";
const FSN: &str = "900000000000003001";
const PREFERRED: &str = "900000000000548007";
const SPANISH_REFSET: &str = "450828004";
const ARGENTINA_MODULE: &str = "11000221109";
const US_REFSET: &str = "900000000000509007";
const GB_REFSET: &str = "900000000000508004";
const ARGENTINA: u8 = 1;
const SPANISH: u8 = 2;
const US: u8 = 4;
const GB: u8 = 8;

#[derive(Debug, Error)]
pub enum SnomedError {
    #[error("could not read RF2 package")]
    Io(#[from] io::Error),
    #[error("invalid RF2 ZIP")]
    Zip(#[from] ZipError),
    #[error("invalid RF2 table")]
    Csv(#[from] csv::Error),
    #[error("missing RF2 Snapshot table {0}")]
    MissingTable(&'static str),
    #[error("more than one RF2 Snapshot table matches {0}")]
    AmbiguousTable(&'static str),
    #[error("RF2 Snapshot table {0:?} has no release date matching the Concept table")]
    ReleaseDate(String),
    #[error(
        "RF2 extension-only packages require their base edition; supply a complete Edition ZIP"
    )]
    IncompleteEdition,
    #[error("missing RF2 column {0}")]
    MissingColumn(&'static str),
    #[error("invalid {column} at RF2 row {row}")]
    InvalidValue { column: &'static str, row: u64 },
    #[error("duplicate concept {0} in RF2 Snapshot")]
    DuplicateConcept(u64),
    #[error("active concept {0} has no active English or Spanish description")]
    MissingDescription(u64),
    #[error("RF2 scratch database error")]
    Scratch(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("conflicting base and extension RF2 component {0}")]
    ExtensionConflict(String),
}

#[derive(Clone, Copy)]
struct Table(&'static str, &'static str);

enum Input {
    Zip(ZipArchive<File>),
    Directory(PathBuf),
}

struct Entry {
    name: String,
    location: Location,
}

enum Location {
    Zip(usize),
    File(PathBuf),
}

impl Input {
    fn find(&self, table: Table) -> Result<Entry, SnomedError> {
        let matches = |name: &str| name.starts_with(table.1) && name.ends_with(".txt");
        let mut entries = Vec::new();
        match self {
            Self::Zip(archive) => {
                let directory = format!("Snapshot/{}/", table.0);
                for (index, path) in (0..archive.len())
                    .filter_map(|index| archive.name_for_index(index).map(|path| (index, path)))
                {
                    let Some((parent, name)) = path.rsplit_once('/') else {
                        continue;
                    };
                    if (format!("{parent}/") == directory
                        || parent
                            .strip_suffix(directory.trim_end_matches('/'))
                            .is_some_and(|wrapper| wrapper.ends_with('/')))
                        && matches(name)
                    {
                        entries.push(Entry {
                            name: name.into(),
                            location: Location::Zip(index),
                        });
                    }
                }
            }
            Self::Directory(root) => {
                let directory = root.join("Snapshot").join(table.0);
                let files = match fs::read_dir(directory) {
                    Ok(files) => files,
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {
                        return Err(SnomedError::MissingTable(table.1));
                    }
                    Err(error) => return Err(error.into()),
                };
                for file in files {
                    let file = file?;
                    let name = file.file_name().to_string_lossy().into_owned();
                    if matches(&name) && file.file_type()?.is_file() {
                        entries.push(Entry {
                            name,
                            location: Location::File(file.path()),
                        });
                    }
                }
            }
        }
        match entries.len() {
            0 => Err(SnomedError::MissingTable(table.1)),
            1 => Ok(entries.pop().unwrap()),
            _ => Err(SnomedError::AmbiguousTable(table.1)),
        }
    }

    fn read(&mut self, entry: &Entry) -> Result<Box<dyn Read + '_>, SnomedError> {
        match (&mut *self, &entry.location) {
            (Self::Zip(archive), Location::Zip(index)) => Ok(Box::new(archive.by_index(*index)?)),
            (_, Location::File(path)) => Ok(Box::new(File::open(path)?)),
            _ => unreachable!("RF2 entry comes from this input"),
        }
    }
}

pub struct SnomedRelease {
    input: Input,
    file_name: String,
    version: String,
    concept: Entry,
    description: Entry,
    language: Entry,
}

impl SnomedRelease {
    /// Opens a complete RF2 Snapshot edition ZIP or unpacked release directory.
    pub fn open(path: &Path) -> Result<Self, SnomedError> {
        let input = if path.is_dir() {
            Input::Directory(path.into())
        } else {
            Input::Zip(ZipArchive::new(File::open(path)?)?)
        };
        let concept = input.find(CONCEPT)?;
        if concept.name.to_ascii_lowercase().contains("extension") {
            return Err(SnomedError::IncompleteEdition);
        }
        let description = input.find(DESCRIPTION)?;
        let language = input.find(LANGUAGE)?;
        let date = release_date(&concept.name)?;
        for entry in [&description, &language] {
            if release_date(&entry.name)? != date {
                return Err(SnomedError::ReleaseDate(entry.name.clone()));
            }
        }
        let version = format!("{}-{}-{}", &date[..4], &date[4..6], &date[6..]);
        let file_name = path
            .file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy()
            .into_owned();
        Ok(Self {
            input,
            file_name,
            version,
            concept,
            description,
            language,
        })
    }

    pub fn file_name(&self) -> &str {
        &self.file_name
    }

    pub fn release_version(&self) -> &str {
        &self.version
    }

    /// Reads the Snapshot tables sequentially and joins active descriptions by concept.
    /// The join is used during index construction; it is not retained by the server.
    pub fn concepts(
        &mut self,
    ) -> Result<impl Iterator<Item = Result<Concept, SnomedError>> + use<>, SnomedError> {
        let mut descriptions = HashMap::<u64, Vec<Description>>::new();
        rows(
            self.input.read(&self.concept)?,
            ["id", "active"],
            |[id, active], row| {
                if active == "1" {
                    let id = number(id, "id", row)?;
                    if descriptions.insert(id, Vec::new()).is_some() {
                        return Err(SnomedError::DuplicateConcept(id));
                    }
                }
                Ok(())
            },
        )?;

        let mut preferences = HashMap::<u64, u8>::new();
        rows(
            self.input.read(&self.language)?,
            [
                "active",
                "moduleId",
                "refsetId",
                "referencedComponentId",
                "acceptabilityId",
            ],
            |[active, module, refset, id, acceptability], row| {
                if active != "1" || acceptability != PREFERRED {
                    return Ok(());
                }
                let flag = match refset {
                    SPANISH_REFSET if module == ARGENTINA_MODULE => ARGENTINA,
                    SPANISH_REFSET => SPANISH,
                    US_REFSET => US,
                    GB_REFSET => GB,
                    _ => return Ok(()),
                };
                *preferences
                    .entry(number(id, "referencedComponentId", row)?)
                    .or_default() |= flag;
                Ok(())
            },
        )?;

        rows(
            self.input.read(&self.description)?,
            [
                "id",
                "active",
                "conceptId",
                "languageCode",
                "typeId",
                "term",
            ],
            |[id, active, concept, language, kind, value], row| {
                if active != "1"
                    || !matches!(language, "en" | "es")
                    || !matches!(kind, SYNONYM | FSN)
                {
                    return Ok(());
                }
                let Some(terms) = descriptions.get_mut(&number(concept, "conceptId", row)?) else {
                    return Ok(());
                };
                if value.trim().is_empty() {
                    return Err(SnomedError::InvalidValue {
                        column: "term",
                        row,
                    });
                }
                let id = number(id, "id", row)?;
                let flags = preferences.get(&id).copied().unwrap_or(0);
                let (language, rank) = description_rank(language, kind, flags);
                terms.push(Description {
                    id,
                    language,
                    rank,
                    value: value.to_owned(),
                });
                Ok(())
            },
        )?;
        drop(preferences);

        let mut concepts: Vec<_> = descriptions.into_iter().collect();
        concepts.sort_unstable_by_key(|(id, _)| *id);
        Ok(concepts
            .into_iter()
            .map(|(id, terms)| assemble_concept(id, terms)))
    }
}

struct Description {
    id: u64,
    language: &'static str,
    rank: u8,
    value: String,
}

fn description_rank(language: &str, kind: &str, flags: u8) -> (&'static str, u8) {
    match (language, kind) {
        ("en", FSN) => ("en", 3),
        ("en", _) if flags & US != 0 => ("en", 0),
        ("en", _) if flags & GB != 0 => ("en", 1),
        ("en", _) => ("en", 2),
        (_, FSN) => ("es", 3),
        (_, _) if flags & ARGENTINA != 0 => ("es-AR", 0),
        (_, _) if flags & SPANISH != 0 => ("es", 1),
        _ => ("es", 2),
    }
}

fn assemble_concept(id: u64, mut terms: Vec<Description>) -> Result<Concept, SnomedError> {
    terms.sort_unstable_by_key(|term| (term.language != "en", term.rank, term.id));
    let display = terms
        .first()
        .ok_or(SnomedError::MissingDescription(id))?
        .value
        .clone();
    let mut designations: Vec<Designation> = Vec::with_capacity(terms.len());
    for term in terms {
        if !designations.iter().any(|label| {
            label.language.as_deref() == Some(term.language) && label.value == term.value
        }) {
            designations.push(Designation {
                language: Some(term.language.into()),
                value: term.value,
            });
        }
    }
    Ok(Concept {
        system: CodeSystem::SnomedCt,
        code: id.to_string(),
        display,
        designations,
    })
}

fn release_date(name: &str) -> Result<&str, SnomedError> {
    name.strip_suffix(".txt")
        .and_then(|stem| stem.rsplit_once('_').map(|(_, date)| date))
        .filter(|date| date.len() == 8 && date.bytes().all(|byte| byte.is_ascii_digit()))
        .ok_or_else(|| SnomedError::ReleaseDate(name.into()))
}

fn number(value: &str, column: &'static str, row: u64) -> Result<u64, SnomedError> {
    value
        .parse()
        .map_err(|_| SnomedError::InvalidValue { column, row })
}

fn rows<const N: usize>(
    source: impl Read,
    columns: [&'static str; N],
    mut read: impl FnMut([&str; N], u64) -> Result<(), SnomedError>,
) -> Result<(), SnomedError> {
    let mut reader = ReaderBuilder::new()
        .delimiter(b'\t')
        .quoting(false)
        .from_reader(source);
    let headers = reader.headers()?;
    let mut indexes = [0; N];
    for (index, name) in columns.into_iter().enumerate() {
        indexes[index] = headers
            .iter()
            .position(|column| column == name)
            .ok_or(SnomedError::MissingColumn(name))?;
    }
    let mut row = StringRecord::new();
    while reader.read_record(&mut row)? {
        let line = row.position().map_or(0, |position| position.line());
        read(indexes.map(|index| &row[index]), line)?;
    }
    Ok(())
}
