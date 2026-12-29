use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde::{Deserialize, Serialize};
use terminoxide_core_model::{
    CodeSystem,
    snomed::{
        ARGENTINE_MEDICINE_REFSET, Association, ConcreteRelationship, ICD10_MAP_REFSET, MapRule,
        Relationship,
    },
};

use super::{QueryConcept, QueryError, localize, preferred_languages};
use crate::{TerminologyEngine, snomed::SemanticIndex};

#[derive(Debug, Deserialize)]
pub struct SnomedRequest {
    pub code: String,
    pub version: Option<String>,
    pub language: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct SnomedStatus {
    pub code: String,
    pub version: String,
    pub active: bool,
    pub concept: Option<QueryConcept>,
    pub associations: Vec<Association>,
}

#[derive(Debug, Serialize)]
pub struct Classification {
    pub status: ClassificationStatus,
    pub source_version: String,
    pub target_version: String,
    pub refset: String,
    pub concepts: Vec<QueryConcept>,
    pub rules: Vec<MapRule>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ClassificationStatus {
    Mapped,
    Unmapped,
    RequiresReview,
}

pub fn snomed_status(
    engine: &TerminologyEngine,
    request: SnomedRequest,
) -> Result<SnomedStatus, QueryError> {
    let (semantic, version, code, languages) = snomed_context(engine, &request)?;
    let concept = engine.lookup(CodeSystem::SnomedCt, &request.code)?;
    let active = concept.is_some();
    if !active && !semantic.inactive(code)? {
        return Err(QueryError::NotFound);
    }
    Ok(SnomedStatus {
        code: request.code,
        version: version.to_owned(),
        active,
        concept: concept.map(|concept| localize(concept, languages)),
        associations: semantic.associations(code)?,
    })
}

pub fn classify_icd10(
    engine: &TerminologyEngine,
    request: SnomedRequest,
) -> Result<Classification, QueryError> {
    let (semantic, version, code, languages) = snomed_context(engine, &request)?;
    let target_version = engine
        .manifest()
        .release_version(CodeSystem::Icd10)
        .ok_or(QueryError::CapabilityUnavailable)?;
    if engine
        .lookup(CodeSystem::SnomedCt, &request.code)?
        .is_none()
    {
        return Err(QueryError::NotFound);
    }
    let mut rules = semantic.icd10_map(code)?;
    rules.sort_unstable_by(|a, b| {
        (a.group, a.priority, &a.member_id).cmp(&(b.group, b.priority, &b.member_id))
    });
    let mut concepts = Vec::new();
    let mut status = ClassificationStatus::Unmapped;
    for group in rules.chunk_by(|a, b| a.group == b.group) {
        let first = &group[0];
        let distinct_priorities = group
            .windows(2)
            .all(|pair| pair[0].priority != pair[1].priority);
        let target = if distinct_priorities && unconditional(first) {
            engine.lookup(CodeSystem::Icd10, &first.target)?
        } else {
            None
        };
        let Some(target) = target else {
            status = ClassificationStatus::RequiresReview;
            concepts.clear();
            break;
        };
        status = ClassificationStatus::Mapped;
        concepts.push(localize(target, languages));
    }
    Ok(Classification {
        status,
        source_version: version.to_owned(),
        target_version: target_version.to_owned(),
        refset: ICD10_MAP_REFSET.to_string(),
        concepts,
        rules,
    })
}

fn unconditional(rule: &MapRule) -> bool {
    if rule.priority != 1
        || rule.rule != "TRUE"
        || rule.category_id != 447637006
        || !valid_icd10_code(&rule.target)
    {
        return false;
    }
    let mut clauses = rule
        .advice
        .split('|')
        .map(str::trim)
        .filter(|clause| !clause.is_empty());
    clauses
        .next()
        .and_then(|clause| clause.strip_prefix("ALWAYS "))
        == Some(rule.target.as_str())
        && clauses.all(|clause| {
            matches!(
                clause,
                "MAPPED FOLLOWING WHO GUIDANCE"
                    | "MAPPED FOLLOWING SNOMED GUIDANCE"
                    | "MAP SOURCE CONCEPT IS PROPERLY CLASSIFIED"
            )
        })
}

fn valid_icd10_code(code: &str) -> bool {
    matches!(
        code.as_bytes(),
        [b'A'..=b'Z', b'0'..=b'9', b'0'..=b'9']
            | [b'A'..=b'Z', b'0'..=b'9', b'0'..=b'9', b'.', b'0'..=b'9']
            | [
                b'A'..=b'Z',
                b'0'..=b'9',
                b'0'..=b'9',
                b'.',
                b'0'..=b'9',
                b'0'..=b'9'
            ]
    )
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CodedTerm {
    pub code: String,
    pub display: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Quantity {
    /// Canonical decimal text. Consumers can parse it without binary rounding.
    pub value: String,
    pub unit: CodedTerm,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct QuantityDetails {
    pub value: Option<String>,
    pub unit: Option<CodedTerm>,
}

impl QuantityDetails {
    fn complete_positive(&self) -> Option<Quantity> {
        let value = self.value.as_ref()?;
        if value == "0" || value.starts_with('-') {
            return None;
        }
        Some(Quantity {
            value: value.clone(),
            unit: self.unit.clone()?,
        })
    }

    fn has_data(&self) -> bool {
        self.value.is_some() || self.unit.is_some()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Strength {
    pub numerator: Quantity,
    pub denominator: Quantity,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Ingredient {
    pub ingredient: CodedTerm,
    pub strength: Option<Strength>,
    pub numerator_details: Option<QuantityDetails>,
    pub denominator_details: Option<QuantityDetails>,
}

#[derive(Debug, Serialize)]
pub struct MedicineComponent {
    pub product: CodedTerm,
    pub relationship_group: u32,
    pub package_details: QuantityDetails,
    pub unit_size_details: QuantityDetails,
    pub pharmaceutical_form: Option<CodedTerm>,
    pub ingredients: Vec<Ingredient>,
}

#[derive(Debug, Serialize)]
pub struct MedicineDetails {
    pub concept: QueryConcept,
    pub version: String,
    pub brand: Option<CodedTerm>,
    pub supplier: Option<CodedTerm>,
    pub pharmaceutical_form: Option<CodedTerm>,
    pub package: Option<Quantity>,
    pub unit_size: Option<Quantity>,
    pub package_details: QuantityDetails,
    pub unit_size_details: QuantityDetails,
    pub generic_name: Option<String>,
    pub strength: Option<String>,
    pub presentation: Option<String>,
    pub ingredients: Vec<Ingredient>,
    pub missing_fields: Vec<&'static str>,
    pub components: Vec<MedicineComponent>,
}

const CONTAINS: u64 = 774160008;
const BRAND: u64 = 774158006;
const SUPPLIER: u64 = 774159003;
const FORM: u64 = 411116001;
const PACK_SIZE: u64 = 1142142004;
const PACK_UNIT: u64 = 774163005;
const UNIT_SIZE: u64 = 1148793005;
const UNIT_SIZE_UNIT: u64 = 320091000221107;
const INGREDIENT_COUNT: u64 = 1142139005;
const BASIS_OF_STRENGTH: u64 = 732943007;
const PRECISE_INGREDIENT: u64 = 762949000;
const PRESENTATION_NUMERATOR: (u64, u64) = (1142135004, 732945000);
const PRESENTATION_DENOMINATOR: (u64, u64) = (1142136003, 732947008);
const CONCENTRATION_NUMERATOR: (u64, u64) = (1142138002, 733725009);
const CONCENTRATION_DENOMINATOR: (u64, u64) = (1142137007, 733722007);

pub fn medicine_details(
    engine: &TerminologyEngine,
    request: SnomedRequest,
) -> Result<MedicineDetails, QueryError> {
    let (semantic, version, code, languages) = snomed_context(engine, &request)?;
    if !semantic
        .memberships(code)?
        .contains(&ARGENTINE_MEDICINE_REFSET)
    {
        return Err(QueryError::NotFound);
    }
    let concept = engine
        .lookup(CodeSystem::SnomedCt, &request.code)?
        .ok_or(QueryError::NotFound)?;
    let pack = semantic.relationships(code)?;
    let pack_values = semantic.concrete(code)?;
    let contains = one_relationship(&pack, CONTAINS, None);
    let (drug, drug_values) = match contains {
        Some(contains) => (
            semantic.relationships(contains.target)?,
            semantic.concrete(contains.target)?,
        ),
        None => (Vec::new(), Vec::new()),
    };
    let mut terms = Terms {
        engine,
        languages,
        cache: HashMap::new(),
    };
    let brand = terms
        .resolve(one_relationship(&pack, BRAND, None))?
        .or(terms.resolve(one_relationship(&drug, BRAND, None))?);
    let supplier = terms
        .resolve(one_relationship(&pack, SUPPLIER, None))?
        .or(terms.resolve(one_relationship(&drug, SUPPLIER, None))?);
    let form = terms.resolve(one_relationship(&drug, FORM, None))?;
    let package_details = match contains {
        Some(contains) => terms.quantity(
            &pack,
            &pack_values,
            (PACK_SIZE, PACK_UNIT),
            Some(contains.group),
        )?,
        None => QuantityDetails::default(),
    };
    let unit_size_details =
        terms.quantity(&drug, &drug_values, (UNIT_SIZE, UNIT_SIZE_UNIT), None)?;
    let package = package_details.complete_positive();
    let unit_size = unit_size_details.complete_positive();
    let ingredients = ingredients(&mut terms, &drug, &drug_values)?;
    let expected = one_decimal(&drug_values, INGREDIENT_COUNT, None);
    let complete = !ingredients.is_empty()
        && expected
            .as_ref()
            .is_none_or(|value| *value == ingredients.len().to_string());
    let generic_name = complete.then(|| {
        ingredients
            .iter()
            .map(|item| item.ingredient.display.as_str())
            .collect::<Vec<_>>()
            .join(" + ")
    });
    let strength = if complete {
        ingredients
            .iter()
            .map(|item| {
                item.strength.as_ref().map(|strength| {
                    format!(
                        "{} {} / {} {}",
                        strength.numerator.value,
                        strength.numerator.unit.display,
                        strength.denominator.value,
                        strength.denominator.unit.display
                    )
                })
            })
            .collect::<Option<Vec<_>>>()
            .map(|strengths| strengths.join(" + "))
    } else {
        None
    };
    let presentation = package.as_ref().map(|package| {
        let mut label = format!("{} × {}", package.value, package.unit.display);
        if let Some(unit_size) = &unit_size {
            label.push_str(&format!(
                " de {} {}",
                unit_size.value, unit_size.unit.display
            ));
        }
        label
    });
    let missing_fields = [
        ("genericName", generic_name.is_none()),
        ("pharmaceuticalForm", form.is_none()),
        ("strength", strength.is_none()),
        ("presentation", presentation.is_none()),
        ("brandName", brand.is_none()),
    ]
    .into_iter()
    .filter_map(|(name, missing)| missing.then_some(name))
    .collect();
    let components = if contains.is_none() {
        pack_components(&mut terms, semantic, &pack, &pack_values)?
    } else {
        Vec::new()
    };
    Ok(MedicineDetails {
        concept: localize(concept, languages),
        version: version.to_owned(),
        brand,
        supplier,
        pharmaceutical_form: form,
        package,
        unit_size,
        package_details,
        unit_size_details,
        generic_name,
        strength,
        presentation,
        ingredients,
        missing_fields,
        components,
    })
}

fn pack_components(
    terms: &mut Terms<'_>,
    semantic: &SemanticIndex,
    pack: &[Relationship],
    pack_values: &[ConcreteRelationship],
) -> Result<Vec<MedicineComponent>, QueryError> {
    let children: BTreeMap<u32, BTreeSet<u64>> = pack
        .iter()
        .filter(|item| item.kind == CONTAINS)
        .fold(BTreeMap::new(), |mut groups, item| {
            groups.entry(item.group).or_default().insert(item.target);
            groups
        });
    let mut components = Vec::new();
    for (group, targets) in children {
        let package_details = if one_relationship(pack, CONTAINS, Some(group)).is_some() {
            terms.quantity(pack, pack_values, (PACK_SIZE, PACK_UNIT), Some(group))?
        } else {
            QuantityDetails::default()
        };
        for target in targets {
            let Some(product) = terms.find_term(target)? else {
                continue;
            };
            let relationships = semantic.relationships(target)?;
            let values = semantic.concrete(target)?;
            components.push(MedicineComponent {
                product,
                relationship_group: group,
                package_details: package_details.clone(),
                unit_size_details: terms.quantity(
                    &relationships,
                    &values,
                    (UNIT_SIZE, UNIT_SIZE_UNIT),
                    None,
                )?,
                pharmaceutical_form: terms.resolve(one_relationship(&relationships, FORM, None))?,
                ingredients: ingredients(terms, &relationships, &values)?,
            });
        }
    }
    Ok(components)
}

fn ingredients(
    terms: &mut Terms<'_>,
    relationships: &[Relationship],
    values: &[ConcreteRelationship],
) -> Result<Vec<Ingredient>, QueryError> {
    let groups: BTreeSet<_> = relationships.iter().map(|item| item.group).collect();
    let mut candidates: BTreeMap<u64, Vec<(u32, bool, Ingredient)>> = BTreeMap::new();
    for group in groups {
        let basis = one_relationship(relationships, BASIS_OF_STRENGTH, Some(group))
            .or_else(|| one_relationship(relationships, PRECISE_INGREDIENT, Some(group)));
        let Some((basis, term)) = basis.zip(terms.resolve(basis)?) else {
            continue;
        };
        let presentation = one_decimal(values, PRESENTATION_NUMERATOR.0, Some(group)).is_some();
        let (numerator, denominator) = if presentation {
            (PRESENTATION_NUMERATOR, PRESENTATION_DENOMINATOR)
        } else {
            (CONCENTRATION_NUMERATOR, CONCENTRATION_DENOMINATOR)
        };
        let numerator = terms.quantity(relationships, values, numerator, Some(group))?;
        let denominator = terms.quantity(relationships, values, denominator, Some(group))?;
        let strength = numerator
            .complete_positive()
            .zip(denominator.complete_positive())
            .map(|(numerator, denominator)| Strength {
                numerator,
                denominator,
            });
        candidates.entry(basis.target).or_default().push((
            group,
            presentation,
            Ingredient {
                ingredient: term,
                strength,
                numerator_details: numerator.has_data().then_some(numerator),
                denominator_details: denominator.has_data().then_some(denominator),
            },
        ));
    }
    let mut selected = Vec::new();
    for (_, mut group) in candidates {
        let first_group = group[0].0;
        group.sort_by_key(|(_, presentation, ingredient)| {
            (ingredient.strength.is_none(), !presentation)
        });
        let (_, presentation, best) = &group[0];
        let mut best = best.clone();
        if group.iter().any(|(_, candidate_presentation, ingredient)| {
            candidate_presentation == presentation
                && ingredient.strength.is_some()
                && ingredient != &best
        }) {
            best.strength = None;
            best.numerator_details = None;
            best.denominator_details = None;
        }
        selected.push((first_group, best));
    }
    selected.sort_by_key(|(group, _)| *group);
    Ok(selected.into_iter().map(|(_, item)| item).collect())
}

struct Terms<'a> {
    engine: &'a TerminologyEngine,
    languages: &'static [&'static str],
    cache: HashMap<u64, Option<CodedTerm>>,
}

impl Terms<'_> {
    fn resolve(
        &mut self,
        relationship: Option<&Relationship>,
    ) -> Result<Option<CodedTerm>, QueryError> {
        let Some(relationship) = relationship else {
            return Ok(None);
        };
        self.find_term(relationship.target)
    }

    fn find_term(&mut self, code: u64) -> Result<Option<CodedTerm>, QueryError> {
        if let Some(term) = self.cache.get(&code) {
            return Ok(term.clone());
        }
        let term = self
            .engine
            .lookup(CodeSystem::SnomedCt, &code.to_string())?
            .map(|concept| {
                let concept = localize(concept, self.languages);
                CodedTerm {
                    code: concept.code,
                    display: concept.display,
                }
            });
        self.cache.insert(code, term.clone());
        Ok(term)
    }

    fn quantity(
        &mut self,
        relationships: &[Relationship],
        values: &[ConcreteRelationship],
        (number, unit): (u64, u64),
        group: Option<u32>,
    ) -> Result<QuantityDetails, QueryError> {
        Ok(QuantityDetails {
            value: one_decimal(values, number, group),
            unit: self.resolve(one_relationship(relationships, unit, group))?,
        })
    }
}

fn one_relationship(
    relationships: &[Relationship],
    kind: u64,
    group: Option<u32>,
) -> Option<&Relationship> {
    let mut matches = relationships
        .iter()
        .filter(|item| item.kind == kind && group.is_none_or(|group| item.group == group));
    let matched = matches.next()?;
    matches.next().is_none().then_some(matched)
}

fn one_decimal(values: &[ConcreteRelationship], kind: u64, group: Option<u32>) -> Option<String> {
    let mut matches = values
        .iter()
        .filter(|item| item.kind == kind && group.is_none_or(|group| item.group == group));
    let raw = matches.next()?.value.strip_prefix('#')?;
    if matches.next().is_some() {
        return None;
    }
    let (sign, raw) = if let Some(raw) = raw.strip_prefix('-') {
        ("-", raw)
    } else {
        ("", raw.strip_prefix('+').unwrap_or(raw))
    };
    let (whole, fraction) = raw.split_once('.').unwrap_or((raw, ""));
    if (whole.is_empty() && fraction.is_empty())
        || !whole
            .bytes()
            .chain(fraction.bytes())
            .all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    let fraction = fraction.trim_end_matches('0');
    let whole = whole.trim_start_matches('0');
    match (whole, fraction) {
        ("", "") => Some("0".to_owned()),
        ("", fraction) => Some(format!("{sign}0.{fraction}")),
        (whole, "") => Some(format!("{sign}{whole}")),
        (whole, fraction) => Some(format!("{sign}{whole}.{fraction}")),
    }
}

fn snomed_context<'a>(
    engine: &'a TerminologyEngine,
    request: &SnomedRequest,
) -> Result<(&'a SemanticIndex, &'a str, u64, &'static [&'static str]), QueryError> {
    let code = request
        .code
        .parse::<u64>()
        .ok()
        .filter(|code| {
            *code != 0
                && request.code.len() >= 6
                && !request.code.starts_with('0')
                && request.code.bytes().all(|byte| byte.is_ascii_digit())
        })
        .ok_or(QueryError::InvalidArgument("an SCTID is required"))?;
    let semantic = engine
        .snomed
        .as_ref()
        .ok_or(QueryError::CapabilityUnavailable)?;
    let version = engine
        .manifest()
        .snomed_semantic_version
        .as_deref()
        .ok_or(QueryError::CapabilityUnavailable)?;
    if request
        .version
        .as_deref()
        .is_some_and(|requested| requested != version)
    {
        return Err(QueryError::VersionUnavailable);
    }
    let languages = preferred_languages(request.language.as_deref().or(Some("es-AR")))?;
    Ok((semantic, version, code, languages))
}

#[cfg(test)]
mod tests {
    use std::convert::Infallible;

    use terminoxide_core_model::{Concept, snomed::Snapshot};

    use super::*;
    use crate::{IndexSource, build_index};

    #[test]
    fn preserves_partial_quantities_and_keeps_package_components_separate() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("source");
        let destination = root.path().join("semantic");
        let version = "2025-08-20";
        let file_name = "synthetic-rf2.zip";
        let system = CodeSystem::SnomedCt;
        // Three packs, two drugs, one ingredient, and one unit.
        let concepts = (100001..=100007).map(|id| {
            Ok::<_, Infallible>(Concept {
                system,
                code: id.to_string(),
                display: format!("Synthetic {id}"),
                designations: Vec::new(),
            })
        });
        build_index(
            &source,
            IndexSource {
                system,
                file_name: file_name.into(),
                release_version: Some(version.into()),
            },
            concepts,
        )
        .unwrap();
        let relationships = [
            (100001, 1, CONTAINS, 100003),
            (100002, 2, CONTAINS, 100003),
            (100002, 3, CONTAINS, 100004),
            (100002, 2, PACK_UNIT, 100006),
            (100002, 3, PACK_UNIT, 100006),
            (100003, 1, BASIS_OF_STRENGTH, 100005),
            (100003, 1, PRESENTATION_NUMERATOR.1, 100006),
            (100007, 1, CONTAINS, 100004),
            (100004, 1, BASIS_OF_STRENGTH, 100005),
            (100004, 1, PRESENTATION_NUMERATOR.1, 100006),
            (100004, 1, PRESENTATION_DENOMINATOR.1, 100006),
            (100004, 2, BASIS_OF_STRENGTH, 100005),
            (100004, 2, PRESENTATION_NUMERATOR.1, 100006),
            (100004, 2, PRESENTATION_DENOMINATOR.1, 100006),
        ]
        .into_iter()
        .map(|(code, group, kind, target)| {
            (
                code,
                Relationship {
                    group,
                    kind,
                    target,
                },
            )
        })
        .collect();
        let concrete = [
            (100001, 1, PACK_SIZE, "#8"),
            (100002, 2, PACK_SIZE, "#11"),
            (100002, 3, PACK_SIZE, "#21"),
            (100003, 1, PRESENTATION_NUMERATOR.0, "#0.250"),
            (100003, 1, PRESENTATION_DENOMINATOR.0, "#0"),
            (100004, 1, PRESENTATION_NUMERATOR.0, "#2"),
            (100004, 1, PRESENTATION_DENOMINATOR.0, "#1"),
            (100004, 2, PRESENTATION_NUMERATOR.0, "#3"),
            (100004, 2, PRESENTATION_DENOMINATOR.0, "#1"),
        ]
        .into_iter()
        .map(|(code, group, kind, value)| {
            (
                code,
                ConcreteRelationship {
                    group,
                    kind,
                    value: value.into(),
                },
            )
        })
        .collect();
        TerminologyEngine::open(&source)
            .unwrap()
            .reindex_with_assets(
                &destination,
                Some((
                    file_name,
                    Snapshot {
                        version: version.into(),
                        relationships,
                        concrete,
                        memberships: vec![
                            (100001, ARGENTINE_MEDICINE_REFSET),
                            (100002, ARGENTINE_MEDICINE_REFSET),
                            (100007, ARGENTINE_MEDICINE_REFSET),
                        ],
                        ..Snapshot::default()
                    },
                )),
                None,
                Vec::new(),
            )
            .unwrap();
        let engine = TerminologyEngine::open(&destination).unwrap();
        let detail = |code: &str| {
            medicine_details(
                &engine,
                SnomedRequest {
                    code: code.into(),
                    version: Some(version.into()),
                    language: None,
                },
            )
            .unwrap()
        };
        let single = detail("100001");
        assert!(single.package.is_none());
        assert_eq!(single.package_details.value.as_deref(), Some("8"));
        let ingredient = &single.ingredients[0];
        assert!(ingredient.strength.is_none());
        assert_eq!(
            ingredient
                .numerator_details
                .as_ref()
                .unwrap()
                .value
                .as_deref(),
            Some("0.25")
        );
        assert_eq!(
            ingredient
                .denominator_details
                .as_ref()
                .unwrap()
                .value
                .as_deref(),
            Some("0")
        );
        assert!(single.missing_fields.contains(&"strength"));
        let kit = detail("100002");
        assert!(kit.package.is_none());
        assert!(kit.presentation.is_none());
        assert_eq!(kit.components.len(), 2);
        assert_eq!(kit.components[0].product.code, "100003");
        assert_eq!(kit.components[0].relationship_group, 2);
        assert_eq!(
            kit.components[0].package_details.value.as_deref(),
            Some("11")
        );
        assert_eq!(kit.components[1].product.code, "100004");
        assert_eq!(
            kit.components[1].package_details.value.as_deref(),
            Some("21")
        );
        let conflicting = detail("100007");
        assert!(conflicting.missing_fields.contains(&"strength"));
        let ingredient = &conflicting.ingredients[0];
        assert!(ingredient.strength.is_none());
        assert!(ingredient.numerator_details.is_none());
        assert!(ingredient.denominator_details.is_none());
    }
}
