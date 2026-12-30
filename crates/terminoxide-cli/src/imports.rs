use std::{
    fs::{self, File, OpenOptions},
    io::{self, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    body::Body,
    extract::{Path as RequestPath, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use terminoxide_core_model::CodeSystem;
use terminoxide_index_engine::{
    ActiveIndex, IndexManifest, IndexSource, TerminologyEngine, build_bounded_snomed_index,
    build_release_index,
};
use terminoxide_parsers::{
    icd::IcdRelease,
    loinc::LoincRelease,
    snomed::{BoundedRelease, SnomedRelease},
};
use tokio::{io::AsyncWriteExt, sync::Semaphore, time::timeout};

use crate::{ServerError, loinc_source};

const ID_PREFIX: &str = "edition-";
const ACTIVE: &str = "active.json";
const STATUS: &str = "status.json";
const UPLOAD_IDLE: Duration = Duration::from_secs(60);

pub struct Imports {
    root: PathBuf,
    token: String,
    max_upload: u64,
    worker: Arc<Semaphore>,
    index: ActiveIndex,
    _lock: File,
}

impl Imports {
    pub fn open(root: &Path, max_upload: u64) -> Result<Arc<Self>, ServerError> {
        let token = std::env::var("TERMINOXIDE_ADMIN_TOKEN")?;
        if token.len() < 32 || !token.bytes().all(|byte| byte.is_ascii_graphic()) {
            return Err(
                "TERMINOXIDE_ADMIN_TOKEN must have at least 32 visible ASCII characters".into(),
            );
        }
        fs::create_dir_all(root.join("imports"))?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(root.join("import.lock"))?;
        lock.try_lock().map_err(|error| {
            io::Error::other(format!("could not lock the import volume: {error}"))
        })?;
        let state = Arc::new(Self {
            root: root.into(),
            token,
            max_upload,
            worker: Arc::new(Semaphore::new(1)),
            index: ActiveIndex::default(),
            _lock: lock,
        });
        let active = state.active_id()?;
        if let Some(id) = &active {
            let engine = TerminologyEngine::open(&state.job(id).join("index"))?;
            state.index.publish(Arc::new(engine));
        }
        for entry in fs::read_dir(root.join("imports"))? {
            let entry = entry?;
            let Some(id) = entry
                .file_name()
                .to_str()
                .filter(|id| valid_id(id))
                .map(str::to_owned)
            else {
                continue;
            };
            let path = entry.path().join(STATUS);
            let Some(mut status) = read_json_if_exists::<ImportStatus>(&path)? else {
                continue;
            };
            if matches!(status.phase, Phase::Building | Phase::Activating) {
                if active.as_ref() == Some(&id) {
                    status.phase = Phase::Completed;
                } else {
                    status.phase = Phase::Failed;
                    status.error =
                        Some("server stopped before activation; submit the release again".into());
                }
                write_json(&path, &status)?;
            }
        }
        Ok(state)
    }

    pub fn index(&self) -> ActiveIndex {
        self.index.clone()
    }

    pub fn routes(self: Arc<Self>) -> Router {
        Router::new()
            .route("/v1/admin/imports/{key}", post(upload).get(status))
            .route("/v1/admin/releases/loinc-ontology", post(stage_ontology))
            .route("/v1/admin/editions", get(editions))
            .with_state(self)
    }

    fn authorize(&self, headers: &HeaderMap) -> Result<(), ApiError> {
        let supplied = headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.as_bytes().strip_prefix(b"Bearer "));
        if supplied.is_some_and(|value| self.token.as_bytes().ct_eq(value).into()) {
            Ok(())
        } else {
            Err(ApiError(StatusCode::UNAUTHORIZED, "invalid bearer token"))
        }
    }

    fn job(&self, id: &str) -> PathBuf {
        self.root.join("imports").join(id)
    }

    fn active_id(&self) -> io::Result<Option<String>> {
        let id = read_json_if_exists::<String>(&self.root.join(ACTIVE))?;
        if id.as_deref().is_some_and(|id| !valid_id(id)) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid active import ID",
            ));
        }
        Ok(id)
    }

    fn build(&self, job: &Path, mut status: ImportStatus) {
        let started = Instant::now();
        let result = self.prepare(job, &mut status, started).and_then(|engine| {
            write_json(&job.join(STATUS), &status)?;
            write_json(&self.root.join(ACTIVE), &status.id)?;
            self.index.publish(Arc::new(engine));
            Ok(())
        });
        match result {
            Ok(()) => status.phase = Phase::Completed,
            Err(error) => {
                status.phase = Phase::Failed;
                status.build_ms.get_or_insert(elapsed_ms(started));
                let mut detail = error.to_string();
                let mut cause = error.source();
                while let Some(error) = cause {
                    detail.push_str(": ");
                    detail.push_str(&error.to_string());
                    cause = error.source();
                }
                status.error = Some(detail);
            }
        }
        if let Err(error) = write_json(&job.join(STATUS), &status) {
            eprintln!("could not record import {}: {error}", status.id);
        }
        let _ = writeln!(
            io::stdout().lock(),
            "Import {} for {} {:?}, build_ms={}",
            status.id,
            status.system.as_str(),
            status.phase,
            status.build_ms.unwrap_or_default()
        );
    }

    fn prepare(
        &self,
        job: &Path,
        status: &mut ImportStatus,
        started: Instant,
    ) -> Result<TerminologyEngine, ServerError> {
        let scratch = tempfile::Builder::new()
            .prefix("scratch-")
            .tempdir_in(job)?;
        let stderr = scratch.path().join("worker.stderr");
        let mut worker = Command::new(std::env::current_exe()?);
        worker
            .arg("import-worker")
            .arg(job)
            .arg("--scratch")
            .arg(scratch.path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(File::create(&stderr)?)
            .env_remove("TERMINOXIDE_ADMIN_TOKEN");
        if let Some(active) = self.active_id()? {
            worker
                .arg("--previous")
                .arg(self.job(&active).join("index"));
        }
        let result = wait_for_builder(worker)?;
        if !result.success() {
            let mut detail = String::new();
            File::open(stderr)?.take(8192).read_to_string(&mut detail)?;
            return Err(format!("indexer exited with {result}: {}", detail.trim()).into());
        }
        let output = job.join("index");
        let engine = TerminologyEngine::open(&output)?;
        status.build_ms = Some(elapsed_ms(started));
        status.index_bytes = Some(directory_bytes(&output)?);
        status.phase = Phase::Activating;
        status.manifest = Some(engine.manifest().clone());
        Ok(engine)
    }
}

