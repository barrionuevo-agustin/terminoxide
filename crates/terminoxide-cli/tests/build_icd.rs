use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

use serde_json::json;
use tempfile::tempdir;
use terminoxide_core_model::CodeSystem;
use terminoxide_index_engine::{
    TerminologyEngine,
    api::{LookupRequest, lookup},
};

fn build_icd(source: &str, input: &Path, index: &Path, base: Option<&Path>) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_terminoxide"));
    command
        .args(["build", "--source", source, "--input"])
        .arg(input)
        .arg("--index")
        .arg(index);
    if let Some(base) = base {
        command.arg("--base-index").arg(base);
    }
    command.output().unwrap()
}

fn fixture() -> serde_json::Value {
    json!({
        "resourceType": "CodeSystem",
        "url": "http://hl7.org/fhir/sid/icd-10",
        "version": "fixture-es",
        "language": "es",
        "content": "complete",
        "count": 2,
        "concept": [{
            "code": "SYN-1",
            "display": "Marcador simulado",
            "designation": [{"language": "en", "value": "Synthetic marker"}],
            "concept": [{"code": "SYN-1.0", "display": "Marcador clínico de prueba"}]
        }]
    })
}

#[test]
fn extends_a_published_index_and_keeps_cie10_localization() {
    let dir = tempdir().unwrap();
    let input = dir.path().join("Cie10.json");
    let loinc = dir.path().join("Loinc.csv");
    let base = dir.path().join("base");
    let combined = dir.path().join("combined");
    fs::write(&input, fixture().to_string()).unwrap();
    fs::write(&loinc, "LOINC_NUM,LONG_COMMON_NAME\nSYN-1,Lab marker\n").unwrap();

    let result = Command::new(env!("CARGO_BIN_EXE_terminoxide"))
        .args(["build", "--source", "loinc", "--input"])
        .arg(&loinc)
        .arg("--index")
        .arg(&base)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );

    let result = build_icd("icd-10", &input, &combined, Some(&base));
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(
        TerminologyEngine::open(&base)
            .unwrap()
            .manifest()
            .concept_count,
        1
    );
    let engine = TerminologyEngine::open(&combined).unwrap();
    assert_eq!(engine.manifest().concept_count, 3);
    assert_eq!(
        engine.manifest().sources[0].source.system,
        CodeSystem::Loinc
    );
    assert_eq!(
        engine.manifest().sources[1]
            .source
            .release_version
            .as_deref(),
        Some("fixture-es")
    );
    assert_eq!(
        engine
            .lookup(CodeSystem::Loinc, "SYN-1")
            .unwrap()
            .unwrap()
            .display,
        "Lab marker"
    );
    for (code, language, display, expected_language) in [
        ("SYN-1", "es-419", "Marcador simulado", "es"),
        ("SYN-1", "en", "Synthetic marker", "en"),
        ("SYN-1.0", "en", "Marcador clínico de prueba", "es"),
    ] {
        let response = lookup(
            &engine,
            LookupRequest {
                system: CodeSystem::Icd10,
                code: code.into(),
                language: Some(language.into()),
                version: None,
            },
        )
        .unwrap();
        assert_eq!(response.concept.display, display);
        assert_eq!(response.concept.display_language, expected_language);
    }
    assert_eq!(
        engine
            .search_system("Marcador clinico de prueba", 1, Some(CodeSystem::Icd10))
            .unwrap()[0]
            .code,
        "SYN-1.0"
    );

    let duplicate_index = dir.path().join("duplicate");
    let duplicate = build_icd("icd-10", &input, &duplicate_index, Some(&combined));
    assert!(!duplicate.status.success());
    assert!(String::from_utf8_lossy(&duplicate.stderr).contains("more than one release"));
    assert!(!duplicate_index.exists());
}

#[test]
fn rejects_partial_and_miscounted_icd10_exports_before_publishing() {
    let dir = tempdir().unwrap();
    let input = dir.path().join("Cie10.json");
    let index = dir.path().join("index");
    for (key, value, message) in [
        ("content", json!("fragment"), "a complete ICD-10 CodeSystem"),
        ("count", json!(3), "declares 3 codes, but contains 2"),
    ] {
        let mut resource = fixture();
        resource[key] = value;
        fs::write(&input, resource.to_string()).unwrap();
        let result = build_icd("icd-10", &input, &index, None);
        assert!(!result.status.success());
        assert!(String::from_utf8_lossy(&result.stderr).contains(message));
        assert!(!index.exists());
    }
}

#[test]
fn extends_icd10_with_mms_and_preserves_codes_and_spanish_displays() {
    let dir = tempdir().unwrap();
    let icd10_input = dir.path().join("Cie10.json");
    let icd11_input = dir.path().join("Cie11.json");
    let base = dir.path().join("base");
    let combined = dir.path().join("combined");
    fs::write(&icd10_input, fixture().to_string()).unwrap();

    let result = build_icd("icd-10", &icd10_input, &base, None);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );

    let mut mms = fixture();
    mms["url"] = json!("http://id.who.int/icd/entity");
    mms["version"] = json!("fixture-mms-es");
    mms["concept"][0]["concept"][0]["display"] = json!("Etiqueta clínica simulada");
    fs::write(&icd11_input, mms.to_string()).unwrap();
    let foundation = build_icd("icd-11", &icd11_input, &combined, Some(&base));
    assert!(!foundation.status.success());
    assert!(
        String::from_utf8_lossy(&foundation.stderr)
            .contains("http://id.who.int/icd/release/11/mms")
    );
    assert!(!combined.exists());

    mms["url"] = json!("http://id.who.int/icd/release/11/mms");
    fs::write(&icd11_input, mms.to_string()).unwrap();
    let result = build_icd("icd-11", &icd11_input, &combined, Some(&base));
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );

    let engine = TerminologyEngine::open(&combined).unwrap();
    assert_eq!(engine.manifest().concept_count, 4);
    assert_eq!(
        engine.manifest().sources[0].source.system,
        CodeSystem::Icd10
    );
    let source = &engine.manifest().sources[1];
    assert_eq!(source.source.system, CodeSystem::Icd11);
    assert_eq!(
        source.source.release_version.as_deref(),
        Some("fixture-mms-es")
    );
    assert_eq!(source.concept_count, 2);
    assert_eq!(
        engine
            .lookup(CodeSystem::Icd10, "SYN-1.0")
            .unwrap()
            .unwrap()
            .display,
        "Marcador clínico de prueba"
    );
    for language in ["es-419", "en"] {
        let response = lookup(
            &engine,
            LookupRequest {
                system: CodeSystem::Icd11,
                code: "SYN-1.0".into(),
                language: Some(language.into()),
                version: None,
            },
        )
        .unwrap();
        assert_eq!(response.concept.display, "Etiqueta clínica simulada");
        assert_eq!(response.concept.display_language, "es");
    }
    assert_eq!(
        engine
            .search_system("Etiqueta clinica simulada", 1, Some(CodeSystem::Icd11))
            .unwrap()[0]
            .code,
        "SYN-1.0"
    );
}
