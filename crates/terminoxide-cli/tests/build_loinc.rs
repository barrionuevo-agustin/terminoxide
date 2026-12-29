use std::{
    fs::{self, File},
    io::Write,
    path::Path,
    process::{Command, Output},
};

use tempfile::tempdir;
use terminoxide_core_model::{CodeSystem, Concept, Designation};
use terminoxide_index_engine::TerminologyEngine;
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

// Invented codes and descriptions keep the tests independent of licensed releases.
const CSV: &str = concat!(
    "LOINC_NUM,LONG_COMMON_NAME,SHORTNAME,CONSUMER_NAME\r\n",
    "SYN-1,\"Péptido sintético, plasma\",Péptido sintético,Péptido sintético\r\n",
    "SYN-2,Marcador de muestra,,\r\n",
);

fn build(input: &Path, index: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_terminoxide"))
        .args(["build", "--source", "loinc", "--input"])
        .arg(input)
        .arg("--index")
        .arg(index)
        .output()
        .unwrap()
}

fn assert_success(result: &Output) {
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}

#[test]
fn builds_from_csv_and_reopens_for_lookup_and_exact_search() {
    let dir = tempdir().unwrap();
    let input = dir.path().join("Loinc.csv");
    let index = dir.path().join("index");
    fs::write(&input, CSV).unwrap();

    assert_success(&build(&input, &index));
    let engine = TerminologyEngine::open(&index).unwrap();
    let expected = Concept {
        system: CodeSystem::Loinc,
        code: "SYN-1".into(),
        display: "Péptido sintético, plasma".into(),
        designations: vec![Designation {
            value: "Péptido sintético".into(),
            language: None,
        }],
    };
    assert_eq!(engine.manifest().concept_count, 2);
    assert_eq!(engine.manifest().source.release_version, None);
    assert_eq!(
        engine.lookup(CodeSystem::Loinc, "SYN-1").unwrap(),
        Some(expected.clone())
    );
    assert_eq!(engine.lookup(CodeSystem::SnomedCt, "SYN-1").unwrap(), None);
    assert_eq!(
        engine
            .search_exact("PEPTIDO SINTETICO, plasma", 10)
            .unwrap(),
        vec![expected.clone()]
    );
    assert_eq!(
        engine.search_exact("Peptido sintetico", 10).unwrap(),
        vec![expected]
    );
    assert!(engine.search_exact("Peptido", 10).unwrap().is_empty());
    assert!(
        engine
            .search_exact("Peptido sintetico", 0)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn builds_from_a_release_zip_without_reading_the_accessory_table() {
    let dir = tempdir().unwrap();
    let input = dir.path().join("Loinc_9.99.zip");
    let index = dir.path().join("index");
    let mut zip = ZipWriter::new(File::create(&input).unwrap());
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    zip.start_file("AccessoryFiles/PanelsAndForms/Loinc.csv", options)
        .unwrap();
    zip.write_all(b"not the primary table").unwrap();
    zip.start_file("LoincTable/Loinc.csv", options).unwrap();
    zip.write_all(CSV.as_bytes()).unwrap();
    zip.finish().unwrap();

    assert_success(&build(&input, &index));
    let engine = TerminologyEngine::open(&index).unwrap();
    assert_eq!(engine.manifest().source.file_name, "Loinc_9.99.zip");
    assert_eq!(
        engine.manifest().source.release_version.as_deref(),
        Some("9.99")
    );
    assert_eq!(engine.manifest().concept_count, 2);
    assert!(engine.lookup(CodeSystem::Loinc, "SYN-2").unwrap().is_some());
}

#[test]
fn failed_build_preserves_published_index_and_cleans_up_staging() {
    let dir = tempdir().unwrap();
    let input = dir.path().join("Loinc.csv");
    let published = dir.path().join("published");
    let failed = dir.path().join("failed");
    fs::write(&input, CSV).unwrap();
    assert_success(&build(&input, &published));
    let original_manifest = fs::read(published.join("manifest.json")).unwrap();

    fs::write(
        &input,
        "LOINC_NUM,LONG_COMMON_NAME\nSYN-3,First row\nSYN-3,Duplicate row\n",
    )
    .unwrap();
    let result = build(&input, &failed);
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("duplicate concept code"));
    assert!(!failed.exists());
    assert!(fs::read_dir(dir.path()).unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".terminoxide-build-")
    }));

    let result = build(&input, &published);
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("already exists"));
    assert_eq!(
        fs::read(published.join("manifest.json")).unwrap(),
        original_manifest
    );
    assert_eq!(
        TerminologyEngine::open(&published)
            .unwrap()
            .manifest()
            .concept_count,
        2
    );
}

