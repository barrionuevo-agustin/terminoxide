use std::{
    fs::File,
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpStream},
    path::Path,
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

use serde_json::{Value, json};
use tempfile::tempdir;
use terminoxide_transport_grpc::v1::{
    CodeSystem, Concept, LookupRequest, SearchRequest,
    terminology_service_client::TerminologyServiceClient,
};
use tonic::{Code, transport::Endpoint};
use zip::{ZipWriter, write::SimpleFileOptions};

const IMPORT_TOKEN: &str = "test-token-for-the-local-import-test";

#[tokio::test]
async fn managed_imports_replace_one_edition_and_survive_restart() {
    let workspace = tempdir().unwrap();
    let server = RunningServer::start_managed(workspace.path());
    let admin = server.admin.unwrap();
    let rest = server.rest.unwrap();
    let mut grpc = grpc_client(server.grpc.unwrap()).await;
    let lookup = LookupRequest {
        system: CodeSystem::Loinc as i32,
        code: "SYN-1".into(),
        ..Default::default()
    };
    assert_eq!(get(admin, "/v1/admin/editions").0, 401);
    assert_eq!(get(rest, "/v1/lookup?system=loinc&code=SYN-1").0, 503);
    assert_eq!(
        grpc.lookup(lookup.clone()).await.unwrap_err().code(),
        Code::Unavailable
    );

    let loinc = "LOINC_NUM,LONG_COMMON_NAME\nSYN-1,Glucose marker\n";
    let first = import_release(admin, "loinc?filename=Loinc.csv", loinc);
    assert_eq!(first["phase"], "completed", "{first}");
    assert_eq!(first["manifest"]["concept_count"], 1);
    assert!(first["build_ms"].is_u64());
    assert!(first["index_bytes"].as_u64().unwrap() > 0);

    let icd = r#"{"resourceType":"CodeSystem","url":"http://hl7.org/fhir/sid/icd-10","version":"2016","content":"complete","language":"es","concept":[{"code":"X00","display":"Prueba sintética"}]}"#;
    let combined = import_release(
        admin,
        "icd-10?filename=icd10.json&expected_version=2016",
        icd,
    );
    assert_eq!(combined["phase"], "completed", "{combined}");
    assert_eq!(combined["manifest"]["concept_count"], 2);

    let failed = import_release(
        admin,
        "icd-10?filename=icd10.json&expected_version=2019",
        icd,
    );
    assert_eq!(failed["phase"], "failed", "{failed}");
    assert_eq!(
        get(rest, "/v1/lookup?system=icd-10&code=X00&version=2016").0,
        200
    );
    let second = import_release(
        admin,
        "loinc?filename=Loinc.csv",
        &loinc.replace("Glucose marker", "Updated marker"),
    );
    assert_eq!(second["phase"], "completed", "{second}");
    assert_eq!(second["manifest"]["concept_count"], 2);
    let (status, response) = get(rest, "/v1/lookup?system=loinc&code=SYN-1");
    assert_eq!(status, 200);
    let matched = grpc
        .lookup(lookup)
        .await
        .unwrap()
        .into_inner()
        .concept
        .unwrap();
    assert_eq!(matched.display, "Updated marker");
    assert_eq!(response["concept"], equivalent_json(matched));

    let active = std::fs::read(workspace.path().join("active.json")).unwrap();
    let destination = workspace.path().join("releases/loinc-ontology/2.83");
    let route = "/v1/admin/releases/loinc-ontology?filename=Ontology.zip&version=2.83";
    assert_eq!(request(admin, "POST", route, None, "invalid").0, 401);
    assert_eq!(
        request(admin, "POST", route, Some(IMPORT_TOKEN), "invalid").0,
        400
    );
    assert!(!destination.exists());
    let mut zip = ZipWriter::new(std::io::Cursor::new(Vec::new()));
    zip.start_file(
        "Snapshot/Terminology/sct2_Concept_Snapshot_Test.txt",
        SimpleFileOptions::default(),
    )
    .unwrap();
    zip.write_all(b"synthetic RF2 fixture").unwrap();
    let archive = zip.finish().unwrap().into_inner();
    let (created, receipt) = request(admin, "POST", route, Some(IMPORT_TOKEN), &archive);
    assert_eq!(created, 201);
    assert_eq!(receipt["version"], "2.83");
    assert_eq!(receipt["filename"], "Ontology.zip");
    assert_eq!(receipt["upload_bytes"], archive.len() as u64);
    assert_eq!(receipt["sha256"].as_str().unwrap().len(), 64);
    assert_eq!(
        request(admin, "POST", route, Some(IMPORT_TOKEN), &archive).0,
        409
    );
    assert_eq!(
        std::fs::read(destination.join("Ontology.zip")).unwrap(),
        archive
    );
    assert_eq!(
        std::fs::read(workspace.path().join("active.json")).unwrap(),
        active
    );

    drop(server);
    let restarted = RunningServer::start_managed(workspace.path());
    let (status, current) = request(
        restarted.admin.unwrap(),
        "GET",
        "/v1/admin/editions",
        Some(IMPORT_TOKEN),
        "",
    );
    assert_eq!(status, 200);
    assert_eq!(current, second["manifest"]);
    assert_eq!(
        get(restarted.rest.unwrap(), "/v1/lookup?system=icd-10&code=X00").0,
        200
    );
}