/// Run indexing in a child so its allocator and mappings are released before activation.
pub fn build_worker(
    job: &Path,
    previous: Option<&Path>,
    scratch: &Path,
) -> Result<(), ServerError> {
    let status =
        read_json_if_exists::<ImportStatus>(&job.join(STATUS))?.ok_or("missing import metadata")?;
    if !matches!(status.phase, Phase::Building) || !valid_filename(&status.filename, status.system)
    {
        return Err("invalid build request".into());
    }
    #[cfg(target_os = "linux")]
    {
        rustix::process::nice(10)?;
        // Prefer terminating the expendable builder if it reaches the container limit
        // before the supervisor can stop it.
        let _ = fs::write("/proc/self/oom_score_adj", b"500");
    }
    let previous = previous.map(TerminologyEngine::open).transpose()?;
    let previous = previous.as_ref();
    let input = job.join("source").join(&status.filename);
    let output = job.join("index");
    match status.system {
        CodeSystem::SnomedCt => {
            let base = SnomedRelease::open(&input)?;
            let source = IndexSource {
                system: status.system,
                file_name: status.filename.clone(),
                release_version: Some(base.release_version().into()),
            };
            check_version(&source, &status.expected_version)?;
            let mut release = match status.ontology_version {
                Some(version) => {
                    let root = job
                        .parent()
                        .and_then(Path::parent)
                        .ok_or("invalid import path")?;
                    let extension = staged_ontology(root, &version)?;
                    base.with_loinc_ontology(&extension, scratch)?
                }
                None => base,
            };
            let release = BoundedRelease::stage(&mut release, &scratch.join("snapshot.redb"))?;
            build_bounded_snomed_index(
                &output,
                previous,
                source,
                release.concepts()?,
                release
                    .semantic_rows()?
                    .map(|row| row.map_err(io::Error::other)),
                scratch,
            )?
        }
        CodeSystem::Loinc => {
            let mut release = LoincRelease::open(&input)?;
            let source = loinc_source(&release);
            check_version(&source, &status.expected_version)?;
            build_release_index(&output, previous, source, release.concepts()?, None)?
        }
        system @ (CodeSystem::Icd10 | CodeSystem::Icd11) => {
            let release = match system {
                CodeSystem::Icd10 => IcdRelease::open(&input)?,
                _ => IcdRelease::open_mms(&input)?,
            };
            let source = IndexSource {
                system,
                file_name: status.filename.clone(),
                release_version: Some(release.release_version().into()),
            };
            check_version(&source, &status.expected_version)?;
            let concepts = release
                .into_concepts()
                .map(Ok::<_, std::convert::Infallible>);
            build_release_index(&output, previous, source, concepts, None)?
        }
    };
    Ok(())
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Building,
    Activating,
    Completed,
    Failed,
}