fn ranked_codes(engine: &TerminologyEngine, query: &str, limit: usize) -> Vec<String> {
    engine
        .search(query, limit)
        .unwrap()
        .into_iter()
        .map(|concept| concept.code)
        .collect()
}

#[test]
fn ranking_is_stable_across_reopening_and_ingest_order() {
    let dir = tempdir().unwrap();
    let input = dir.path().join("Loinc.csv");
    let rows = [
        "SYN-F,Direct title,Dábetes",
        "SYN-D,Dabetes sample,",
        "SYN-C,Diabetes panel,",
        "SYN-A,Dobetis sample,",
        "SYN-E,DABETES,Dabetes alternative",
        "SYN-B,Diabetes sample,",
    ];
    let expected = ["SYN-E", "SYN-F", "SYN-D", "SYN-B", "SYN-C", "SYN-A"];

    for (name, records) in [
        ("ordered", rows.into_iter().collect::<Vec<_>>()),
        ("reversed", rows.into_iter().rev().collect()),
    ] {
        let index = dir.path().join(name);
        let mut csv = String::from("LOINC_NUM,LONG_COMMON_NAME,SHORTNAME\n");
        for row in records {
            csv.push_str(row);
            csv.push('\n');
        }
        fs::write(&input, csv).unwrap();
        assert_success(&build(&input, &index));

        for limit in 0..=expected.len() {
            let engine = TerminologyEngine::open(&index).unwrap();
            assert_eq!(ranked_codes(&engine, "DÁBETES", limit), expected[..limit]);
            assert_eq!(ranked_codes(&engine, "dabetes", limit), expected[..limit]);
        }
    }
}

#[test]
fn fuzzy_search_applies_edit_limits_to_each_normalized_token() {
    let dir = tempdir().unwrap();
    let input = dir.path().join("Loinc.csv");
    let index = dir.path().join("index");
    fs::write(
        &input,
        concat!(
            "LOINC_NUM,LONG_COMMON_NAME\n",
            "SYN-P,Paracetamol plasma\n",
            "SYN-T,Asma muestra\n",
            "SYN-C,Cobre plasmático\n",
            "SYN-S,ACT panel\n",
        ),
    )
    .unwrap();
    assert_success(&build(&input, &index));

    let engine = TerminologyEngine::open(&index).unwrap();
    assert_eq!(ranked_codes(&engine, "parctamol plasma", 10), ["SYN-P"]);
    assert_eq!(ranked_codes(&engine, "amsa", 10), ["SYN-T"]);
    assert_eq!(ranked_codes(&engine, "cobxe plasmatico", 10), ["SYN-C"]);
    assert!(ranked_codes(&engine, "cbxre", 10).is_empty());
    assert!(ranked_codes(&engine, "parctamol urine", 10).is_empty());
    assert!(ranked_codes(&engine, "acx", 10).is_empty());
    assert_eq!(ranked_codes(&engine, "act", 10), ["SYN-S"]);
}

