//! Memory-mapped semantic data keyed by SCTID and published with the text index.

use std::{
    fs::File,
    io::{self, BufWriter, Seek, Write},
    path::Path,
};

use serde::{Serialize, de::DeserializeOwned};
use tantivy::directory::{Directory, OwnedBytes};
use terminoxide_core_model::snomed::{
    Association, ConcreteRelationship, IS_A, MapRule, Relationship, Snapshot,
};

use crate::IndexError;

const MAGIC: &[u8; 8] = b"TXRF2\0\0\x01";
const HEADER_BYTES: usize = 16;
const ENTRY_BYTES: usize = 16;
const FILES: [&str; 6] = [
    "rf2-inactive.bin",
    "rf2-relationships.bin",
    "rf2-concrete.bin",
    "rf2-memberships.bin",
    "rf2-associations.bin",
    "rf2-icd10-map.bin",
];

pub(crate) struct SemanticIndex {
    inactive: Table,
    relationships: Table,
    concrete: Table,
    memberships: Table,
    associations: Table,
    icd10_map: Table,
}

impl SemanticIndex {
    pub(crate) fn build(path: &Path, snapshot: Snapshot) -> Result<(), IndexError> {
        Table::write(
            path,
            FILES[0],
            snapshot
                .inactive
                .into_iter()
                .map(|code| (code, ()))
                .collect(),
        )?;
        Table::write(path, FILES[1], snapshot.relationships)?;
        Table::write(path, FILES[2], snapshot.concrete)?;
        Table::write(path, FILES[3], snapshot.memberships)?;
        Table::write(path, FILES[4], snapshot.associations)?;
        Table::write(path, FILES[5], snapshot.icd10_map)?;
        Ok(())
    }

    pub(crate) fn build_ordered(
        path: &Path,
        rows: impl IntoIterator<Item = io::Result<(u8, u64, Vec<u8>)>>,
    ) -> Result<(), IndexError> {
        let mut rows = rows.into_iter();
        let mut next = rows.next().transpose()?;
        for (kind, name) in FILES.into_iter().enumerate() {
            let mut file = BufWriter::with_capacity(256 * 1024, File::create(path.join(name))?);
            file.write_all(MAGIC)?;
            file.write_all(&0_u64.to_le_bytes())?;
            let mut offset = HEADER_BYTES as u64;
            let mut directory = Vec::new();
            let mut last = None;
            while next
                .as_ref()
                .is_some_and(|(table, _, _)| usize::from(*table) == kind)
            {
                let (_, code, payload) = next.take().unwrap();
                if last.is_some_and(|previous| previous > code) {
                    return Err(IndexError::InvalidSemanticIndex);
                }
                if last != Some(code) {
                    if let Some(previous) = last {
                        file.write_all(b"]")?;
                        offset += 1;
                        directory.push((previous, offset));
                    }
                    file.write_all(b"[")?;
                    last = Some(code);
                } else {
                    file.write_all(b",")?;
                }
                file.write_all(&payload)?;
                offset += 1 + payload.len() as u64;
                next = rows.next().transpose()?;
            }
            if let Some(code) = last {
                file.write_all(b"]")?;
                offset += 1;
                directory.push((code, offset));
            }
            for (code, end) in directory {
                file.write_all(&code.to_le_bytes())?;
                file.write_all(&end.to_le_bytes())?;
            }
            file.seek(std::io::SeekFrom::Start(MAGIC.len() as u64))?;
            file.write_all(&offset.to_le_bytes())?;
            file.flush()?;
        }
        if next.is_some() {
            return Err(IndexError::InvalidSemanticIndex);
        }
        Ok(())
    }

    pub(crate) fn open(directory: &dyn Directory) -> Result<Self, IndexError> {
        Ok(Self {
            inactive: Table::open(directory, FILES[0])?,
            relationships: Table::open(directory, FILES[1])?,
            concrete: Table::open(directory, FILES[2])?,
            memberships: Table::open(directory, FILES[3])?,
            associations: Table::open(directory, FILES[4])?,
            icd10_map: Table::open(directory, FILES[5])?,
        })
    }

    pub(crate) fn copy(&self, path: &Path) -> Result<(), IndexError> {
        let tables = [
            &self.inactive,
            &self.relationships,
            &self.concrete,
            &self.memberships,
            &self.associations,
            &self.icd10_map,
        ];
        for (name, table) in FILES.into_iter().zip(tables) {
            let mut file = File::create(path.join(name))?;
            file.write_all(&table.bytes)?;
            file.sync_all()?;
        }
        Ok(())
    }

    pub(crate) fn inactive(&self, code: u64) -> Result<bool, IndexError> {
        Ok(self.inactive.get(code)?.is_some())
    }

    pub(crate) fn relationships(&self, code: u64) -> Result<Vec<Relationship>, IndexError> {
        self.relationships.read(code)
    }