#[derive(Clone, Serialize, Deserialize)]
struct ImportStatus {
    id: String,
    system: CodeSystem,
    filename: String,
    expected_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ontology_version: Option<String>,
    phase: Phase,
    upload_bytes: u64,
    upload_ms: u64,
    build_ms: Option<u64>,
    index_bytes: Option<u64>,
    manifest: Option<IndexManifest>,
    error: Option<String>,
}

#[derive(Deserialize)]
struct Upload {
    filename: String,
    expected_version: Option<String>,
    ontology_version: Option<String>,
}

async fn upload(
    State(state): State<Arc<Imports>>,
    RequestPath(system): RequestPath<CodeSystem>,
    headers: HeaderMap,
    Query(request): Query<Upload>,
    body: Body,
) -> Result<Response, ApiError> {
    state.authorize(&headers)?;
    if !valid_filename(&request.filename, system) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "invalid release filename or extension",
        ));
    }
    if request
        .expected_version
        .as_ref()
        .is_some_and(|version| version.trim().is_empty() || version.len() > 128)
    {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "invalid expected_version",
        ));
    }
    if let Some(version) = &request.ontology_version {
        if system != CodeSystem::SnomedCt || !valid_ontology_version(version) {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                "invalid LOINC Ontology version",
            ));
        }
        staged_ontology(&state.root, version).map_err(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                ApiError(
                    StatusCode::BAD_REQUEST,
                    "LOINC Ontology version is not staged",
                )
            } else {
                error.into()
            }
        })?;
    }
    check_upload_length(&headers, state.max_upload)?;
    let permit = state.worker.clone().try_acquire_owned().map_err(|_| {
        ApiError(
            StatusCode::CONFLICT,
            "another release is uploading or building",
        )
    })?;
    let started = Instant::now();
    let job = tempfile::Builder::new()
        .prefix(ID_PREFIX)
        .tempdir_in(state.root.join("imports"))?;
    let source = job.path().join("source");
    tokio::fs::create_dir(&source).await?;
    let bytes = save_upload(
        body,
        &source.join(&request.filename),
        state.max_upload,
        |_| {},
    )
    .await?;
    let id = job
        .path()
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|id| valid_id(id))
        .ok_or_else(|| io::Error::other("could not generate an import ID"))?
        .to_owned();
    let status = ImportStatus {
        id: id.clone(),
        system,
        filename: request.filename,
        expected_version: request.expected_version,
        ontology_version: request.ontology_version,
        phase: Phase::Building,
        upload_bytes: bytes,
        upload_ms: elapsed_ms(started),
        build_ms: None,
        index_bytes: None,
        manifest: None,
        error: None,
    };
    write_json(&job.path().join(STATUS), &status)?;
    let job = job.keep();
    let accepted = status.clone();
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        state.build(&job, status);
    });
    Ok((
        StatusCode::ACCEPTED,
        [(header::LOCATION, format!("/v1/admin/imports/{id}"))],
        Json(accepted),
    )
        .into_response())
}

#[derive(Deserialize)]
struct StageOntology {
    filename: String,
    version: String,
}

#[derive(Deserialize, Serialize)]
struct StagedRelease {
    version: String,
    filename: String,
    upload_bytes: u64,
    upload_ms: u64,
    sha256: String,
}