#[test]
fn multi_token_search_preserves_stage_order_and_fuzzy_ties() {
    let dir = tempdir().unwrap();
    let input = dir.path().join("Loinc.csv");
    let index = dir.path().join("index");
    fs::write(
        &input,
        concat!(
            "LOINC_NUM,LONG_COMMON_NAME,SHORTNAME\n",
            "SYN-E,Dábetes plasma humano de un bio kit con,\n",
            "SYN-D,Dabetes plasma humano de un bio kit con control,\n",
            "SYN-F,Humano plasma con un bio kit,Dabetes de\n",
            "SYN-C,Plasma humano daebtes de un bio kit con,\n",
            "SYN-B,Plasma umano daebtes de un bio kit con,\n",
            "SYN-A,Plasma humano dobetis de un bio kit con,\n",
            "SYN-X,Humano dabetes plasma del un bio kit con,\n",
        ),
    )
    .unwrap();
    assert_success(&build(&input, &index));

    let engine = TerminologyEngine::open(&index).unwrap();
    let expected = ["SYN-E", "SYN-D", "SYN-F", "SYN-C", "SYN-A", "SYN-B"];
    for limit in 1..=expected.len() + 1 {
        assert_eq!(
            ranked_codes(&engine, "DÁBETES plasma humano de un bio kit con", limit),
            expected[..limit.min(expected.len())],
        );
    }
}

#[test]
fn embedded_terms_and_edit_tiers_keep_their_order_at_every_limit() {
    let dir = tempdir().unwrap();
    let input = dir.path().join("Loinc.csv");
    let index = dir.path().join("index");
    fs::write(
        &input,
        concat!(
            "LOINC_NUM,LONG_COMMON_NAME,SHORTNAME\n",
            "SYN-Z,Paracetamol,\n",
            "SYN-Y,Paracetamol cápsulas,\n",
            "SYN-C,Tableta [PARACETAMOL 500MG],Parctamol comprimido\n",
            "SYN-B,Jarabe de paracetamol,\n",
            "SYN-D,Tableta paracetaml,\n",
            "SYN-A,Tableta parctamol,\n",
        ),
    )
    .unwrap();
    assert_success(&build(&input, &index));

    let engine = TerminologyEngine::open(&index).unwrap();
    let expected = ["SYN-Z", "SYN-Y", "SYN-B", "SYN-C", "SYN-D", "SYN-A"];
    for limit in 1..=expected.len() + 1 {
        assert_eq!(
            ranked_codes(&engine, "PARACETAMOL", limit),
            expected[..limit.min(expected.len())],
        );
    }
}

#[test]
fn reindex_preserves_prefixes_and_total_edit_order() {
    let dir = tempdir().unwrap();
    let input = dir.path().join("Loinc.csv");
    let index = dir.path().join("index");
    let rebuilt = dir.path().join("rebuilt");
    fs::write(
        &input,
        concat!(
            "LOINC_NUM,LONG_COMMON_NAME\n",
            "SYN-E,Plaqueta plasma humana método en\n",
            "SYN-D,Plaqueta plasma humana método en control\n",
            "SYN-F,Método en plasma humana plaqueta\n",
            "SYN-G,Método en plasma umana plaqueta\n",
            "SYN-B,Método en plazma umana plaqueta\n",
            "SYN-A,Metodx en plazma umana plaqueta\n",
            "SYN-X,Método es plasma humana plaqueta\n",
        ),
    )
    .unwrap();
    assert_success(&build(&input, &index));
    let result = Command::new(env!("CARGO_BIN_EXE_terminoxide"))
        .arg("reindex")
        .arg("--from-index")
        .arg(&index)
        .arg("--index")
        .arg(&rebuilt)
        .output()
        .unwrap();
    assert_success(&result);

    let expected = ["SYN-E", "SYN-D", "SYN-F", "SYN-G", "SYN-B", "SYN-A"];
    for path in [index, rebuilt] {
        let engine = TerminologyEngine::open(&path).unwrap();
        assert_eq!(ranked_codes(&engine, "PLÁQUETA", 2), ["SYN-D", "SYN-E"]);
        assert_eq!(ranked_codes(&engine, "PLÁQUETA P", 2), ["SYN-D", "SYN-E"]);
        for limit in 1..=expected.len() + 1 {
            assert_eq!(
                ranked_codes(&engine, "PLÁQUETA PLASMA HUMANA MÉTODO EN", limit),
                expected[..limit.min(expected.len())],
            );
        }
    }
}
