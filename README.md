![Terminoxide banner with the R and pulse logo](assets/banner.svg)

# Terminoxide

*Typo-tolerant clinical terminology engine in Rust.*

[![License Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-0D9488)](LICENSE)
[![Language Rust](https://img.shields.io/badge/language-Rust-EA580C?logo=rust&logoColor=white)](https://www.rust-lang.org/)
[![Transport REST](https://img.shields.io/badge/transport-REST-0D9488)](#architecture)
[![Transport gRPC](https://img.shields.io/badge/transport-gRPC-0D9488)](proto/terminology.proto)
[![Data Bring Your Own](https://img.shields.io/badge/data-BYO-0B1120)](#data-and-licensing)

Terminoxide builds a memory-mapped index for LOINC®, SNOMED CT® RF2, ICD-10, and ICD-11 MMS. It serves typo-tolerant searches in English and Spanish, version-pinned code lookups, scoped search, validation, and code mapping over REST and gRPC. Import SNOMED CT semantic tables for historical associations, Argentine medicine details, and RF2-based ICD-10 classification.

[Project site](https://barrionuevo-agustin.github.io/terminoxide/) · [Latest benchmarks](#benchmarks) · [Official logo](assets/logo.svg) · [Brand kit](assets/brand/README.md)

## Quickstart

With a stable Rust toolchain installed, run these commands from the repository root.

~~~sh
cargo check --workspace
cargo run -p terminoxide-cli -- --help
cargo run -p terminoxide-cli -- build --help
cargo run -p terminoxide-cli -- reindex --help
cargo run -p terminoxide-cli -- serve --help
~~~

Cargo generates the gRPC bindings from [the v1 schema](proto/terminology.proto) using a vendored `protoc`.

### Build a LOINC index

~~~sh
cargo run --release -p terminoxide-cli -- build --source loinc --input ./releases/Loinc_2.83.zip --index ./target/loinc-index
~~~

Supply a local release ZIP, a primary `Loinc.csv`, or an unpacked release directory. Terminoxide streams the primary table and writes the index to a new directory. Its `manifest.json` records the source filename and concept count. Use a conventionally named `Loinc_<version>.zip` to record the release version for version-pinned queries. For Spanish, build from the LOINC 2.83 ZIP or an unpacked copy with `AccessoryFiles/LinguisticVariants`. The build imports the official Spanish variants for Mexico, Argentina, and Spain and uses translated LOINC axes when a variant has no display, long, or short name.

The `TerminologyEngine` Rust API opens the index in read-only mode. Use `lookup` for exact codes, `search_exact` for whole terms and designations, and `search` for ranked results. Format 1 indexes still support lookup and exact search. To enable ranked search on existing data, use `TerminologyEngine::reindex` with a new destination directory.

### Build a combined SNOMED CT and LOINC index

~~~sh
cargo run --release -p terminoxide-cli -- build --source snomed-ct \
  --input ./releases/SnomedCT_Argentina-EditionRelease_PRODUCTION_20250820T120000Z.zip \
  --expect-snomed-version 2025-08-20 --loinc-input ./releases/Loinc_2.83.zip \
  --index ./target/combined-index
~~~

Supply a complete RF2 Snapshot edition ZIP or its unpacked directory with the Concept, Description, and Language Reference Set tables. The importer indexes active concepts and active English and Spanish names. An Argentine national edition brings the base content in its Snapshot. Use the complete edition package for this workflow. The optional `--expect-snomed-version` flag checks the effective date before ingestion. Omit `--loinc-input` to build a SNOMED CT index on its own. The combined manifest records the release and count for each source.

### Add ICD-10 and ICD-11 MMS to an existing index

~~~sh
cargo run --release -p terminoxide-cli -- build --source icd-10 \
  --input ./releases/icd10-2016-who-tabular-es-deis-2026-08-complete.json \
  --base-index ./target/combined-index --index ./target/combined-cie10-index

cargo run --release -p terminoxide-cli -- build --source icd-11 \
  --input ./releases/icd11-mms-2026-01-es-complete.json \
  --base-index ./target/combined-cie10-index --index ./target/combined-cie11-index
~~~

Supply a local FHIR R4 `CodeSystem` JSON with a release version, `content: complete`, and the codes and displays. Use canonical `http://hl7.org/fhir/sid/icd-10` for ICD-10 and `http://id.who.int/icd/release/11/mms` for ICD-11 MMS. Set the resource language to `es` for a Spanish edition. The command creates a new snapshot at `--index`. Omit `--base-index` to build a standalone index.

### Add semantic data and scopes

Create `scopes.json` as a JSON array with a scope ID, system, release version, and membership definition. This example includes the root and its inferred descendants.

~~~json
[
  {
    "id": "conditions",
    "system": "snomed-ct",
    "version": "2025-08-20",
    "members": { "type": "descendants", "root": 404684003, "include_root": true }
  }
]
~~~

~~~sh
cargo run --release -p terminoxide-cli -- reindex \
  --from-index ./target/combined-cie11-index \
  --snomed-input ./releases/SnomedCT_Argentina-EditionRelease_PRODUCTION_20250820T120000Z.zip \
  --scopes ./scopes.json --index ./target/semantic-index
~~~

Use the same complete RF2 Snapshot used to build the text index. Terminoxide memory-maps the imported semantic tables as part of the new snapshot. The current index format is v7. The engine reads formats v1 through v7, and `reindex --from-index … --index …` writes the current format to a new directory. To roll back, restart `serve` with the previous index path.

Use `{"type":"refset","refset":331101000221109}` for RF2 membership or `{"type":"codes","codes":["5A11"]}` for explicit membership with the corresponding system and release. Pass `--snomed-input` when materializing RF2 refsets or descendant scopes.

Pass `--value-set` to import a FHIR R4 ValueSet whose `compose.include` explicitly lists codes for one system and release. Use the ValueSet's canonical URL as its scope ID. Scope inputs replace the snapshot's scope definitions. Pass `--concept-map` to import an active FHIR R4 ConceptMap with one directional release pair. A map replaces an existing one with the same canonical URL and map version. Repeat either FHIR flag to import multiple files.

### Serve REST and gRPC

~~~sh
cargo run --release -p terminoxide-cli -- serve --index ./target/loinc-index --rest-bind 127.0.0.1:8080 --grpc-bind 127.0.0.1:50051
~~~

Both transports are enabled by default. Pass `--no-rest` or `--no-grpc` to run a single listener.

~~~sh
curl 'http://127.0.0.1:8080/v1/search?query=glucosa&system=loinc&language=es-419&limit=5'
curl 'http://127.0.0.1:8080/v1/lookup?system=loinc&code=2345-7&version=2.83&language=en'
grpcurl -plaintext -import-path proto -proto terminology.proto -d '{"query":"glucosa","system":"CODE_SYSTEM_LOINC","language":"es-419","limit":5}' 127.0.0.1:50051 terminoxide.v1.TerminologyService/Search
~~~

Search matches indexed terms in both languages. For a combined index, pass `system=snomed-ct`, `system=loinc`, `system=icd-10`, or `system=icd-11` to filter before ranking. Omit the system in REST search or use `CODE_SYSTEM_UNSPECIFIED` in gRPC search to query all loaded systems. Lookups require a system and code, and accept `version` to require an exact release. When the requested release is unavailable, REST returns HTTP 404 with `version_unavailable` and gRPC returns `NOT_FOUND`.

For search and lookup, the optional `language` parameter controls the primary display and defaults to `en`. With `es` or `es-419`, LOINC prefers Mexico, Argentina, then Spain. For the Argentine SNOMED CT Snapshot, Terminoxide prioritizes preferred Spanish descriptions from the Argentine module, then preferred descriptions from the Spanish language reference set. ICD-10 and ICD-11 MMS use the edition's display when the requested translation is unavailable. Use `display_language` to identify the language returned by REST or gRPC.

| REST endpoint | gRPC method | Result |
| --- | --- | --- |
| `/v1/search` | `Search` | Rank terms by exact, prefix, and fuzzy matches, with an optional system filter. |
| `/v1/lookup` | `Lookup` | Resolve a code in a system, optionally requiring its exact release. |
| `/v1/scoped-search` | `ScopedSearch` | Search within a scope, with optional offset and exact total. |
| `/v1/validate` | `Validate` | Validate a code against its release, optional scope, and optional display. |
| `/v1/snomed/status` | `SnomedStatus` | Return active status and historical associations for a SNOMED CT code. |
| `/v1/snomed/medicine` | `MedicineDetails` | Resolve Argentine commercial medicine relationships, quantities, units, and missing fields. |
| `/v1/snomed/classify-icd10` | `ClassifyIcd10` | Return an exact ICD-10 target when RF2 rules allow it, with rule evidence. |
| `/v1/translate` | `Translate` | Resolve a directional ConceptMap by canonical URL, map version, and source release. |

With the semantic index and the `conditions` scope from the example above, start `serve` using `--index ./target/semantic-index` and try these requests.

~~~sh
curl 'http://127.0.0.1:8080/v1/scoped-search?scope=conditions&query=diabtes&version=2025-08-20&language=es-AR&limit=5&include_total=true'
curl 'http://127.0.0.1:8080/v1/validate?system=snomed-ct&code=73211009&scope=conditions&version=2025-08-20'
~~~

Use `offset` to page through scoped results. Omit the query to list members of a scope. The three `/v1/snomed/` endpoints use the imported RF2 semantic tables and default to `es-AR` for their display language.

ConceptMap translation returns a target code for an unconditional `equal` or `equivalent` mapping to a single loaded target. Conditional, ambiguous, or inexact mappings return `requires-review`.

Medicine details preserve independently available values and units in `package_details` and the ingredient quantity details. `components` describes products in a multicomponent pack by RF2 relationship group. An ambiguous pack size or ingredient strength leaves the corresponding value unset.

Scoped search leaves the result empty when a query exactly names a concept in the same code system and neither an exact match nor a prefix belongs to the scope. Other misspellings can return suggestions from the selected scope.

Within scoped prefix and one-edit correction tiers, SNOMED CT ranks broader concepts using their direct inferred subtype count, with shorter preferred labels and the canonical code as tie breakers.

### Import editions over HTTP

Set `TERMINOXIDE_ADMIN_TOKEN` to a secret of at least 32 visible ASCII characters. Mount a persistent local filesystem for `--data-dir`. The admin listener defaults to loopback. Use a private HTTPS proxy if another host needs to access it.

~~~sh
terminoxide serve --data-dir /var/lib/terminoxide
curl --fail-with-body --data-binary @Loinc_2.83.zip \
  -H "Authorization: Bearer $TERMINOXIDE_ADMIN_TOKEN" \
  'http://127.0.0.1:8081/v1/admin/imports/loinc?filename=Loinc_2.83.zip&expected_version=2.83'
~~~

Send the original file as the request body. Use the complete RF2 Snapshot ZIP for `snomed-ct`, a release ZIP or CSV for `loinc`, and a complete FHIR R4 CodeSystem JSON for `icd-10` or `icd-11` MMS. The filename is used to identify the release for LOINC ZIPs.

The upload returns HTTP 202 and a `Location` header. Send an authenticated GET to that location for the phase, `upload_ms`, `build_ms`, `index_bytes`, and the manifest. Use `GET /v1/admin/editions` to see the active manifest. Terminoxide builds the index in a child process to release its indexing memory before activation. A successful build activates the new snapshot for REST and gRPC and retains the other terminology editions. A failed build keeps the previous snapshot active.

The volume stores original files and completed snapshots across process restarts. Allow space for both an active and a new snapshot during import. Each volume supports one Terminoxide process; each process accepts one import at a time. Use `--max-upload-bytes` to change the 2 GiB upload limit.

To store a LOINC Ontology RF2 extension for separate validation, upload its ZIP
to the private admin listener.

~~~sh
curl --fail-with-body --data-binary @Ontology.zip \
  -H "Authorization: Bearer $TERMINOXIDE_ADMIN_TOKEN" \
  'http://127.0.0.1:8081/v1/admin/releases/loinc-ontology?filename=Ontology.zip&version=2.83'
~~~

The response includes the uploaded byte count, upload time in milliseconds and
SHA-256. Terminoxide stores the archive and `receipt.json` in
`<data-dir>/releases/loinc-ontology/<version>/`. Existing versions are protected
against replacement. Search continues on the current index.

To include the stored extension in a SNOMED CT import, append
`&ontology_version=2.83` to the SNOMED CT upload URL. Terminoxide keeps the
base edition's rows for shared International component IDs and builds the
combined snapshot in the managed import worker. The worker uses local scratch
files for the RF2 joins. On Linux it runs at reduced CPU priority. Under a
cgroup v2 memory limit, the server can stop it to leave memory for queries.
A failed construction leaves the previous index available.

### Rebuild a pinned snapshot

`benchmarks/build_snapshot.py` takes a local JSON recipe and a release build of `terminoxide`. Give the recipe a `releases` object with entries for `snomed-ct`, `loinc`, `icd-10`, and `icd-11`. Each entry specifies `file`, `version`, and `sha256`. Use a conventionally named LOINC ZIP so the manifest records its pinned version. The optional `scopes` input is one object with `file` and `sha256`. The optional `value_sets` and `concept_maps` inputs are arrays of those objects. Paths resolve relative to the recipe file.

~~~sh
cargo build --locked --release -p terminoxide-cli
python benchmarks/build_snapshot.py --recipe ./recipe.json \
  --terminoxide ./target/release/terminoxide --output ./target/pinned-index
~~~

On Windows, pass `./target/release/terminoxide.exe` as the executable. The script checks every input before ingestion, verifies the release identities against the manifest, and publishes to a new output directory. The snapshot includes `provenance.json` with the input, executable, and index-manifest checksums.

## Benchmarks

On December 28, 2026, the v7 index contained **589,568 concepts** across the four terminologies. In the local sequential benchmark, all **21 search profiles** had p95 latency below **1 ms** on both REST and gRPC. Peak resident memory was **31.97 MB**, and the index occupied **298.17 MB** on disk.

| Unfiltered search, Latin American Spanish | REST p95 (ms) | gRPC p95 (ms) |
| --- | ---: | ---: |
| Exact label | 0.4666 | 0.5028 |
| Prefix | 0.2700 | 0.3359 |
| Typo | 0.3068 | 0.3885 |

The [v7 report](ROADMAP.md#validación-del-índice-v7) records the release editions, test conditions, semantic operations, and concurrent runs. The [Snowstorm comparison](ROADMAP.md#comparación-con-snowstorm-de-producción) comes from an earlier run using different network and workload conditions.

## Architecture

The build command reads the source tables sequentially and writes one index. It joins RF2 concepts and descriptions during ingestion. The serve command opens the index read-only and shares one `Arc<TerminologyEngine>` between the Axum and Tonic listeners, with no application-level lock around queries.

~~~mermaid
flowchart LR
    subgraph build["Build · terminoxide build"]
        direction LR
        releases["Local terminology releases"] --> parsers["parsers"]
        parsers --> model["core-model"]
        model --> writer["index-engine builder"]
    end
    writer --> index[("Immutable on-disk index")]
    index --> engine

    subgraph serve["Serve · terminoxide serve"]
        direction LR
        engine["Shared TerminologyEngine · mmap"]
        rest["transport-rest · Axum"] --> engine
        grpc["transport-grpc · Tonic"] --> engine
    end

    http["REST / JSON client"] --> rest
    rpc["gRPC / Protobuf client"] --> grpc
~~~

Search folds accents and normalizes case during indexing and querying. It returns whole-term matches first, then prefixes of terms or designations, and finally fuzzy matches. The fuzzy stage requires each query token to match. Tokens of up to 3 characters require an exact token match, 4–6 allow one edit, and 7 or more allow two. Adjacent transpositions count as one edit. Fuzzy results with fewer edits rank higher. Ties within a stage use the canonical code key.

## Data and licensing

Bring your own data (BYOD). Terminology releases are supplied by the operator and stay outside the repository. Obtain each release through its provider and use it under the applicable terms.

The source code is licensed under [Apache 2.0](LICENSE). See [NOTICE](NOTICE) for terminology rights, trademarks, and official licensing links.
