//! Materializes version-pinned ValueSet membership into the shared search index.

use std::{
    collections::{HashMap, HashSet},
    io::Read,
};

use serde::{Deserialize, Serialize};
use terminoxide_core_model::{
    CodeSystem, Concept,
    snomed::{IS_A, Snapshot},
};

use crate::{IndexError, IndexedSource};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scope {
    pub id: String,
    pub system: CodeSystem,
    pub version: String,
}

#[derive(Debug, Deserialize)]
pub struct ScopeDefinition {
    #[serde(flatten)]
    pub scope: Scope,
    pub members: ScopeMembers,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ValueSet {
    resource_type: String,
    url: String,
    compose: Compose,
}

#[derive(Deserialize)]
struct Compose {
    include: Vec<Include>,
    #[serde(default)]
    exclude: Vec<Include>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Include {
    system: String,
    version: String,
    #[serde(default)]
    concept: Vec<IncludedConcept>,
    #[serde(default)]
    filter: Vec<serde_json::Value>,
    #[serde(default)]
    value_set: Vec<String>,
}

#[derive(Deserialize)]
struct IncludedConcept {
    code: String,
}

impl ScopeDefinition {
    /// Reads an explicit, single-release FHIR R4 ValueSet composition.
    pub fn from_fhir(reader: impl Read) -> Result<Self, IndexError> {
        let value_set: ValueSet = serde_json::from_reader(reader)?;
        let invalid = || IndexError::InvalidScope(value_set.url.clone());
        let Some(first) = value_set.compose.include.first() else {
            return Err(invalid());
        };
        let system = CodeSystem::from_canonical(&first.system).ok_or_else(invalid)?;
        if value_set.resource_type != "ValueSet"
            || !value_set.compose.exclude.is_empty()
            || first.version.trim().is_empty()
        {
            return Err(invalid());
        }
        let mut codes = Vec::new();
        for include in &value_set.compose.include {
            if include.system != first.system
                || include.version != first.version
                || !include.filter.is_empty()
                || !include.value_set.is_empty()
                || include.concept.is_empty()
            {
                return Err(invalid());
            }
            codes.extend(include.concept.iter().map(|concept| concept.code.clone()));
        }
        Ok(Self {
            scope: Scope {
                id: value_set.url,
                system,
                version: first.version.clone(),
            },
            members: ScopeMembers::Codes { codes },
        })
    }
}
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case", deny_unknown_fields)]
pub enum ScopeMembers {
    Codes {
        codes: Vec<String>,
    },
    Descendants {
        root: u64,
        #[serde(default)]
        include_root: bool,
    },
    Refset {
        refset: u64,
    },
}

pub(crate) struct PreparedScope {
    pub(crate) scope: Scope,
    pub(crate) codes: HashSet<String>,
}

impl PreparedScope {
    pub(crate) fn prepare(
        definitions: Vec<ScopeDefinition>,
        snapshot: Option<&Snapshot>,
    ) -> Result<Vec<Self>, IndexError> {
        let mut children = HashMap::<u64, Vec<u64>>::new();
        if definitions
            .iter()
            .any(|definition| matches!(definition.members, ScopeMembers::Descendants { .. }))
        {
            let snapshot = snapshot.ok_or(IndexError::InvalidScope(
                "RF2 relationships are required".into(),
            ))?;
            for &(code, relationship) in &snapshot.relationships {
                if relationship.kind == IS_A {
                    children.entry(relationship.target).or_default().push(code);
                }
            }
        }
        let mut ids = HashSet::new();
        let mut scopes = Vec::new();
        for definition in definitions {
            let ScopeDefinition { scope, members } = definition;
            if scope.id.trim() != scope.id
                || scope.id.is_empty()
                || scope.id.len() > 512
                || !ids.insert(scope.id.clone())
            {
                return Err(IndexError::InvalidScope(scope.id));
            }
            let codes = match members {
                ScopeMembers::Codes { codes } => {
                    if codes
                        .iter()
                        .any(|code| code.is_empty() || code.trim() != code)
                    {
                        return Err(IndexError::InvalidScope(scope.id));
                    }
                    codes.into_iter().collect()
                }
                ScopeMembers::Descendants { root, include_root } => {
                    validate_snomed(&scope, snapshot)?;
                    let mut descendants = HashSet::new();
                    let mut queue = vec![root];
                    while let Some(code) = queue.pop() {
                        if descendants.insert(code)
                            && let Some(children) = children.get(&code)
                        {
                            queue.extend(children);
                        }
                    }
                    if !include_root {
                        descendants.remove(&root);
                    }
                    descendants
                        .into_iter()
                        .map(|code| code.to_string())
                        .collect()
                }
                ScopeMembers::Refset { refset } => {
                    let snapshot = validate_snomed(&scope, snapshot)?;
                    snapshot
                        .memberships
                        .iter()
                        .filter_map(|&(code, membership)| {
                            (membership == refset).then(|| code.to_string())
                        })
                        .collect()
                }
            };
            scopes.push(Self { scope, codes });
        }
        Ok(scopes)
    }