#[tokio::test]
async fn managed_rf2_import_keeps_base_status_and_adds_staged_ontology() {
    let workspace = tempdir().unwrap();
    let server = RunningServer::start_managed(workspace.path());
    let admin = server.admin.unwrap();
    let rest = server.rest.unwrap();
    let route = "snomed-ct?filename=Edition.zip&expected_version=2026-11-20&ontology_version=2.83";
    let base = rf2_archive(false);
    assert_eq!(
        request(
            admin,
            "POST",
            &format!("/v1/admin/imports/{route}"),
            Some(IMPORT_TOKEN),
            &base
        )
        .0,
        400
    );
    assert_eq!(
        request(
            admin,
            "POST",
            "/v1/admin/releases/loinc-ontology?filename=Ontology.zip&version=2.83",
            Some(IMPORT_TOKEN),
            rf2_archive(true),
        )
        .0,
        201
    );
    let job = import_release(admin, route, base);
    assert_eq!(job["phase"], "completed", "{job}");
    assert_eq!(job["ontology_version"], "2.83");
    assert_eq!(job["manifest"]["snomed_semantic_version"], "2026-11-20");
    assert_eq!(job["manifest"]["concept_count"], 2);
    assert_eq!(
        get(rest, "/v1/snomed/status?code=100002").1["active"],
        false
    );
    assert_eq!(get(rest, "/v1/snomed/status?code=100003").1["active"], true);
}

fn rf2_archive(extension: bool) -> Vec<u8> {
    const CONCEPTS: &str = "id\teffectiveTime\tactive\tmoduleId\tdefinitionStatusId\n";
    const DESCRIPTIONS: &str = "id\teffectiveTime\tactive\tmoduleId\tconceptId\tlanguageCode\ttypeId\tterm\tcaseSignificanceId\n";
    let (version, scope, concepts, descriptions) = if extension {
        (
            "20261021",
            "LO1010000",
            "100002\t20261021\t1\t11010000107\t900000000000074008\n100003\t20261021\t1\t11010000107\t900000000000074008\n",
            "200003\t20261021\t1\t11010000107\t100003\ten\t900000000000013009\tSynthetic LOINC concept\t0\n",
        )
    } else {
        (
            "20261120",
            "ArgentinaEdition",
            "100001\t20261001\t1\t900000000000207008\t900000000000074008\n100002\t20261001\t0\t900000000000207008\t900000000000074008\n",
            "200001\t20261001\t1\t900000000000207008\t100001\ten\t900000000000013009\tSynthetic base concept\t0\n",
        )
    };
    let mut zip = ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let mut add = |path: &str, header: &str, rows: &str| {
        zip.start_file(
            format!("Snapshot/{path}_{scope}_{version}.txt"),
            SimpleFileOptions::default(),
        )
        .unwrap();
        zip.write_all(header.as_bytes()).unwrap();
        zip.write_all(rows.as_bytes()).unwrap();
    };
    add("Terminology/sct2_Concept_Snapshot", CONCEPTS, concepts);
    add(
        "Terminology/sct2_Description_Snapshot",
        DESCRIPTIONS,
        descriptions,
    );
    add(
        "Refset/Language/der2_cRefset_LanguageSnapshot",
        "active\tmoduleId\trefsetId\treferencedComponentId\tacceptabilityId\n",
        "",
    );
    if !extension {
        add(
            "Terminology/sct2_Relationship_Snapshot",
            "active\tsourceId\tdestinationId\trelationshipGroup\ttypeId\tcharacteristicTypeId\n",
            "",
        );
        add(
            "Terminology/sct2_RelationshipConcreteValues_Snapshot",
            "active\tsourceId\tvalue\trelationshipGroup\ttypeId\tcharacteristicTypeId\n",
            "",
        );
        add(
            "Refset/Content/der2_Refset_SimpleSnapshot",
            "active\trefsetId\treferencedComponentId\n",
            "",
        );
        add(
            "Refset/Content/der2_cRefset_AssociationSnapshot",
            "active\trefsetId\treferencedComponentId\ttargetComponentId\n",
            "",
        );
        add(
            "Refset/Map/der2_iisssccRefset_ExtendedMapSnapshot",
            "id\teffectiveTime\tactive\trefsetId\treferencedComponentId\tmapGroup\tmapPriority\tmapRule\tmapAdvice\tmapTarget\tcorrelationId\tmapCategoryId\n",
            "",
        );
    }
    zip.finish().unwrap().into_inner()
}

