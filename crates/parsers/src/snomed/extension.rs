use std::{
    fs::{self, File},
    io::{self, BufRead, BufReader, BufWriter, Write},
    path::Path,
};

use redb::{Durability, ReadableTable, TableDefinition};
use zip::ZipArchive;

use super::{
    CONCEPT, DESCRIPTION, Input, LANGUAGE, SnomedError, SnomedRelease,
    bounded::{scratch, scratch_db},
    release_date,
    semantics::{ASSOCIATIONS, CONCRETE, MAP, MEMBERSHIPS, RELATIONSHIPS},
};

const COMPONENTS: TableDefinition<&[u8], &[u8]> = TableDefinition::new("components");
const INTERNATIONAL: &[u8] = b"900000000000207008";
const ONTOLOGY: &[u8] = b"11010000107";
const BUFFER: usize = 256 * 1024;

impl SnomedRelease {
    /// Composes a private RF2 Snapshot, preserving the base row where an International
    /// component also appears in LOINC Ontology. Original packages are read-only.
    pub fn with_loinc_ontology(
        mut self,
        extension: &Path,
        scratch_path: &Path,
    ) -> Result<Self, SnomedError> {
        let mut extension = Input::Zip(ZipArchive::new(File::open(extension)?)?);
        let output = scratch_path.join("rf2");
        let keys = scratch_path.join("extension.redb");
        for table in [
            CONCEPT,
            DESCRIPTION,
            LANGUAGE,
            RELATIONSHIPS,
            CONCRETE,
            ASSOCIATIONS,
            MEMBERSHIPS,
            MAP,
        ] {
            let base_entry = self.input.find(table)?;
            let extension_entry = match extension.find(table) {
                Ok(entry) => Some(entry),
                Err(SnomedError::MissingTable(_))
                    if !matches!(
                        table.1,
                        "sct2_Concept_Snapshot"
                            | "sct2_Description_Snapshot"
                            | "der2_cRefset_LanguageSnapshot"
                    ) =>
                {
                    None
                }
                Err(error) => return Err(error),
            };
            let dir = output.join("Snapshot").join(table.0);
            fs::create_dir_all(&dir)?;
            let date = release_date(&base_entry.name)?;
            let name = format!("{}_Edition_{date}.txt", table.1.trim_end_matches('_'));
            let mut out = BufWriter::with_capacity(BUFFER, File::create(dir.join(name))?);
            let mut base = BufReader::with_capacity(BUFFER, self.input.read(&base_entry)?);
            if let Some(entry) = extension_entry {
                let mut overlay = BufReader::with_capacity(BUFFER, extension.read(&entry)?);
                combine(
                    &mut base,
                    &mut overlay,
                    &mut out,
                    &keys,
                    table.1 == CONCEPT.1,
                )?;
                fs::remove_file(&keys)?;
            } else {
                io::copy(&mut base, &mut out)?;
            }
            out.flush()?;
        }
        let mut combined = Self::open(&output)?;
        combined.file_name = self.file_name;
        Ok(combined)
    }
}

fn combine(
    base: &mut impl BufRead,
    extension: &mut impl BufRead,
    out: &mut impl Write,
    keys: &Path,
    concepts: bool,
) -> Result<(), SnomedError> {
    let mut line = Vec::new();
    let mut header = Vec::new();
    base.read_until(b'\n', &mut header)?;
    extension.read_until(b'\n', &mut line)?;
    if header.is_empty() || trim_eol(&header) != trim_eol(&line) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "RF2 headers differ").into());
    }
    out.write_all(&header)?;
    let keys = scratch_db(keys)?;
    let mut transaction = keys.begin_write().map_err(scratch)?;
    transaction
        .set_durability(Durability::None)
        .map_err(scratch)?;
    {
        let mut remaining = transaction.open_table(COMPONENTS).map_err(scratch)?;
        let mut ontology_concept = false;
        while read_row(extension, &mut line)? {
            let record = trim_eol(&line);
            let (id, module) = identity(record)?;
            ontology_concept |= module == ONTOLOGY;
            if remaining.insert(id, record).map_err(scratch)?.is_some() {
                return Err(SnomedError::ExtensionConflict(
                    String::from_utf8_lossy(id).into_owned(),
                ));
            }
        }
        if concepts && !ontology_concept {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "RF2 ZIP has no LOINC Ontology concept module",
            )
            .into());
        }
        while read_row(base, &mut line)? {
            let record = trim_eol(&line);
            let (id, module) = identity(record)?;
            if let Some(other) = remaining.remove(id).map_err(scratch)? {
                let other = other.value();
                if record != other && (module != INTERNATIONAL || identity(other)?.1 != ONTOLOGY) {
                    return Err(SnomedError::ExtensionConflict(
                        String::from_utf8_lossy(id).into_owned(),
                    ));
                }
            }
            out.write_all(record)?;
            out.write_all(b"\n")?;
        }
        for row in remaining.iter().map_err(scratch)? {
            let (_, row) = row.map_err(scratch)?;
            out.write_all(row.value())?;
            out.write_all(b"\n")?;
        }
    }
    transaction.abort().map_err(scratch)?;
    Ok(())
}

fn read_row(input: &mut impl BufRead, line: &mut Vec<u8>) -> io::Result<bool> {
    line.clear();
    Ok(input.read_until(b'\n', line)? != 0)
}

fn trim_eol(line: &[u8]) -> &[u8] {
    let line = line.strip_suffix(b"\n").unwrap_or(line);
    line.strip_suffix(b"\r").unwrap_or(line)
}

fn identity(line: &[u8]) -> io::Result<(&[u8], &[u8])> {
    let mut fields = line.split(|&byte| byte == b'\t');
    let id = fields.next().filter(|id| !id.is_empty());
    let module = fields.nth(2).filter(|module| !module.is_empty());
    id.zip(module)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "incomplete RF2 component"))
}
