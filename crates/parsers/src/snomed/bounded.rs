use std::{io, path::Path};

use redb::{Database, Durability, ReadableDatabase, ReadableTable, TableDefinition};
use terminoxide_core_model::Concept;

use super::semantics::SemanticRow;
use super::{
    ARGENTINA, ARGENTINA_MODULE, Description, FSN, GB, GB_REFSET, PREFERRED, SPANISH,
    SPANISH_REFSET, SYNONYM, SnomedError, SnomedRelease, US, US_REFSET, assemble_concept,
    description_rank, number, rows,
};

const CODES: TableDefinition<u64, bool> = TableDefinition::new("concepts");
const PREFERENCES: TableDefinition<u64, u8> = TableDefinition::new("preferences");
const TERMS: TableDefinition<(u64, u64, u64), &[u8]> = TableDefinition::new("terms");
const SEMANTICS: TableDefinition<(u8, u64, u64), &[u8]> = TableDefinition::new("semantics");
const LANGUAGES: [&str; 3] = ["en", "es", "es-AR"];
type OrderedSemanticRow = (u8, u64, Vec<u8>);

pub struct BoundedRelease {
    database: Database,
}

pub(super) fn scratch(error: impl std::error::Error + Send + Sync + 'static) -> SnomedError {
    SnomedError::Scratch(Box::new(error))
}

pub(super) fn scratch_db(path: &Path) -> Result<Database, SnomedError> {
    Database::builder()
        .set_cache_size(12 * 1024 * 1024)
        .create(path)
        .map_err(scratch)
}

impl BoundedRelease {
    /// Prepares a disk-backed join of the RF2 Snapshot tables in build scratch space.
    pub fn stage(release: &mut SnomedRelease, path: &Path) -> Result<Self, SnomedError> {
        let database = scratch_db(path)?;
        let mut build = database.begin_write().map_err(scratch)?;
        build.set_durability(Durability::None).map_err(scratch)?;
        {
            let mut codes = build.open_table(CODES).map_err(scratch)?;
            rows(
                release.input.read(&release.concept)?,
                ["id", "active"],
                |[id, flag], row| {
                    let id = number(id, "id", row)?;
                    let active = match flag {
                        "1" => true,
                        "0" => false,
                        _ => {
                            return Err(SnomedError::InvalidValue {
                                column: "active",
                                row,
                            });
                        }
                    };
                    if codes.insert(id, active).map_err(scratch)?.is_some() {
                        return Err(SnomedError::DuplicateConcept(id));
                    }
                    Ok(())
                },
            )?;
            let mut preferences = build.open_table(PREFERENCES).map_err(scratch)?;
            rows(
                release.input.read(&release.language)?,
                [
                    "active",
                    "moduleId",
                    "refsetId",
                    "referencedComponentId",
                    "acceptabilityId",
                ],
                |[flag, module, refset, id, acceptability], row| {
                    if flag != "1" || acceptability != PREFERRED {
                        return Ok(());
                    }
                    let bit = match refset {
                        SPANISH_REFSET if module == ARGENTINA_MODULE => ARGENTINA,
                        SPANISH_REFSET => SPANISH,
                        US_REFSET => US,
                        GB_REFSET => GB,
                        _ => return Ok(()),
                    };
                    let id = number(id, "referencedComponentId", row)?;
                    let previous = preferences
                        .get(id)
                        .map_err(scratch)?
                        .map_or(0, |v| v.value());
                    preferences.insert(id, previous | bit).map_err(scratch)?;
                    Ok(())
                },
            )?;
        }
        build.commit().map_err(scratch)?;

        let keys = database.begin_read().map_err(scratch)?;
        let codes = keys.open_table(CODES).map_err(scratch)?;
        let preferences = keys.open_table(PREFERENCES).map_err(scratch)?;
        let is_active = |code| {
            Ok(codes
                .get(code)
                .map_err(scratch)?
                .is_some_and(|active| active.value()))
        };
        let mut build = database.begin_write().map_err(scratch)?;
        build.set_durability(Durability::None).map_err(scratch)?;
        {
            let mut terms = build.open_table(TERMS).map_err(scratch)?;
            let mut value = Vec::new();
            rows(
                release.input.read(&release.description)?,
                [
                    "id",
                    "active",
                    "conceptId",
                    "languageCode",
                    "typeId",
                    "term",
                ],
                |[id, flag, code, language, kind, term], row| {
                    if flag != "1"
                        || !matches!(language, "en" | "es")
                        || !matches!(kind, SYNONYM | FSN)
                    {
                        return Ok(());
                    }
                    let code = number(code, "conceptId", row)?;
                    if !is_active(code)? {
                        return Ok(());
                    }
                    if term.trim().is_empty() {
                        return Err(SnomedError::InvalidValue {
                            column: "term",
                            row,
                        });
                    }
                    let id = number(id, "id", row)?;
                    let flags = preferences
                        .get(id)
                        .map_err(scratch)?
                        .map_or(0, |v| v.value());
                    let (language, rank) = description_rank(language, kind, flags);
                    let locale = LANGUAGES
                        .iter()
                        .position(|&entry| entry == language)
                        .unwrap();
                    value.clear();
                    value.extend_from_slice(&[locale as u8, rank]);
                    value.extend_from_slice(term.as_bytes());
                    terms
                        .insert((code, id, row), value.as_slice())
                        .map_err(scratch)?;
                    Ok(())
                },
            )?;
        }
        build.commit().map_err(scratch)?;

        let mut build = database.begin_write().map_err(scratch)?;
        build.set_durability(Durability::None).map_err(scratch)?;
        {
            let mut table = build.open_table(SEMANTICS).map_err(scratch)?;
            let mut ordinal = 0;
            let mut value = Vec::new();
            let mut emit = |record| {
                value.clear();
                let (kind, code) = serialize_record(record, &mut value).map_err(scratch)?;
                table
                    .insert((kind, code, ordinal), value.as_slice())
                    .map_err(scratch)?;
                ordinal += 1;
                Ok(())
            };
            for entry in codes.iter().map_err(scratch)? {
                let (code, active) = entry.map_err(scratch)?;
                if !active.value() {
                    emit(SemanticRow::Inactive(code.value()))?;
                }
            }
            release.read_semantics(is_active, emit)?;
        }
        build.commit().map_err(scratch)?;
        drop(preferences);
        drop(codes);
        drop(keys);
        Ok(Self { database })
    }