fn import_release(admin: SocketAddr, route: &str, body: impl AsRef<[u8]>) -> Value {
    let (status, accepted) = request(
        admin,
        "POST",
        &format!("/v1/admin/imports/{route}"),
        Some(IMPORT_TOKEN),
        body,
    );
    assert_eq!(status, 202, "{accepted}");
    let path = format!("/v1/admin/imports/{}", accepted["id"].as_str().unwrap());
    for _ in 0..500 {
        let (status, response) = request(admin, "GET", &path, Some(IMPORT_TOKEN), "");
        assert_eq!(status, 200, "{response}");
        if matches!(response["phase"].as_str(), Some("completed" | "failed")) {
            return response;
        }
        thread::sleep(Duration::from_millis(20));
    }
    panic!("import did not finish: {accepted}");
}

#[tokio::test]
async fn scoped_expansion_reports_the_total_and_validation_checks_membership_and_version() {
    let workspace = tempdir().unwrap();
    let output = workspace.path().join("scoped");
    let index = make_index(workspace.path());
    let scopes = workspace.path().join("scope.json");
    std::fs::write(
        &scopes,
        r#"[
        {"id":"demo","system":"loinc","version":"9.99",
         "members":{"type":"codes","codes":["SYN-1","SYN-2"]}}
    ]"#,
    )
    .unwrap();
    let map = workspace.path().join("map.json");
    std::fs::write(&map, r#"{
        "resourceType":"ConceptMap","url":"https://example.test/map","version":"1","status":"active",
        "group":[{"source":"http://loinc.org","sourceVersion":"9.99",
            "target":"http://loinc.org","targetVersion":"9.99","element":[
                {"code":"SYN-1","target":[{"code":"SYN-2","equivalence":"equivalent"}]},
                {"code":"SYN-2","target":[
                    {"code":"SYN-1","equivalence":"equal"},
                    {"code":"SYN-3","equivalence":"equal"}]}
            ]}]
    }"#).unwrap();
    let reindex = Command::new(env!("CARGO_BIN_EXE_terminoxide"))
        .arg("reindex")
        .arg("--from-index")
        .arg(index)
        .arg("--scopes")
        .arg(scopes)
        .arg("--concept-map")
        .arg(map)
        .arg("--index")
        .arg(&output)
        .output()
        .unwrap();
    assert!(
        reindex.status.success(),
        "{}",
        String::from_utf8_lossy(&reindex.stderr)
    );

    let server = RunningServer::start(&output, true, true);
    let rest = server.rest.unwrap();
    let mut grpc = grpc_client(server.grpc.unwrap()).await;
    let (status, page) = get(
        rest,
        "/v1/scoped-search?scope=demo&offset=1&limit=1&include_total=true",
    );
    assert_eq!(status, 200);
    assert_eq!(page["total"], 2);
    assert_eq!(page["concepts"][0]["code"], "SYN-2");
    let grpc_page = grpc
        .scoped_search(terminoxide_transport_grpc::v1::ScopedSearchRequest {
            scope: "demo".into(),
            offset: Some(1),
            limit: Some(1),
            include_total: Some(true),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(grpc_page.total, Some(2));
    assert_eq!(
        page["concepts"][0],
        equivalent_json(grpc_page.concepts[0].clone())
    );

    let (status, filtered) = get(rest, "/v1/scoped-search?scope=demo&q=calcium");
    assert_eq!(status, 200);
    assert_eq!(filtered["concepts"], json!([]));
    let (status, validation) = get(rest, "/v1/validate?system=loinc&scope=demo&code=SYN-3");
    assert_eq!(status, 200);
    assert_eq!(validation["status"], "outside-scope");
    let checked = grpc
        .validate(terminoxide_transport_grpc::v1::ValidateRequest {
            system: CodeSystem::Loinc as i32,
            code: "SYN-3".into(),
            scope: Some("demo".into()),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(
        checked.status(),
        terminoxide_transport_grpc::v1::ValidationStatus::OutsideScope
    );
    let (status, wrong_version) = get(rest, "/v1/validate?system=loinc&code=SYN-1&version=2.83");
    assert_eq!(status, 404);
    assert_eq!(wrong_version["code"], "version_unavailable");

    for (code, state, expected) in [
        ("SYN-1", "mapped", Some("SYN-2")),
        ("SYN-2", "requires-review", None),
        ("SYN-3", "unmapped", None),
    ] {
        let route = format!(
            "/v1/translate?url=https%3A%2F%2Fexample.test%2Fmap&version=1&system=loinc&source_version=9.99&code={code}"
        );
        let (status, response) = get(rest, &route);
        assert_eq!(status, 200);
        assert_eq!(response["status"], state);
        assert_eq!(response["concept"]["code"].as_str(), expected);
        let translated = grpc
            .translate(terminoxide_transport_grpc::v1::TranslateRequest {
                url: "https://example.test/map".into(),
                version: "1".into(),
                system: CodeSystem::Loinc as i32,
                source_version: "9.99".into(),
                code: code.into(),
                language: None,
            })
            .await
            .unwrap()
            .into_inner();
        assert_eq!(
            translated.status().as_str_name(),
            format!(
                "CLASSIFICATION_STATUS_{}",
                state.replace('-', "_").to_uppercase()
            )
        );
        assert_eq!(
            translated
                .concept
                .as_ref()
                .map(|concept| concept.code.as_str()),
            expected
        );
    }
}

fn make_index(root: &Path) -> std::path::PathBuf {
    let source = root.join("Loinc_9.99.zip");
    let output = root.join("index");
    let mut zip = ZipWriter::new(File::create(&source).unwrap());
    for (name, data) in [
        (
            "LoincTable/Loinc.csv",
            "LOINC_NUM,LONG_COMMON_NAME\nSYN-1,Glucose marker\nSYN-2,Protein marker\nSYN-3,Calcium marker\n",
        ),
        (
            "AccessoryFiles/LinguisticVariants/esMX28LinguisticVariant.csv",
            "LOINC_NUM,LONG_COMMON_NAME,LinguisticVariantDisplayName\nSYN-1,Glucosa sintética,Glucosa de prueba\n",
        ),
        (
            "AccessoryFiles/LinguisticVariants/esAR7LinguisticVariant.csv",
            "LOINC_NUM,LONG_COMMON_NAME,SHORTNAME\nSYN-1,,Glucemia de prueba\n",
        ),
        (
            "AccessoryFiles/LinguisticVariants/esES12LinguisticVariant.csv",
            "LOINC_NUM,LONG_COMMON_NAME,COMPONENT,PROPERTY,TIME_ASPCT,SYSTEM,SCALE_TYP,METHOD_TYP\nSYN-3,,Calcio,Concentración,Puntual,Suero,Cuantitativa,\n",
        ),
    ] {
        zip.start_file(name, SimpleFileOptions::default()).unwrap();
        zip.write_all(data.as_bytes()).unwrap();
    }
    zip.finish().unwrap();

    let result = Command::new(env!("CARGO_BIN_EXE_terminoxide"))
        .args(["build", "--source", "loinc", "--input"])
        .arg(&source)
        .arg("--index")
        .arg(&output)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    output
}

struct RunningServer {
    child: Child,
    rest: Option<SocketAddr>,
    grpc: Option<SocketAddr>,
    admin: Option<SocketAddr>,
}

impl RunningServer {
    fn start(index: &Path, rest: bool, grpc: bool) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_terminoxide"));
        command.arg("serve").arg("--index").arg(index);
        Self::spawn(command, rest, grpc, false)
    }

    fn start_managed(root: &Path) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_terminoxide"));
        command
            .args(["serve", "--data-dir"])
            .arg(root)
            .args(["--admin-bind", "127.0.0.1:0"])
            .env("TERMINOXIDE_ADMIN_TOKEN", IMPORT_TOKEN);
        Self::spawn(command, true, true, true)
    }

    fn spawn(mut command: Command, rest: bool, grpc: bool, admin: bool) -> Self {
        command
            .args(["--rest-bind", "127.0.0.1:0", "--grpc-bind", "127.0.0.1:0"])
            .stdout(Stdio::piped());
        if !rest {
            command.arg("--no-rest");
        }
        if !grpc {
            command.arg("--no-grpc");
        }
        let mut child = command.spawn().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (send, receive) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if send.send(line).is_err() {
                    break;
                }
            }
        });
        let mut running = Self {
            child,
            rest: None,
            grpc: None,
            admin: None,
        };
        for _ in 0..usize::from(rest) + usize::from(grpc) + usize::from(admin) {
            let line = receive.recv_timeout(Duration::from_secs(10)).unwrap();
            let (protocol, address) = line.split_once(" listening on http://").unwrap();
            match protocol {
                "REST" => running.rest = Some(address.parse().unwrap()),
                "gRPC" => running.grpc = Some(address.parse().unwrap()),
                "Admin" => running.admin = Some(address.parse().unwrap()),
                _ => panic!("unexpected listener: {line}"),
            }
        }
        assert_eq!(running.rest.is_some(), rest);
        assert_eq!(running.grpc.is_some(), grpc);
        assert_eq!(running.admin.is_some(), admin);
        running
    }
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn get(address: SocketAddr, path: &str) -> (u16, Value) {
    request(address, "GET", path, None, "")
}