    pub(crate) fn subtype_edges(&self) -> Result<Vec<(u64, u64)>, IndexError> {
        let table = &self.relationships;
        let mut edges = Vec::new();
        let entries = table.entries();
        for (position, entry) in entries.iter().enumerate() {
            let source = entry_key(entry);
            let rows: Vec<Relationship> =
                serde_json::from_slice(table.payload(entries, position)?)?;
            edges.extend(
                rows.into_iter()
                    .filter_map(|row| (row.kind == IS_A).then_some((row.target, source))),
            );
        }
        Ok(edges)
    }

    pub(crate) fn concrete(&self, code: u64) -> Result<Vec<ConcreteRelationship>, IndexError> {
        self.concrete.read(code)
    }

    pub(crate) fn memberships(&self, code: u64) -> Result<Vec<u64>, IndexError> {
        self.memberships.read(code)
    }

    pub(crate) fn associations(&self, code: u64) -> Result<Vec<Association>, IndexError> {
        self.associations.read(code)
    }

    pub(crate) fn icd10_map(&self, code: u64) -> Result<Vec<MapRule>, IndexError> {
        self.icd10_map.read(code)
    }
}

/// Header followed by grouped JSON records and a sorted trailing directory.
/// Each directory entry stores an SCTID and the exclusive end of its records.
struct Table {
    bytes: OwnedBytes,
    directory: usize,
}

impl Table {
    fn write<T: Serialize>(
        path: &Path,
        name: &str,
        mut rows: Vec<(u64, T)>,
    ) -> Result<(), IndexError> {
        rows.sort_by_key(|(code, _)| *code);
        let mut file = BufWriter::new(File::create(path.join(name))?);
        file.write_all(MAGIC)?;
        file.write_all(&0_u64.to_le_bytes())?;
        let mut directory = Vec::new();
        let mut offset = HEADER_BYTES as u64;
        let mut payload = Vec::new();
        for group in rows.chunk_by(|left, right| left.0 == right.0) {
            payload.clear();
            payload.push(b'[');
            for (position, (_, value)) in group.iter().enumerate() {
                if position != 0 {
                    payload.push(b',');
                }
                serde_json::to_writer(&mut payload, value)?;
            }
            payload.push(b']');
            file.write_all(&payload)?;
            offset += payload.len() as u64;
            directory.push((group[0].0, offset));
        }
        for (code, end) in directory {
            file.write_all(&code.to_le_bytes())?;
            file.write_all(&end.to_le_bytes())?;
        }
        file.seek(std::io::SeekFrom::Start(MAGIC.len() as u64))?;
        file.write_all(&offset.to_le_bytes())?;
        file.flush()?;
        file.get_ref().sync_all()?;
        Ok(())
    }

    fn open(directory: &dyn Directory, name: &'static str) -> Result<Self, IndexError> {
        let bytes = directory
            .open_read(Path::new(name))
            .map_err(tantivy::TantivyError::from)?
            .read_bytes()?;
        if bytes.get(..MAGIC.len()) != Some(MAGIC) {
            return Err(IndexError::InvalidSemanticIndex);
        }
        let Some(offset) = integer(&bytes, MAGIC.len())
            .and_then(|offset| usize::try_from(offset).ok())
            .filter(|offset| (HEADER_BYTES..=bytes.len()).contains(offset))
        else {
            return Err(IndexError::InvalidSemanticIndex);
        };
        if (bytes.len() - offset) % ENTRY_BYTES != 0 {
            return Err(IndexError::InvalidSemanticIndex);
        }
        Ok(Self {
            bytes,
            directory: offset,
        })
    }

    fn read<T: DeserializeOwned>(&self, code: u64) -> Result<Vec<T>, IndexError> {
        self.get(code)?
            .map(|payload| serde_json::from_slice(payload).map_err(IndexError::from))
            .transpose()
            .map(Option::unwrap_or_default)
    }

    fn get(&self, code: u64) -> Result<Option<&[u8]>, IndexError> {
        let entries = self.entries();
        let Ok(position) = entries.binary_search_by_key(&code, entry_key) else {
            return Ok(None);
        };
        Ok(Some(self.payload(entries, position)?))
    }

    fn entries(&self) -> &[[u8; ENTRY_BYTES]] {
        self.bytes[self.directory..].as_chunks::<ENTRY_BYTES>().0
    }

    fn payload(&self, entries: &[[u8; ENTRY_BYTES]], position: usize) -> Result<&[u8], IndexError> {
        let offset = |entry: &[u8]| {
            integer(entry, 8)
                .and_then(|value| usize::try_from(value).ok())
                .ok_or(IndexError::InvalidSemanticIndex)
        };
        let start = match position {
            0 => HEADER_BYTES,
            position => offset(&entries[position - 1])?,
        };
        let end = offset(&entries[position])?;
        if start < HEADER_BYTES || end > self.directory || start >= end {
            return Err(IndexError::InvalidSemanticIndex);
        }
        Ok(&self.bytes[start..end])
    }
}

fn entry_key(entry: &[u8; ENTRY_BYTES]) -> u64 {
    u64::from_le_bytes(entry[..8].try_into().unwrap())
}

fn integer(bytes: &[u8], offset: usize) -> Option<u64> {
    Some(u64::from_le_bytes(
        bytes.get(offset..offset + 8)?.try_into().ok()?,
    ))
}
