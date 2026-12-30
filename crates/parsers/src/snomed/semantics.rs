use std::collections::HashSet;

use terminoxide_core_model::snomed::{
    Association, ConcreteRelationship, ICD10_MAP_REFSET, MapRule, Relationship, Snapshot,
};

use super::{SnomedError, SnomedRelease, Table, number, release_date, rows};

pub(super) enum SemanticRow {
    Inactive(u64),
    Relationship(u64, Relationship),
    Concrete(u64, ConcreteRelationship),
    Membership(u64, u64),
    Association(u64, Association),
    Map(u64, MapRule),
}

const INFERRED: &str = "900000000000011006";
pub(super) const RELATIONSHIPS: Table = Table("Terminology", "sct2_Relationship_Snapshot_");
pub(super) const CONCRETE: Table =
    Table("Terminology", "sct2_RelationshipConcreteValues_Snapshot_");
pub(super) const MEMBERSHIPS: Table = Table("Refset/Content", "der2_Refset_SimpleSnapshot_");
pub(super) const ASSOCIATIONS: Table = Table("Refset/Content", "der2_cRefset_AssociationSnapshot_");
pub(super) const MAP: Table = Table("Refset/Map", "der2_iisssccRefset_ExtendedMapSnapshot_");

impl SnomedRelease {
    /// Reads the semantic tables of the same complete RF2 Snapshot used for terms.
    pub fn semantics(&mut self) -> Result<Snapshot, SnomedError> {
        let mut snapshot = Snapshot {
            version: self.version.clone(),
            ..Snapshot::default()
        };
        let mut active_codes = HashSet::new();
        rows(
            self.input.read(&self.concept)?,
            ["id", "active"],
            |[id, active], row| {
                let id = number(id, "id", row)?;
                match active {
                    "0" => snapshot.inactive.push(id),
                    "1" => {
                        if !active_codes.insert(id) {
                            return Err(SnomedError::DuplicateConcept(id));
                        }
                    }
                    _ => return Err(invalid("active", row)),
                }
                Ok(())
            },
        )?;
        self.read_semantics(
            |code| Ok(active_codes.contains(&code)),
            |row| {
                match row {
                    SemanticRow::Inactive(code) => snapshot.inactive.push(code),
                    SemanticRow::Relationship(code, row) => {
                        snapshot.relationships.push((code, row))
                    }
                    SemanticRow::Concrete(code, row) => snapshot.concrete.push((code, row)),
                    SemanticRow::Membership(code, row) => snapshot.memberships.push((code, row)),
                    SemanticRow::Association(code, row) => snapshot.associations.push((code, row)),
                    SemanticRow::Map(code, row) => snapshot.icd10_map.push((code, row)),
                }
                Ok(())
            },
        )?;
        Ok(snapshot)
    }

