use std::{
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use tempfile::tempdir;
use terminoxide_core_model::CodeSystem;
use terminoxide_index_engine::{
    TerminologyEngine,
    api::{LookupRequest, lookup},
};
use zip::{ZipWriter, write::SimpleFileOptions};

fn synthetic_edition(root: &Path) -> PathBuf {
    let path = root.join("Edition.zip");
    let mut zip = ZipWriter::new(File::create(&path).unwrap());
    for (name, data) in [
        (
            "Edition/Snapshot/Terminology/sct2_Concept_Snapshot_Demo_20250820.txt",
            "id\tactive\n101\t1\n102\t0\n103\t1\n",
        ),
        (
            "Edition/Snapshot/Terminology/sct2_Description_Snapshot_Demo_20250820.txt",
            concat!(
                "id\tactive\tconceptId\tlanguageCode\ttypeId\tterm\n",
                "201\t1\t101\ten\t900000000000013009\tControl marker\n",
                "202\t1\t101\tes\t900000000000013009\tMarcador genérico\n",
                "203\t1\t101\tes\t900000000000013009\tMarcador regional\n",
                "204\t0\t101\tes\t900000000000013009\tMarcador retirado\n",
                "205\t1\t102\tes\t900000000000013009\tConcepto retirado\n",
                "206\t1\t103\tes\t900000000000013009\tMarcador exclusivo\n",
                "207\t1\t101\ten\t900000000000003001\tControl marker (demo)\n",
            ),
        ),
        (
            "Edition/Snapshot/Refset/Language/der2_cRefset_LanguageSnapshot_Demo_20250820.txt",
            concat!(
                "active\tmoduleId\trefsetId\treferencedComponentId\tacceptabilityId\n",
                "1\t900000000000207008\t900000000000509007\t201\t900000000000548007\n",
                "1\t450829007\t450828004\t202\t900000000000548007\n",
                "1\t11000221109\t450828004\t203\t900000000000548007\n",
                "1\t11000221109\t450828004\t204\t900000000000548007\n",
            ),
        ),
    ] {
        zip.start_file(name, SimpleFileOptions::default()).unwrap();
        zip.write_all(data.as_bytes()).unwrap();
    }
    zip.finish().unwrap();
    path
}

fn build(rf2: &Path, loinc: &Path, index: &Path, version: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_terminoxide"))
        .args(["build", "--source", "snomed-ct", "--input"])
        .arg(rf2)
        .arg("--loinc-input")
        .arg(loinc)
        .args(["--expect-snomed-version", version, "--index"])
        .arg(index)
        .output()
        .unwrap()
}

#[test]
fn combines_rf2_and_loinc_and_applies_locale_and_system_before_ranking() {
    let dir = tempdir().unwrap();
    let rf2 = synthetic_edition(dir.path());
    let loinc = dir.path().join("Loinc.csv");
    let index = dir.path().join("index");
    fs::write(&loinc, "LOINC_NUM,LONG_COMMON_NAME\n101,Control marker\n").unwrap();

    let wrong = build(&rf2, &loinc, &index, "2025-11-20");
    assert!(!wrong.status.success());
    assert!(String::from_utf8_lossy(&wrong.stderr).contains("found 2025-08-20"));
    assert!(!index.exists());
    let output = build(&rf2, &loinc, &index, "2025-08-20");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let engine = TerminologyEngine::open(&index).unwrap();
    let manifest = engine.manifest();
    assert_eq!(manifest.concept_count, 3);
    assert_eq!(
        manifest.sources[0].source.release_version.as_deref(),
        Some("2025-08-20")
    );
    assert_eq!(manifest.sources[0].concept_count, 2);
    assert_eq!(manifest.sources[1].concept_count, 1);
    assert!(
        engine
            .lookup(CodeSystem::SnomedCt, "102")
            .unwrap()
            .is_none()
    );
    assert!(engine.search("Marcador retirado", 10).unwrap().is_empty());

    for (code, language, display, actual) in [
        ("101", "es-419", "Marcador regional", "es-AR"),
        ("101", "en", "Control marker", "en"),
        ("103", "en", "Marcador exclusivo", "es"),
    ] {
        let response = lookup(
            &engine,
            LookupRequest {
                system: CodeSystem::SnomedCt,
                code: code.into(),
                language: Some(language.into()),
                version: None,
            },
        )
        .unwrap();
        assert_eq!(response.concept.display, display);
        assert_eq!(response.concept.display_language, actual);
    }
    assert_eq!(
        engine
            .search("Control marker", 2)
            .unwrap()
            .into_iter()
            .map(|concept| concept.system)
            .collect::<Vec<_>>(),
        [CodeSystem::Loinc, CodeSystem::SnomedCt],
    );
    for query in ["Control marker", "Control mar", "Contorl marker"] {
        assert_eq!(
            engine
                .search_system(query, 1, Some(CodeSystem::SnomedCt))
                .unwrap()[0]
                .system,
            CodeSystem::SnomedCt
        );
        assert_eq!(
            engine
                .search_system(query, 1, Some(CodeSystem::Loinc))
                .unwrap()[0]
                .system,
            CodeSystem::Loinc
        );
    }
}