async fn stage_ontology(
    State(state): State<Arc<Imports>>,
    headers: HeaderMap,
    Query(request): Query<StageOntology>,
    body: Body,
) -> Result<(StatusCode, Json<StagedRelease>), ApiError> {
    state.authorize(&headers)?;
    if !valid_filename(&request.filename, CodeSystem::SnomedCt)
        || !valid_ontology_version(&request.version)
    {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "invalid ZIP filename or version",
        ));
    }
    check_upload_length(&headers, state.max_upload)?;

    let permit = state.worker.clone().try_acquire_owned().map_err(|_| {
        ApiError(
            StatusCode::CONFLICT,
            "another release is uploading or building",
        )
    })?;
    let started = Instant::now();
    let directory = state.root.join("releases").join("loinc-ontology");
    let destination = directory.join(&request.version);
    if tokio::fs::try_exists(&destination).await? {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "release version already stored",
        ));
    }
    tokio::fs::create_dir_all(&directory).await?;
    let staging = tempfile::Builder::new()
        .prefix(".upload-")
        .tempdir_in(&directory)?;
    let archive = staging.path().join(&request.filename);
    let mut sha256 = Sha256::new();
    let bytes = save_upload(body, &archive, state.max_upload, |chunk| {
        sha256.update(chunk)
    })
    .await?;
    let receipt = StagedRelease {
        version: request.version,
        filename: request.filename,
        upload_bytes: bytes,
        upload_ms: elapsed_ms(started),
        sha256: format!("{:x}", sha256.finalize()),
    };

    let receipt = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        if !zip::ZipArchive::new(File::open(archive)?).is_ok_and(|zip| !zip.is_empty()) {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                "invalid or empty ZIP archive",
            ));
        }
        write_json(&staging.path().join("receipt.json"), &receipt)?;
        fs::rename(staging.path(), destination)?;
        sync_directory(&directory);
        Ok(receipt)
    })
    .await
    .map_err(io::Error::other)??;
    Ok((StatusCode::CREATED, Json(receipt)))
}

fn check_upload_length(headers: &HeaderMap, max_upload: u64) -> Result<(), ApiError> {
    if headers
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
        .is_some_and(|bytes| bytes > max_upload)
    {
        return Err(ApiError(
            StatusCode::PAYLOAD_TOO_LARGE,
            "release exceeds the upload limit",
        ));
    }
    Ok(())
}

async fn save_upload(
    body: Body,
    path: &Path,
    max_upload: u64,
    mut on_chunk: impl FnMut(&[u8]),
) -> Result<u64, ApiError> {
    let mut file = tokio::fs::File::create(path).await?;
    let mut stream = body.into_data_stream();
    let mut bytes = 0;
    while let Some(chunk) = timeout(UPLOAD_IDLE, stream.next()).await.map_err(|_| {
        ApiError(
            StatusCode::REQUEST_TIMEOUT,
            "release upload stopped sending data",
        )
    })? {
        let chunk =
            chunk.map_err(|_| ApiError(StatusCode::BAD_REQUEST, "incomplete release upload"))?;
        bytes += chunk.len() as u64;
        if bytes > max_upload {
            return Err(ApiError(
                StatusCode::PAYLOAD_TOO_LARGE,
                "release exceeds the upload limit",
            ));
        }
        file.write_all(&chunk).await?;
        on_chunk(&chunk);
    }
    if bytes == 0 {
        return Err(ApiError(StatusCode::BAD_REQUEST, "empty release upload"));
    }
    file.sync_all().await?;
    Ok(bytes)
}

async fn status(
    State(state): State<Arc<Imports>>,
    RequestPath(id): RequestPath<String>,
    headers: HeaderMap,
) -> Result<Json<ImportStatus>, ApiError> {
    state.authorize(&headers)?;
    if !valid_id(&id) {
        return Err(ApiError(StatusCode::NOT_FOUND, "import not found"));
    }
    let status = read_json_if_exists(&state.job(&id).join(STATUS))?
        .ok_or(ApiError(StatusCode::NOT_FOUND, "import not found"))?;
    Ok(Json(status))
}

async fn editions(
    State(state): State<Arc<Imports>>,
    headers: HeaderMap,
) -> Result<Json<Option<IndexManifest>>, ApiError> {
    state.authorize(&headers)?;
    Ok(Json(
        state
            .index
            .load()
            .ok()
            .map(|engine| engine.manifest().clone()),
    ))
}

fn valid_id(id: &str) -> bool {
    id.len() <= 64
        && id.strip_prefix(ID_PREFIX).is_some_and(|suffix| {
            !suffix.is_empty() && suffix.bytes().all(|byte| byte.is_ascii_alphanumeric())
        })
}

fn valid_ontology_version(version: &str) -> bool {
    version.len() <= 16
        && version.split_once('.').is_some_and(|(major, minor)| {
            [major, minor]
                .iter()
                .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
        })
}

fn staged_ontology(root: &Path, version: &str) -> io::Result<PathBuf> {
    if !valid_ontology_version(version) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid Ontology version",
        ));
    }
    let root = root.join("releases").join("loinc-ontology").join(version);
    let receipt: StagedRelease = read_json_if_exists(&root.join("receipt.json"))?
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "missing Ontology receipt"))?;
    if receipt.version != version || !valid_filename(&receipt.filename, CodeSystem::SnomedCt) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid Ontology receipt",
        ));
    }
    let file = root.join(receipt.filename);
    if fs::metadata(&file)?.len() != receipt.upload_bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Ontology ZIP length changed",
        ));
    }
    Ok(file)
}

