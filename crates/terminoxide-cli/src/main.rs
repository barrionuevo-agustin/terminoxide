use std::{
    convert::Infallible,
    error::Error,
    io,
    net::SocketAddr,
    path::{Path, PathBuf},
    process::ExitCode,
};

use clap::{Parser, Subcommand, ValueEnum};
use terminoxide_core_model::CodeSystem;
use terminoxide_index_engine::{
    IndexManifest, IndexSource, TerminologyEngine, build_combined_index, build_index,
};
use terminoxide_parsers::{icd::IcdRelease, loinc::LoincRelease, snomed::SnomedRelease};

mod imports;
mod serve;

type ServerError = Box<dyn Error + Send + Sync>;

#[derive(Parser)]
#[command(
    name = "terminoxide",
    version,
    about = "Sub-millisecond, typo-tolerant clinical terminology engine in Rust."
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Build an index from a local terminology release.
    Build {
        /// Source terminology.
        #[arg(long, value_enum)]
        source: Source,

        /// Path to an RF2 Snapshot, a LOINC release, or a FHIR ICD CodeSystem.
        #[arg(long)]
        input: PathBuf,

        /// Add a LOINC release when building a SNOMED CT index.
        #[arg(long)]
        loinc_input: Option<PathBuf>,

        /// Require this SNOMED CT effective date (YYYY-MM-DD) before building.
        #[arg(long)]
        expect_snomed_version: Option<String>,

        /// Existing index to extend with a release of ICD-10 or ICD-11 MMS.
        #[arg(long)]
        base_index: Option<PathBuf>,

        /// Output directory for the new index.
        #[arg(long)]
        index: PathBuf,
    },
    /// Rebuild an existing index in the current format.
    Reindex {
        /// Read-only source index directory.
        #[arg(long)]
        from_index: PathBuf,
        /// Import semantic tables from the same complete RF2 Snapshot as the indexed terms.
        #[arg(long)]
        snomed_input: Option<PathBuf>,
        /// JSON array of version-pinned terminology scopes to materialize.
        #[arg(long)]
        scopes: Option<PathBuf>,
        /// Explicit, version-pinned FHIR ValueSet JSON. Repeat to import several.
        #[arg(long = "value-set")]
        value_sets: Vec<PathBuf>,
        /// Explicit, version-pinned FHIR R4 ConceptMap JSON. Repeat to import several.
        #[arg(long = "concept-map")]
        concept_maps: Vec<PathBuf>,
        /// Output directory for the new index.
        #[arg(long)]
        index: PathBuf,
    },
    /// Open an index and serve REST and gRPC queries.
    Serve {
        /// Path to the generated index directory.
        #[arg(
            long,
            required_unless_present = "data_dir",
            conflicts_with = "data_dir"
        )]
        index: Option<PathBuf>,

        /// Local volume for uploaded editions and generated indexes.
        #[arg(long)]
        data_dir: Option<PathBuf>,

        /// Administrative HTTP listener in managed mode.
        #[arg(long, default_value = "127.0.0.1:8081")]
        admin_bind: SocketAddr,

        /// Maximum bytes accepted per release upload.
        #[arg(long, default_value_t = 2_147_483_648, value_parser = clap::value_parser!(u64).range(1..))]
        max_upload_bytes: u64,

        /// REST listener address.
        #[arg(long, default_value = "127.0.0.1:8080")]
        rest_bind: SocketAddr,

        /// gRPC listener address.
        #[arg(long, default_value = "127.0.0.1:50051")]
        grpc_bind: SocketAddr,

        /// Disable the REST listener.
        #[arg(long, conflicts_with = "no_grpc")]
        no_rest: bool,

        /// Disable the gRPC listener.
        #[arg(long)]
        no_grpc: bool,
    },
    #[command(hide = true)]
    ImportWorker {
        job: PathBuf,
        #[arg(long)]
        previous: Option<PathBuf>,
        #[arg(long)]
        scratch: PathBuf,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum Source {
    SnomedCt,
    Loinc,
    #[value(name = "icd-10")]
    Icd10,
    #[value(name = "icd-11")]
    Icd11,
}

impl From<Source> for CodeSystem {
    fn from(source: Source) -> Self {
        match source {
            Source::SnomedCt => Self::SnomedCt,
            Source::Loinc => Self::Loinc,
            Source::Icd10 => Self::Icd10,
            Source::Icd11 => Self::Icd11,
        }
    }
}

fn main() -> ExitCode {
    if let Err(error) = run(Cli::parse().command) {
        eprintln!("error: {error}");
        let mut cause = error.source();
        while let Some(error) = cause {
            eprintln!("  caused by: {error}");
            cause = error.source();
        }
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

fn run(command: Command) -> Result<(), ServerError> {
    match command {
        Command::Build {
            source: Source::Loinc,
            input,
            index,
            loinc_input: None,
            expect_snomed_version: None,
            base_index: None,
        } => {
            let mut release = LoincRelease::open(&input)?;
            let source = loinc_source(&release);
            let manifest = build_index(&index, source, release.concepts()?)?;
            let release = manifest
                .source
                .release_version
                .as_deref()
                .unwrap_or("unspecified");
            println!(
                "Indexed {} LOINC concepts (release {}) in {}",
                manifest.concept_count,
                release,
                index.display()
            );
            Ok(())
        }
        Command::Build {
            source: Source::SnomedCt,
            input,
            loinc_input,
            expect_snomed_version,
            base_index: None,
            index,
        } => {
            let mut snomed = SnomedRelease::open(&input)?;
            let version = snomed.release_version();
            if let Some(expected) = expect_snomed_version
                && expected != version
            {
                return Err(format!("expected SNOMED CT {expected}, found {version}").into());
            }
            let source = IndexSource {
                system: CodeSystem::SnomedCt,
                file_name: snomed.file_name().to_owned(),
                release_version: Some(version.to_owned()),
            };
            let manifest = if let Some(input) = loinc_input {
                let mut loinc = LoincRelease::open(&input)?;
                let sources = vec![source, loinc_source(&loinc)];
                let concepts = snomed
                    .concepts()?
                    .map(|entry| entry.map_err(io::Error::other))
                    .chain(
                        loinc
                            .concepts()?
                            .map(|entry| entry.map_err(io::Error::other)),
                    );
                build_combined_index(&index, sources, concepts)?
            } else {
                build_index(&index, source, snomed.concepts()?)?
            };
            print_indexed_sources(&manifest, &index);
            Ok(())
        }
        Command::Build {
            source: edition @ (Source::Icd10 | Source::Icd11),
            input,
            index,
            loinc_input: None,
            expect_snomed_version: None,
            base_index,
        } => {
            let release = if matches!(edition, Source::Icd10) {
                IcdRelease::open(&input)?
            } else {
                IcdRelease::open_mms(&input)?
            };
            let source = IndexSource {
                system: CodeSystem::from(edition),
                file_name: release.file_name().to_owned(),
                release_version: Some(release.release_version().to_owned()),
            };
            let concepts = release.into_concepts();
            let manifest = if let Some(base) = base_index {
                TerminologyEngine::open(&base)?.extend_index(&index, source, concepts)?
            } else {
                build_index(&index, source, concepts.map(Ok::<_, Infallible>))?
            };
            print_indexed_sources(&manifest, &index);
            Ok(())
        }
        Command::Build { .. } => Err(
            "--loinc-input and --expect-snomed-version require --source snomed-ct. --base-index requires --source icd-10 or --source icd-11.".into()
        ),
        Command::Reindex { from_index, snomed_input, scopes, value_sets, concept_maps, index } => {
            let engine = TerminologyEngine::open(&from_index)?;
            let mut scopes: Option<Vec<terminoxide_index_engine::ScopeDefinition>> = scopes.map(|file| {
                let file = std::fs::File::open(file)?;
                serde_json::from_reader(std::io::BufReader::new(file)).map_err(io::Error::other)
            }).transpose()?;
            for path in value_sets {
                let reader = io::BufReader::new(std::fs::File::open(path)?);
                let value_set = terminoxide_index_engine::ScopeDefinition::from_fhir(reader)?;
                scopes.get_or_insert_with(Vec::new).push(value_set);
            }
            let maps = concept_maps.into_iter().map(|path| {
                let reader = io::BufReader::new(std::fs::File::open(path)?);
                terminoxide_index_engine::ConceptMap::from_fhir(reader)
            }).collect::<Result<Vec<_>, _>>()?;
            let manifest = if let Some(input) = snomed_input {
                let mut release = SnomedRelease::open(&input)?;
                let snapshot = release.semantics()?;
                engine.reindex_with_assets(&index, Some((release.file_name(), snapshot)), scopes, maps)?
            } else {
                engine.reindex_with_assets(&index, None, scopes, maps)?
            };
            print_indexed_sources(&manifest, &index);
            Ok(())
        }
        Command::Serve {
            index,
            data_dir,
            admin_bind,
            max_upload_bytes,
            rest_bind,
            grpc_bind,
            no_rest,
            no_grpc,
        } => {
            let (index, admin) = if let Some(data_dir) = data_dir {
                let imports = imports::Imports::open(&data_dir, max_upload_bytes)?;
                (imports.index(), Some((admin_bind, imports.routes())))
            } else {
                let engine = TerminologyEngine::open(&index.expect("CLI requires an index or data directory"))?;
                (std::sync::Arc::new(engine).into(), None)
            };
            tokio::runtime::Runtime::new()?.block_on(serve::run(
                index,
                (!no_rest).then_some(rest_bind),
                (!no_grpc).then_some(grpc_bind),
                admin,
            ))
        }
        Command::ImportWorker { job, previous, scratch } => {
            imports::build_worker(&job, previous.as_deref(), &scratch)
        }
    }
}

fn loinc_source(release: &LoincRelease) -> IndexSource {
    IndexSource {
        system: CodeSystem::Loinc,
        file_name: release.file_name().to_owned(),
        release_version: release.release_version().map(str::to_owned),
    }
}

fn print_indexed_sources(manifest: &IndexManifest, index: &Path) {
    for entry in &manifest.sources {
        println!(
            "Indexed {} {} concepts (release {}) in {}",
            entry.concept_count,
            entry.source.system.as_str(),
            entry
                .source
                .release_version
                .as_deref()
                .unwrap_or("unspecified"),
            index.display(),
        );
    }
}