    pub(super) fn read_semantics(
        &mut self,
        mut is_active: impl FnMut(u64) -> Result<bool, SnomedError>,
        mut emit: impl FnMut(SemanticRow) -> Result<(), SnomedError>,
    ) -> Result<(), SnomedError> {
        let relationships = self.input.find(RELATIONSHIPS)?;
        let concrete = self.input.find(CONCRETE)?;
        let memberships = self.input.find(MEMBERSHIPS)?;
        let associations = self.input.find(ASSOCIATIONS)?;
        let map = self.input.find(MAP)?;
        let effective_date = release_date(&self.concept.name)?;
        for entry in [&relationships, &concrete, &memberships, &associations, &map] {
            if release_date(&entry.name)? != effective_date {
                return Err(SnomedError::ReleaseDate(entry.name.clone()));
            }
        }

        rows(
            self.input.read(&relationships)?,
            [
                "active",
                "sourceId",
                "destinationId",
                "relationshipGroup",
                "typeId",
                "characteristicTypeId",
            ],
            |[active, source, target, group, kind, characteristic], row| {
                if active == "1" && characteristic == INFERRED {
                    let source = number(source, "sourceId", row)?;
                    let target = number(target, "destinationId", row)?;
                    if is_active(source)? && is_active(target)? {
                        emit(SemanticRow::Relationship(
                            source,
                            Relationship {
                                group: small_number(group, "relationshipGroup", row)?,
                                kind: number(kind, "typeId", row)?,
                                target,
                            },
                        ))?;
                    }
                }
                Ok(())
            },
        )?;
        rows(
            self.input.read(&concrete)?,
            [
                "active",
                "sourceId",
                "value",
                "relationshipGroup",
                "typeId",
                "characteristicTypeId",
            ],
            |[active, source, value, group, kind, characteristic], row| {
                if active == "1" && characteristic == INFERRED {
                    let source = number(source, "sourceId", row)?;
                    if is_active(source)? {
                        emit(SemanticRow::Concrete(
                            source,
                            ConcreteRelationship {
                                group: small_number(group, "relationshipGroup", row)?,
                                kind: number(kind, "typeId", row)?,
                                value: value.to_owned(),
                            },
                        ))?;
                    }
                }
                Ok(())
            },
        )?;
        rows(
            self.input.read(&memberships)?,
            ["active", "refsetId", "referencedComponentId"],
            |[active, refset, component], row| {
                if active == "1" {
                    let component = number(component, "referencedComponentId", row)?;
                    if is_active(component)? {
                        emit(SemanticRow::Membership(
                            component,
                            number(refset, "refsetId", row)?,
                        ))?;
                    }
                }
                Ok(())
            },
        )?;
        rows(
            self.input.read(&associations)?,
            [
                "active",
                "refsetId",
                "referencedComponentId",
                "targetComponentId",
            ],
            |[active, refset, source, target], row| {
                if active == "1" {
                    emit(SemanticRow::Association(
                        number(source, "referencedComponentId", row)?,
                        Association {
                            refset: number(refset, "refsetId", row)?,
                            target: number(target, "targetComponentId", row)?,
                        },
                    ))?;
                }
                Ok(())
            },
        )?;
        rows(
            self.input.read(&map)?,
            [
                "id",
                "effectiveTime",
                "active",
                "refsetId",
                "referencedComponentId",
                "mapGroup",
                "mapPriority",
                "mapRule",
                "mapAdvice",
                "mapTarget",
                "correlationId",
                "mapCategoryId",
            ],
            |[
                id,
                date,
                active,
                refset,
                source,
                group,
                priority,
                rule,
                advice,
                target,
                correlation,
                category,
            ],
             row| {
                if active == "1" && number(refset, "refsetId", row)? == ICD10_MAP_REFSET {
                    let source = number(source, "referencedComponentId", row)?;
                    let group = small_number(group, "mapGroup", row)?;
                    let priority = small_number(priority, "mapPriority", row)?;
                    if group == 0 || priority == 0 || id.is_empty() {
                        return Err(invalid("map member", row));
                    }
                    if date.len() != 8
                        || !date.bytes().all(|byte| byte.is_ascii_digit())
                        || date > effective_date
                    {
                        return Err(invalid("effectiveTime", row));
                    }
                    if is_active(source)? {
                        emit(SemanticRow::Map(
                            source,
                            MapRule {
                                member_id: id.to_owned(),
                                effective_time: date.to_owned(),
                                group,
                                priority,
                                rule: rule.to_owned(),
                                advice: advice.to_owned(),
                                target: target.to_owned(),
                                correlation_id: number(correlation, "correlationId", row)?,
                                category_id: number(category, "mapCategoryId", row)?,
                            },
                        ))?;
                    }
                }
                Ok(())
            },
        )?;

        Ok(())
    }
}

fn small_number(value: &str, column: &'static str, row: u64) -> Result<u32, SnomedError> {
    value.parse().map_err(|_| invalid(column, row))
}

fn invalid(column: &'static str, row: u64) -> SnomedError {
    SnomedError::InvalidValue { column, row }
}
