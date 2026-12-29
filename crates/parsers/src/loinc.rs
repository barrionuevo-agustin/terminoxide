//! Streaming reader for the primary LOINC table in a CSV or release ZIP.

use std::{
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
};

use csv::{Reader, ReaderBuilder, StringRecord, Trim};
use terminoxide_core_model::{CodeSystem, Concept, Designation};
use thiserror::Error;
use zip::{ZipArchive, result::ZipError};

mod linguistic;

const CODE_COLUMN: &str = "LOINC_NUM";
const DISPLAY_COLUMN: &str = "LONG_COMMON_NAME";
const DESIGNATION_COLUMNS: [&str; 3] = ["SHORTNAME", "CONSUMER_NAME", "DisplayName"];

#[derive(Debug, Error)]
pub enum LoincError {
    #[error("could not open LOINC input {path:?}")]
    Open {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("invalid LOINC ZIP")]
    Zip(#[from] ZipError),
    #[error("LOINC ZIP has no primary Loinc.csv table")]
    MissingTable,
    #[error("LOINC ZIP has more than one primary Loinc.csv table")]
    AmbiguousTable,
    #[error("LOINC ZIP has more than one {0} linguistic variant table")]
    AmbiguousVariant(&'static str),
    #[error("invalid LOINC CSV")]
    Csv(#[from] csv::Error),
    #[error("LOINC column {0} is required")]
    MissingColumn(&'static str),
    #[error("LOINC column {0} occurs more than once")]
    DuplicateColumn(&'static str),
    #[error("LOINC column {column} is empty at CSV line {line}")]
    EmptyField { column: &'static str, line: u64 },
}

enum Input {
    Csv {
        file: File,
        variants: PathBuf,
    },
    Zip {
        archive: ZipArchive<File>,
        table: usize,
    },
}

/// A local LOINC release. A ZIP is opened in place and the table is decompressed on demand.
pub struct LoincRelease {
    file_name: String,
    release_version: Option<String>,
    input: Input,
}

impl LoincRelease {
    /// Opens a standalone CSV, an unpacked release directory, or the official release ZIP.
    pub fn open(path: &Path) -> Result<Self, LoincError> {
        let path = if path.is_dir() {
            let release_table = path.join("LoincTable").join("Loinc.csv");
            if release_table.is_file() {
                release_table
            } else {
                path.join("Loinc.csv")
            }
        } else {
            path.to_path_buf()
        };
        let file = File::open(&path).map_err(|source| LoincError::Open {
            path: path.clone(),
            source,
        })?;
        let file_name = path
            .file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy()
            .into_owned();
        if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"))
        {
            let archive = ZipArchive::new(file)?;
            let mut candidates = (0..archive.len())
                .filter(|&entry| archive.name_for_index(entry).is_some_and(is_primary_table));
            let table = candidates.next().ok_or(LoincError::MissingTable)?;
            if candidates.next().is_some() {
                return Err(LoincError::AmbiguousTable);
            }
            return Ok(Self {
                release_version: version_from_stem(path.file_stem().and_then(|stem| stem.to_str())),
                input: Input::Zip { archive, table },
                file_name,
            });
        }

        Ok(Self {
            file_name,
            release_version: None,
            input: Input::Csv {
                file,
                variants: variant_directory(&path),
            },
        })
    }

    pub fn file_name(&self) -> &str {
        &self.file_name
    }

    /// The release version recorded in a conventional Loinc_<version>.zip filename.
    pub fn release_version(&self) -> Option<&str> {
        self.release_version.as_deref()
    }

    /// Streams concepts from the release. Consume this iterator once per opened release.
    pub fn concepts(&mut self) -> Result<LoincRecords<'_>, LoincError> {
        let (source, translations): (Box<dyn Read + '_>, _) = match &mut self.input {
            Input::Csv { file, variants } => {
                (Box::new(file), linguistic::from_directory(variants)?)
            }
            Input::Zip { archive, table } => {
                let translations = linguistic::from_zip(archive)?;
                (Box::new(archive.by_index(*table)?), translations)
            }
        };
        LoincRecords::new(source, translations)
    }
}

fn variant_directory(table: &Path) -> PathBuf {
    let parent = table.parent().unwrap_or_else(|| Path::new("."));
    let release = if parent
        .file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case("LoincTable"))
    {
        parent.parent().unwrap_or_else(|| Path::new("."))
    } else {
        parent
    };
    release.join("AccessoryFiles").join("LinguisticVariants")
}

fn is_primary_table(entry: &str) -> bool {
    let mut components = entry.rsplit('/');
    components
        .next()
        .is_some_and(|name| name.eq_ignore_ascii_case("Loinc.csv"))
        && components
            .next()
            .is_none_or(|parent| parent.eq_ignore_ascii_case("LoincTable"))
}

fn version_from_stem(stem: Option<&str>) -> Option<String> {
    let (name, version) = stem?.split_once('_')?;
    let (major, minor) = version.split_once('.')?;
    let numeric = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    (name.eq_ignore_ascii_case("Loinc") && numeric(major) && numeric(minor))
        .then(|| version.to_owned())
}

/// A streaming iterator over the primary LOINC table.
pub struct LoincRecords<'a> {
    reader: Reader<Box<dyn Read + 'a>>,
    record: StringRecord,
    code: usize,
    display: usize,
    designations: [Option<usize>; DESIGNATION_COLUMNS.len()],
    translations: linguistic::Translations,
}

impl<'a> LoincRecords<'a> {
    fn new(
        source: Box<dyn Read + 'a>,
        translations: linguistic::Translations,
    ) -> Result<Self, LoincError> {
        let mut reader = ReaderBuilder::new().trim(Trim::Headers).from_reader(source);
        let headers = reader.headers()?;
        let code = required_column(headers, CODE_COLUMN)?;
        let display = required_column(headers, DISPLAY_COLUMN)?;
        let designations =
            DESIGNATION_COLUMNS.map(|column| headers.iter().position(|name| name == column));
        Ok(Self {
            reader,
            record: StringRecord::new(),
            code,
            display,
            designations,
            translations,
        })
    }

    fn concept(&mut self) -> Result<Concept, LoincError> {
        let line = self.record.position().map_or(0, |position| position.line());
        let code = self.record[self.code].trim();
        if code.is_empty() {
            return Err(LoincError::EmptyField {
                column: CODE_COLUMN,
                line,
            });
        }
        let display = self.record[self.display].trim();
        if display.is_empty() {
            return Err(LoincError::EmptyField {
                column: DISPLAY_COLUMN,
                line,
            });
        }

        let mut designations: Vec<Designation> = Vec::new();
        for index in self.designations.iter().flatten() {
            let value = self.record[*index].trim();
            if !value.is_empty()
                && value != display
                && !designations.iter().any(|entry| entry.value == value)
            {
                designations.push(Designation {
                    value: value.to_owned(),
                    language: None,
                });
            }
        }
        designations.extend(self.translations.remove(code).into_iter().flatten());

        Ok(Concept {
            system: CodeSystem::Loinc,
            code: code.to_owned(),
            display: display.to_owned(),
            designations,
        })
    }
}

impl Iterator for LoincRecords<'_> {
    type Item = Result<Concept, LoincError>;

    fn next(&mut self) -> Option<Self::Item> {
        match self.reader.read_record(&mut self.record) {
            Ok(true) => Some(self.concept()),
            Ok(false) => None,
            Err(error) => Some(Err(error.into())),
        }
    }
}

fn required_column(headers: &StringRecord, column: &'static str) -> Result<usize, LoincError> {
    let mut matches = headers
        .iter()
        .enumerate()
        .filter_map(|(index, name)| (name == column).then_some(index));
    let index = matches.next().ok_or(LoincError::MissingColumn(column))?;
    if matches.next().is_some() {
        return Err(LoincError::DuplicateColumn(column));
    }
    Ok(index)
}