fn valid_filename(filename: &str, system: CodeSystem) -> bool {
    let extensions: &[&str] = match system {
        CodeSystem::SnomedCt => &["zip"],
        CodeSystem::Loinc => &["zip", "csv"],
        CodeSystem::Icd10 | CodeSystem::Icd11 => &["json"],
    };
    if filename.len() > 200
        || filename.starts_with('.')
        || !filename.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b' ' | b'(' | b')')
        })
    {
        return false;
    }
    Path::new(filename)
        .extension()
        .and_then(|value| value.to_str())
        .is_some_and(|value| {
            extensions
                .iter()
                .any(|extension| extension.eq_ignore_ascii_case(value))
        })
}

fn check_version(source: &IndexSource, expected: &Option<String>) -> Result<(), ServerError> {
    if let Some(expected) = expected
        && source.release_version.as_ref() != Some(expected)
    {
        let actual = source.release_version.as_deref().unwrap_or("unspecified");
        return Err(format!(
            "expected {} {expected}, found {actual}",
            source.system.as_str()
        )
        .into());
    }
    Ok(())
}

fn elapsed_ms(started: Instant) -> u64 {
    started.elapsed().as_millis() as u64
}

#[cfg(not(target_os = "linux"))]
fn wait_for_builder(mut worker: Command) -> io::Result<std::process::ExitStatus> {
    worker.status()
}

#[cfg(target_os = "linux")]
fn wait_for_builder(mut worker: Command) -> io::Result<std::process::ExitStatus> {
    let mut child = worker.spawn()?;
    let Some((stats, limit)) = import_memory_budget() else {
        return child.wait();
    };
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if let Ok(stats) = fs::read_to_string(&stats) {
            // File pages are reclaimable; only count the memory pressure that can
            // deny allocations to the query process.
            let used: u64 = stats
                .lines()
                .filter_map(|line| {
                    let (kind, bytes) = line.split_once(' ')?;
                    if matches!(kind, "anon" | "kernel" | "shmem") {
                        bytes.parse::<u64>().ok()
                    } else {
                        None
                    }
                })
                .sum();
            if used > limit {
                let _ = child.kill();
                child.wait()?;
                return Err(io::Error::other(
                    "index construction stopped to preserve memory for queries",
                ));
            }
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[cfg(target_os = "linux")]
fn import_memory_budget() -> Option<(PathBuf, u64)> {
    let membership = fs::read_to_string("/proc/self/cgroup").ok()?;
    let relative = membership
        .lines()
        .find_map(|line| line.strip_prefix("0::/"))?;
    let directory = Path::new("/sys/fs/cgroup").join(relative);
    let max = fs::read_to_string(directory.join("memory.max"))
        .ok()?
        .trim()
        .parse::<u64>()
        .ok()?;
    let headroom = (max / 8).max(16 * 1024 * 1024);
    Some((directory.join("memory.stat"), max.saturating_sub(headroom)))
}

fn directory_bytes(path: &Path) -> io::Result<u64> {
    fs::read_dir(path)?.try_fold(0, |total, entry| {
        let entry = entry?;
        let metadata = entry.metadata()?;
        let bytes = if metadata.is_dir() {
            directory_bytes(&entry.path())?
        } else {
            metadata.len()
        };
        Ok(total + bytes)
    })
}

fn read_json_if_exists<T: DeserializeOwned>(path: &Path) -> io::Result<Option<T>> {
    match File::open(path) {
        Ok(file) => serde_json::from_reader(BufReader::new(file))
            .map(Some)
            .map_err(io::Error::other),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn write_json(path: &Path, value: &impl Serialize) -> io::Result<()> {
    let parent = path.parent().unwrap();
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer(&mut file, value)?;
    file.flush()?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|error| error.error)?;
    sync_directory(parent);
    Ok(())
}

fn sync_directory(path: &Path) {
    #[cfg(unix)]
    if let Err(error) = File::open(path).and_then(|directory| directory.sync_all()) {
        eprintln!(
            "could not synchronize metadata directory {}: {error}",
            path.display()
        );
    }
    #[cfg(not(unix))]
    let _ = path;
}

struct ApiError(StatusCode, &'static str);

impl From<io::Error> for ApiError {
    fn from(error: io::Error) -> Self {
        eprintln!("import I/O error: {error}");
        Self(StatusCode::INTERNAL_SERVER_ERROR, "import storage error")
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(serde_json::json!({ "message": self.1 }))).into_response()
    }
}
