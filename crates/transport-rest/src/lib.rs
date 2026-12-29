//! REST transport for terminology queries.

use std::{future::Future, io};

use axum::{
    Json, Router,
    extract::{Query, State, rejection::QueryRejection},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
};
use serde::Serialize;
use terminoxide_index_engine::{
    ActiveIndex,
    api::{self, LookupRequest, LookupResponse, QueryError, SearchRequest, SearchResponse},
};
use tokio::net::TcpListener;

pub async fn serve(
    listener: TcpListener,
    engine: impl Into<ActiveIndex>,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> io::Result<()> {
    let routes = Router::new()
        .route("/v1/search", get(search))
        .route("/v1/lookup", get(lookup))
        .route("/v1/scoped-search", get(scoped_search))
        .route("/v1/validate", get(validate))
        .route("/v1/translate", get(translate))
        .route("/v1/snomed/status", get(snomed_status))
        .route("/v1/snomed/medicine", get(medicine_details))
        .route("/v1/snomed/classify-icd10", get(classify_icd10))
        .with_state(engine.into());
    axum::serve(listener, routes)
        .with_graceful_shutdown(shutdown)
        .await
}

async fn search(
    State(engine): State<ActiveIndex>,
    query: Result<Query<SearchRequest>, QueryRejection>,
) -> Result<Json<SearchResponse>, RestError> {
    let Query(request) =
        query.map_err(|_| RestError(QueryError::InvalidArgument("invalid search parameters")))?;
    Ok(Json(api::search(&*engine.load()?, request)?))
}

async fn lookup(
    State(engine): State<ActiveIndex>,
    query: Result<Query<LookupRequest>, QueryRejection>,
) -> Result<Json<LookupResponse>, RestError> {
    let Query(request) =
        query.map_err(|_| RestError(QueryError::InvalidArgument("invalid lookup parameters")))?;
    Ok(Json(api::lookup(&*engine.load()?, request)?))
}

async fn snomed_status(
    State(engine): State<ActiveIndex>,
    query: Result<Query<api::SnomedRequest>, QueryRejection>,
) -> Result<Json<api::SnomedStatus>, RestError> {
    Ok(Json(api::snomed_status(
        &*engine.load()?,
        snomed_request(query)?,
    )?))
}

async fn scoped_search(
    State(engine): State<ActiveIndex>,
    query: Result<Query<api::ScopedSearchRequest>, QueryRejection>,
) -> Result<Json<api::ScopedSearchResponse>, RestError> {
    let Query(request) = query.map_err(|_| {
        RestError(QueryError::InvalidArgument(
            "invalid scoped search parameters",
        ))
    })?;
    Ok(Json(api::scoped_search(&*engine.load()?, request)?))
}

async fn validate(
    State(engine): State<ActiveIndex>,
    query: Result<Query<api::ValidateRequest>, QueryRejection>,
) -> Result<Json<api::ValidateResponse>, RestError> {
    let Query(request) = query
        .map_err(|_| RestError(QueryError::InvalidArgument("invalid validation parameters")))?;
    Ok(Json(api::validate(&*engine.load()?, request)?))
}

async fn translate(
    State(engine): State<ActiveIndex>,
    query: Result<Query<api::TranslateRequest>, QueryRejection>,
) -> Result<Json<api::Translation>, RestError> {
    let Query(request) = query.map_err(|_| {
        RestError(QueryError::InvalidArgument(
            "invalid translation parameters",
        ))
    })?;
    Ok(Json(api::translate(&*engine.load()?, request)?))
}
async fn medicine_details(
    State(engine): State<ActiveIndex>,
    query: Result<Query<api::SnomedRequest>, QueryRejection>,
) -> Result<Json<api::MedicineDetails>, RestError> {
    Ok(Json(api::medicine_details(
        &*engine.load()?,
        snomed_request(query)?,
    )?))
}

async fn classify_icd10(
    State(engine): State<ActiveIndex>,
    query: Result<Query<api::SnomedRequest>, QueryRejection>,
) -> Result<Json<api::Classification>, RestError> {
    Ok(Json(api::classify_icd10(
        &*engine.load()?,
        snomed_request(query)?,
    )?))
}

fn snomed_request(
    query: Result<Query<api::SnomedRequest>, QueryRejection>,
) -> Result<api::SnomedRequest, RestError> {
    query
        .map(|Query(request)| request)
        .map_err(|_| RestError(QueryError::InvalidArgument("invalid SNOMED CT parameters")))
}

struct RestError(QueryError);

impl From<QueryError> for RestError {
    fn from(error: QueryError) -> Self {
        Self(error)
    }
}

#[derive(Serialize)]
struct ErrorResponse {
    code: &'static str,
    message: String,
}

impl IntoResponse for RestError {
    fn into_response(self) -> Response {
        let (status, code) = match &self.0 {
            QueryError::InvalidArgument(_) => (StatusCode::BAD_REQUEST, "invalid_argument"),
            QueryError::NotFound => (StatusCode::NOT_FOUND, "not_found"),
            QueryError::VersionUnavailable => (StatusCode::NOT_FOUND, "version_unavailable"),
            QueryError::IndexUnavailable => (StatusCode::SERVICE_UNAVAILABLE, "index_unavailable"),
            QueryError::CapabilityUnavailable => {
                (StatusCode::SERVICE_UNAVAILABLE, "capability_unavailable")
            }
            QueryError::Index(_) => (StatusCode::INTERNAL_SERVER_ERROR, "internal"),
        };
        (
            status,
            Json(ErrorResponse {
                code,
                message: self.0.to_string(),
            }),
        )
            .into_response()
    }
}