fn request(
    address: SocketAddr,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: impl AsRef<[u8]>,
) -> (u16, Value) {
    let body = body.as_ref();
    let mut conn = TcpStream::connect_timeout(&address, Duration::from_secs(5)).unwrap();
    conn.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    write!(
        conn,
        "{method} {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\nContent-Length: {}\r\n",
        body.len(),
    )
    .unwrap();
    if let Some(token) = token {
        write!(conn, "Authorization: Bearer {token}\r\n").unwrap();
    }
    conn.write_all(b"\r\n").unwrap();
    conn.write_all(body).unwrap();
    let mut response = String::new();
    conn.read_to_string(&mut response).unwrap();
    let (header, body) = response.split_once("\r\n\r\n").unwrap();
    let status = header.split_whitespace().nth(1).unwrap().parse().unwrap();
    (status, serde_json::from_str(body).unwrap())
}

fn equivalent_json(concept: Concept) -> Value {
    assert_eq!(concept.system, CodeSystem::Loinc as i32);
    json!({
        "system": "loinc",
        "code": concept.code,
        "display": concept.display,
        "display_language": concept.display_language,
        "designations": concept.designations.into_iter()
            .map(|term| json!({"value": term.value, "language": term.language}))
            .collect::<Vec<_>>(),
    })
}