    pub fn concepts(
        &self,
    ) -> Result<impl Iterator<Item = Result<Concept, SnomedError>> + use<>, SnomedError> {
        let read = self.database.begin_read().map_err(scratch)?;
        let codes = read.open_table(CODES).map_err(scratch)?;
        let terms = read.open_table(TERMS).map_err(scratch)?;
        let codes = codes.range::<u64>(..).map_err(scratch)?;
        let mut rows = terms
            .range::<(u64, u64, u64)>(..)
            .map_err(scratch)?
            .peekable();
        Ok(codes.filter_map(move |entry| {
            let (code, active) = match entry {
                Ok(entry) => entry,
                Err(error) => return Some(Err(scratch(error))),
            };
            active.value().then(|| {
                let code = code.value();
                let mut descriptions = Vec::new();
                while let Some(next) = rows.peek() {
                    let (key, _) = next
                        .as_ref()
                        .map_err(|error| io::Error::other(error.to_string()))?;
                    if key.value().0 != code {
                        break;
                    }
                    let (key, value) = rows.next().unwrap().map_err(scratch)?;
                    let bytes = value.value();
                    descriptions.push(Description {
                        id: key.value().1,
                        language: LANGUAGES[bytes[0] as usize],
                        rank: bytes[1],
                        value: std::str::from_utf8(&bytes[2..]).map_err(scratch)?.into(),
                    });
                }
                assemble_concept(code, descriptions)
            })
        }))
    }

    /// Produces rows sorted by semantic table and concept ID for streaming sidecar generation.
    pub fn semantic_rows(
        &self,
    ) -> Result<impl Iterator<Item = Result<OrderedSemanticRow, SnomedError>> + use<>, SnomedError>
    {
        let read = self.database.begin_read().map_err(scratch)?;
        let table = read.open_table(SEMANTICS).map_err(scratch)?;
        Ok(table
            .range::<(u8, u64, u64)>(..)
            .map_err(scratch)?
            .map(|entry| {
                let (key, value) = entry.map_err(scratch)?;
                let (table, code, _) = key.value();
                Ok((table, code, value.value().to_vec()))
            }))
    }
}

fn serialize_record(row: SemanticRow, out: &mut Vec<u8>) -> serde_json::Result<(u8, u64)> {
    use terminoxide_core_model::snomed::SemanticTable as Table;
    let (table, code) = match row {
        SemanticRow::Inactive(code) => (Table::Inactive, code),
        SemanticRow::Relationship(code, row) => {
            serde_json::to_writer(&mut *out, &row)?;
            (Table::Relationship, code)
        }
        SemanticRow::Concrete(code, row) => {
            serde_json::to_writer(&mut *out, &row)?;
            (Table::Concrete, code)
        }
        SemanticRow::Membership(code, row) => {
            serde_json::to_writer(&mut *out, &row)?;
            (Table::Membership, code)
        }
        SemanticRow::Association(code, row) => {
            serde_json::to_writer(&mut *out, &row)?;
            (Table::Association, code)
        }
        SemanticRow::Map(code, row) => {
            serde_json::to_writer(&mut *out, &row)?;
            (Table::Map, code)
        }
    };
    if matches!(table, Table::Inactive) {
        out.extend_from_slice(b"null");
    }
    Ok((table as u8, code))
}