    pub(crate) fn validate(&self, sources: &[IndexedSource]) -> Result<(), IndexError> {
        if self.codes.is_empty()
            || !sources.iter().any(|entry| {
                entry.source.system == self.scope.system
                    && entry.source.release_version.as_deref() == Some(&self.scope.version)
            })
        {
            return Err(IndexError::InvalidScope(self.scope.id.clone()));
        }
        Ok(())
    }

    pub(crate) fn take_membership(&mut self, concept: &Concept) -> bool {
        self.scope.system == concept.system && self.codes.remove(&concept.code)
    }
}

fn validate_snomed<'a>(
    scope: &Scope,
    snapshot: Option<&'a Snapshot>,
) -> Result<&'a Snapshot, IndexError> {
    snapshot
        .filter(|snapshot| {
            scope.system == CodeSystem::SnomedCt && snapshot.version == scope.version
        })
        .ok_or_else(|| IndexError::InvalidScope(scope.id.clone()))
}

#[cfg(test)]
mod tests {
    use std::convert::Infallible;

    use super::*;
    use crate::{IndexSource, TerminologyEngine, build_index};

    #[test]
    fn scoped_search_does_not_correct_an_exact_term_outside_the_scope() {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().join("base");
        let scoped = root.path().join("scoped");
        let system = CodeSystem::Loinc;
        let concepts = [("OUTSIDE", "glucose"), ("INSIDE", "glucase")].map(|(code, display)| {
            Ok::<_, Infallible>(Concept {
                system,
                code: code.into(),
                display: display.into(),
                designations: vec![],
            })
        });
        build_index(
            &base,
            IndexSource {
                system,
                file_name: "test.csv".into(),
                release_version: Some("9.99".into()),
            },
            concepts,
        )
        .unwrap();
        let definition = ScopeDefinition::from_fhir(
            &br#"{"resourceType":"ValueSet","url":"https://example.test/inside","compose":{"include":[
                {"system":"http://loinc.org","version":"9.99","concept":[{"code":"INSIDE"}]}
            ]}}"#[..],
        )
        .unwrap();
        TerminologyEngine::open(&base)
            .unwrap()
            .reindex_with_assets(&scoped, None, Some(vec![definition]), Vec::new())
            .unwrap();

        let engine = TerminologyEngine::open(&scoped).unwrap();
        let scope = &engine.manifest().scopes[0];
        let (results, total) = engine.scoped_page(scope, "glucose", 0, 10, true).unwrap();
        assert!(results.is_empty());
        assert_eq!(total, Some(0));
        let (results, total) = engine.scoped_page(scope, "glucse", 0, 10, true).unwrap();
        assert_eq!(results[0].code, "INSIDE");
        assert_eq!(total, Some(1));
        assert_eq!(
            engine.search_system("glucose", 1, Some(system)).unwrap()[0].code,
            "OUTSIDE"
        );
    }
}
