use std::{
    collections::HashMap,
    fs::File,
    io::{self, Read},
    path::Path,
};

use csv::{ReaderBuilder, StringRecord, Trim};
use terminoxide_core_model::Designation;
use zip::ZipArchive;

use super::{CODE_COLUMN, DISPLAY_COLUMN, LoincError, required_column};

const SPANISH_FILES: [(&str, &str); 3] = [
    ("es-MX", "esMX28LinguisticVariant.csv"),
    ("es-AR", "esAR7LinguisticVariant.csv"),
    ("es-ES", "esES12LinguisticVariant.csv"),
];
const REQUIRED_AXES: [&str; 5] = ["COMPONENT", "PROPERTY", "TIME_ASPCT", "SYSTEM", "SCALE_TYP"];

pub(super) type Translations = HashMap<String, Vec<Designation>>;

pub(super) fn from_zip(archive: &mut ZipArchive<File>) -> Result<Translations, LoincError> {
    let mut translations = Translations::new();
    for (language, name) in SPANISH_FILES {
        let mut entries = (0..archive.len()).filter(|&entry| {
            let Some(path) = archive.name_for_index(entry) else {
                return false;
            };
            let mut parts = path.rsplit('/');
            [name, "LinguisticVariants", "AccessoryFiles"]
                .into_iter()
                .all(|expected| {
                    parts
                        .next()
                        .is_some_and(|part| part.eq_ignore_ascii_case(expected))
                })
        });
        if let Some(entry) = entries.next() {
            if entries.next().is_some() {
                return Err(LoincError::AmbiguousVariant(name));
            }
            read_variant(archive.by_index(entry)?, language, &mut translations)?;
        }
    }
    Ok(translations)
}

pub(super) fn from_directory(directory: &Path) -> Result<Translations, LoincError> {
    let mut translations = Translations::new();
    for (language, name) in SPANISH_FILES {
        let path = directory.join(name);
        match File::open(&path) {
            Ok(file) => read_variant(file, language, &mut translations)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(source) => return Err(LoincError::Open { path, source }),
        }
    }
    Ok(translations)
}

fn read_variant(
    source: impl Read,
    language: &str,
    translations: &mut Translations,
) -> Result<(), LoincError> {
    let mut reader = ReaderBuilder::new().trim(Trim::Headers).from_reader(source);
    let headers = reader.headers()?;
    let code_column = required_column(headers, CODE_COLUMN)?;
    let name_column = required_column(headers, DISPLAY_COLUMN)?;
    let column = |label| headers.iter().position(|name| name == label);
    let display_column = column("LinguisticVariantDisplayName");
    let short_column = column("SHORTNAME");
    let axes = REQUIRED_AXES.map(column);
    let method_column = column("METHOD_TYP");
    let mut row = StringRecord::new();
    while reader.read_record(&mut row)? {
        let code = row[code_column].trim();
        if code.is_empty() {
            return Err(LoincError::EmptyField {
                column: CODE_COLUMN,
                line: row.position().map_or(0, |position| position.line()),
            });
        }
        let value_at = |column: Option<usize>| column.map_or("", |index| row[index].trim());
        let preferred = value_at(display_column);
        let long_name = row[name_column].trim();
        let short_name = value_at(short_column);
        let axis_values = axes.map(value_at);
        let assembled = if preferred.is_empty()
            && long_name.is_empty()
            && short_name.is_empty()
            && axis_values.iter().all(|value| !value.is_empty())
        {
            axis_values
                .into_iter()
                .chain([value_at(method_column)])
                .filter(|value| !value.is_empty())
                .collect::<Vec<_>>()
                .join(":")
        } else {
            String::new()
        };
        for value in [preferred, long_name, short_name, &assembled] {
            if value.is_empty() {
                continue;
            }
            let terms = translations.entry(code.to_owned()).or_default();
            if !terms
                .iter()
                .any(|term| term.language.as_deref() == Some(language) && term.value == value)
            {
                terms.push(Designation {
                    value: value.to_owned(),
                    language: Some(language.to_owned()),
                });
            }
        }
    }
    Ok(())
}