async fn grpc_client(address: SocketAddr) -> TerminologyServiceClient<tonic::transport::Channel> {
    let channel = Endpoint::from_shared(format!("http://{address}"))
        .unwrap()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(5))
        .connect()
        .await
        .unwrap();
    TerminologyServiceClient::new(channel)
}

fn lookup(code: &str, language: Option<&str>) -> LookupRequest {
    LookupRequest {
        system: CodeSystem::Loinc.into(),
        code: code.into(),
        language: language.map(str::to_owned),
        version: None,
    }
}

#[tokio::test]
async fn both_transports_match_and_localize_with_explicit_fallback() {
    let dir = tempdir().unwrap();
    let index = make_index(dir.path());
    let server = RunningServer::start(&index, true, true);
    let rest = server.rest.unwrap();
    let mut grpc = grpc_client(server.grpc.unwrap()).await;

    for (term, language, display) in [
        ("glucosa", "es", "Glucosa de prueba"),
        ("glucemia", "es-AR", "Glucemia de prueba"),
        ("glucose", "en", "Glucose marker"),
    ] {
        let (status, body) = get(
            rest,
            &format!("/v1/search?q={term}&language={language}&limit=3"),
        );
        assert_eq!(status, 200);
        let response = grpc
            .search(SearchRequest {
                query: term.into(),
                system: CodeSystem::Loinc.into(),
                limit: Some(3),
                language: Some(language.into()),
            })
            .await
            .unwrap()
            .into_inner();
        let grpc_concepts: Vec<_> = response.concepts.into_iter().map(equivalent_json).collect();
        assert_eq!(body, json!({"concepts": grpc_concepts}));
        assert_eq!(body["concepts"][0]["display"], display);
    }

    let (status, body) = get(rest, "/v1/lookup?system=loinc&code=SYN-2&language=es-419");
    assert_eq!(status, 200);
    let response = grpc
        .lookup(lookup("SYN-2", Some("es-419")))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(
        body,
        json!({"concept": equivalent_json(response.concept.unwrap())})
    );
    assert_eq!(body["concept"]["display_language"], "en");

    let (status, body) = get(rest, "/v1/lookup?system=loinc&code=SYN-3&language=es-419");
    assert_eq!(status, 200);
    let response = grpc
        .lookup(lookup("SYN-3", Some("es-419")))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(
        body,
        json!({"concept": equivalent_json(response.concept.unwrap())})
    );
    assert_eq!(body["concept"]["display_language"], "es-ES");
    assert_eq!(
        body["concept"]["display"],
        "Calcio:Concentración:Puntual:Suero:Cuantitativa"
    );

    let (status, body) = get(rest, "/v1/lookup?system=loinc&code=missing");
    assert_eq!(status, 404);
    assert_eq!(body["code"], "not_found");
    assert_eq!(
        grpc.lookup(lookup("missing", None))
            .await
            .unwrap_err()
            .code(),
        Code::NotFound
    );

    let (status, body) = get(rest, "/v1/lookup?system=loinc&code=SYN-1&version=9.99");
    assert_eq!(status, 200);
    let pinned = grpc
        .lookup(LookupRequest {
            version: Some("9.99".into()),
            ..lookup("SYN-1", None)
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(body["concept"], equivalent_json(pinned.concept.unwrap()));

    let (status, body) = get(rest, "/v1/lookup?system=loinc&code=SYN-1&version=2.83");
    assert_eq!(status, 404);
    assert_eq!(body["code"], "version_unavailable");
    let error = grpc
        .lookup(LookupRequest {
            version: Some("2.83".into()),
            ..lookup("SYN-1", None)
        })
        .await
        .unwrap_err();
    assert_eq!(error.code(), Code::NotFound);
    assert_eq!(error.message(), "the requested release is not loaded");

    let (status, body) = get(rest, "/v1/search?q=glucosa&limit=0");
    assert_eq!(status, 400);
    assert_eq!(body["code"], "invalid_argument");
    assert_eq!(
        grpc.search(SearchRequest {
            query: "glucosa".into(),
            limit: Some(0),
            ..Default::default()
        })
        .await
        .unwrap_err()
        .code(),
        Code::InvalidArgument,
    );
}

#[tokio::test]
async fn each_listener_can_run_on_its_own() {
    let dir = tempdir().unwrap();
    let index = make_index(dir.path());
    {
        let server = RunningServer::start(&index, true, false);
        assert_eq!(
            get(server.rest.unwrap(), "/v1/lookup?system=loinc&code=SYN-1").0,
            200
        );
    }
    let server = RunningServer::start(&index, false, true);
    let mut grpc = grpc_client(server.grpc.unwrap()).await;
    assert_eq!(
        grpc.lookup(lookup("SYN-1", None))
            .await
            .unwrap()
            .into_inner()
            .concept
            .unwrap()
            .display_language,
        "en"
    );
}
