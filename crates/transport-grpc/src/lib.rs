//! Protobuf bindings and gRPC transport for terminology queries.

use std::future::Future;

use terminoxide_core_model::CodeSystem;
use terminoxide_index_engine::{
    ActiveIndex,
    api::{self, QueryConcept, QueryError},
};
use tokio::net::TcpListener;
use tokio_stream::wrappers::TcpListenerStream;
use tonic::{Request, Response, Status, transport::Server};

use v1::terminology_service_server::{TerminologyService, TerminologyServiceServer};

pub mod v1 {
    tonic::include_proto!("terminoxide.v1");
}

pub async fn serve(
    listener: TcpListener,
    engine: impl Into<ActiveIndex>,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<(), tonic::transport::Error> {
    Server::builder()
        .add_service(TerminologyServiceServer::new(Service {
            engine: engine.into(),
        }))
        .serve_with_incoming_shutdown(TcpListenerStream::new(listener), shutdown)
        .await
}

struct Service {
    engine: ActiveIndex,
}

#[tonic::async_trait]
impl TerminologyService for Service {
    async fn search(
        &self,
        request: Request<v1::SearchRequest>,
    ) -> Result<Response<v1::SearchResponse>, Status> {
        let request = request.into_inner();
        let response = api::search(
            &*self.engine.load().map_err(status_for)?,
            api::SearchRequest {
                query: request.query,
                system: domain_system(request.system)?,
                limit: request.limit,
                language: request.language,
            },
        )
        .map_err(status_for)?;
        Ok(Response::new(v1::SearchResponse {
            concepts: response.concepts.into_iter().map(proto_concept).collect(),
        }))
    }

    async fn lookup(
        &self,
        request: Request<v1::LookupRequest>,
    ) -> Result<Response<v1::LookupResponse>, Status> {
        let request = request.into_inner();
        let system = domain_system(request.system)?
            .ok_or_else(|| Status::invalid_argument("system is required"))?;
        let response = api::lookup(
            &*self.engine.load().map_err(status_for)?,
            api::LookupRequest {
                system,
                code: request.code,
                language: request.language,
                version: request.version,
            },
        )
        .map_err(status_for)?;
        Ok(Response::new(v1::LookupResponse {
            concept: Some(proto_concept(response.concept)),
        }))
    }

    async fn snomed_status(
        &self,
        request: Request<v1::SnomedRequest>,
    ) -> Result<Response<v1::SnomedStatusResponse>, Status> {
        let response = api::snomed_status(
            &*self.engine.load().map_err(status_for)?,
            snomed_request(request),
        )
        .map_err(status_for)?;
        Ok(Response::new(v1::SnomedStatusResponse {
            code: response.code,
            version: response.version,
            active: response.active,
            concept: response.concept.map(proto_concept),
            associations: response
                .associations
                .into_iter()
                .map(|association| v1::HistoricalAssociation {
                    refset: association.refset,
                    target: association.target,
                })
                .collect(),
        }))
    }

    async fn scoped_search(
        &self,
        request: Request<v1::ScopedSearchRequest>,
    ) -> Result<Response<v1::ScopedSearchResponse>, Status> {
        let request = request.into_inner();
        let response = api::scoped_search(
            &*self.engine.load().map_err(status_for)?,
            api::ScopedSearchRequest {
                scope: request.scope,
                query: request.query,
                version: request.version,
                offset: request.offset,
                limit: request.limit,
                language: request.language,
                include_total: request.include_total,
            },
        )
        .map_err(status_for)?;
        Ok(Response::new(v1::ScopedSearchResponse {
            version: response.version,
            offset: response.offset,
            total: response.total.map(|value| value as u64),
            concepts: response.concepts.into_iter().map(proto_concept).collect(),
        }))
    }

    async fn validate(
        &self,
        request: Request<v1::ValidateRequest>,
    ) -> Result<Response<v1::ValidateResponse>, Status> {
        let request = request.into_inner();
        let system = domain_system(request.system)?
            .ok_or_else(|| Status::invalid_argument("system is required"))?;
        let response = api::validate(
            &*self.engine.load().map_err(status_for)?,
            api::ValidateRequest {
                system,
                code: request.code,
                version: request.version,
                scope: request.scope,
                display: request.display,
                language: request.language,
            },
        )
        .map_err(status_for)?;
        let status = match response.status {
            api::ValidationStatus::Valid => v1::ValidationStatus::Valid,
            api::ValidationStatus::UnknownCode => v1::ValidationStatus::UnknownCode,
            api::ValidationStatus::InactiveCode => v1::ValidationStatus::InactiveCode,
            api::ValidationStatus::OutsideScope => v1::ValidationStatus::OutsideScope,
            api::ValidationStatus::DisplayMismatch => v1::ValidationStatus::DisplayMismatch,
        };
        Ok(Response::new(v1::ValidateResponse {
            status: status as i32,
            version: response.version,
            concept: response.concept.map(proto_concept),
        }))
    }

    async fn translate(
        &self,
        request: Request<v1::TranslateRequest>,
    ) -> Result<Response<v1::TranslateResponse>, Status> {
        let request = request.into_inner();
        let system = domain_system(request.system)?
            .ok_or_else(|| Status::invalid_argument("system is required"))?;
        let response = api::translate(
            &*self.engine.load().map_err(status_for)?,
            api::TranslateRequest {
                url: request.url,
                version: request.version,
                system,
                source_version: request.source_version,
                code: request.code,
                language: request.language,
            },
        )
        .map_err(status_for)?;
        Ok(Response::new(v1::TranslateResponse {
            status: proto_classification_status(response.status),
            url: response.map.url,
            version: response.map.version,
            source_version: response.map.source_version,
            target_version: response.map.target_version,
            concept: response.concept.map(proto_concept),
            equivalence: response.equivalence,
        }))
    }

    async fn medicine_details(
        &self,
        request: Request<v1::SnomedRequest>,
    ) -> Result<Response<v1::MedicineDetailsResponse>, Status> {
        let response = api::medicine_details(
            &*self.engine.load().map_err(status_for)?,
            snomed_request(request),
        )
        .map_err(status_for)?;
        Ok(Response::new(v1::MedicineDetailsResponse {
            concept: Some(proto_concept(response.concept)),
            version: response.version,
            brand: response.brand.map(proto_coded_term),
            supplier: response.supplier.map(proto_coded_term),
            pharmaceutical_form: response.pharmaceutical_form.map(proto_coded_term),
            package: response.package.map(proto_quantity),
            unit_size: response.unit_size.map(proto_quantity),
            generic_name: response.generic_name,
            strength: response.strength,
            presentation: response.presentation,
            ingredients: response
                .ingredients
                .into_iter()
                .map(proto_ingredient)
                .collect(),
            missing_fields: response
                .missing_fields
                .into_iter()
                .map(str::to_owned)
                .collect(),
            package_details: Some(proto_quantity_details(response.package_details)),
            unit_size_details: Some(proto_quantity_details(response.unit_size_details)),
            components: response
                .components
                .into_iter()
                .map(|component| v1::MedicineComponent {
                    product: Some(proto_coded_term(component.product)),
                    relationship_group: component.relationship_group,
                    package_details: Some(proto_quantity_details(component.package_details)),
                    unit_size_details: Some(proto_quantity_details(component.unit_size_details)),
                    pharmaceutical_form: component.pharmaceutical_form.map(proto_coded_term),
                    ingredients: component
                        .ingredients
                        .into_iter()
                        .map(proto_ingredient)
                        .collect(),
                })
                .collect(),
        }))
    }

    async fn classify_icd10(
        &self,
        request: Request<v1::SnomedRequest>,
    ) -> Result<Response<v1::ClassificationResponse>, Status> {
        let response = api::classify_icd10(
            &*self.engine.load().map_err(status_for)?,
            snomed_request(request),
        )
        .map_err(status_for)?;
        Ok(Response::new(v1::ClassificationResponse {
            status: proto_classification_status(response.status),
            source_version: response.source_version,
            target_version: response.target_version,
            refset: response.refset,
            concepts: response.concepts.into_iter().map(proto_concept).collect(),
            rules: response
                .rules
                .into_iter()
                .map(|rule| v1::MapRule {
                    member_id: rule.member_id,
                    effective_time: rule.effective_time,
                    group: rule.group,
                    priority: rule.priority,
                    rule: rule.rule,
                    advice: rule.advice,
                    target: rule.target,
                    correlation_id: rule.correlation_id,
                    category_id: rule.category_id,
                })
                .collect(),
        }))
    }
}

fn snomed_request(request: Request<v1::SnomedRequest>) -> api::SnomedRequest {
    let request = request.into_inner();
    api::SnomedRequest {
        code: request.code,
        version: request.version,
        language: request.language,
    }
}

fn proto_classification_status(status: api::ClassificationStatus) -> i32 {
    (match status {
        api::ClassificationStatus::Mapped => v1::ClassificationStatus::Mapped,
        api::ClassificationStatus::Unmapped => v1::ClassificationStatus::Unmapped,
        api::ClassificationStatus::RequiresReview => v1::ClassificationStatus::RequiresReview,
    }) as i32
}

fn proto_coded_term(term: api::CodedTerm) -> v1::CodedTerm {
    v1::CodedTerm {
        code: term.code,
        display: term.display,
    }
}

fn proto_quantity(quantity: api::Quantity) -> v1::Quantity {
    v1::Quantity {
        value: quantity.value,
        unit: Some(proto_coded_term(quantity.unit)),
    }
}

fn proto_quantity_details(quantity: api::QuantityDetails) -> v1::QuantityDetails {
    v1::QuantityDetails {
        value: quantity.value,
        unit: quantity.unit.map(proto_coded_term),
    }
}

fn proto_ingredient(item: api::Ingredient) -> v1::MedicineIngredient {
    v1::MedicineIngredient {
        ingredient: Some(proto_coded_term(item.ingredient)),
        strength: item.strength.map(|strength| v1::Strength {
            numerator: Some(proto_quantity(strength.numerator)),
            denominator: Some(proto_quantity(strength.denominator)),
        }),
        numerator_details: item.numerator_details.map(proto_quantity_details),
        denominator_details: item.denominator_details.map(proto_quantity_details),
    }
}

fn status_for(error: QueryError) -> Status {
    match error {
        QueryError::InvalidArgument(message) => Status::invalid_argument(message),
        QueryError::NotFound => Status::not_found("concept not found"),
        QueryError::VersionUnavailable => Status::not_found(error.to_string()),
        QueryError::CapabilityUnavailable => Status::failed_precondition(error.to_string()),
        QueryError::IndexUnavailable => Status::unavailable(error.to_string()),
        QueryError::Index(_) => Status::internal("index query failed"),
    }
}

fn domain_system(system: i32) -> Result<Option<CodeSystem>, Status> {
    match v1::CodeSystem::try_from(system) {
        Ok(v1::CodeSystem::Unspecified) => Ok(None),
        Ok(v1::CodeSystem::SnomedCt) => Ok(Some(CodeSystem::SnomedCt)),
        Ok(v1::CodeSystem::Loinc) => Ok(Some(CodeSystem::Loinc)),
        Ok(v1::CodeSystem::Icd10) => Ok(Some(CodeSystem::Icd10)),
        Ok(v1::CodeSystem::Icd11) => Ok(Some(CodeSystem::Icd11)),
        Err(_) => Err(Status::invalid_argument("unknown code system")),
    }
}

fn proto_concept(concept: QueryConcept) -> v1::Concept {
    let system = match concept.system {
        CodeSystem::SnomedCt => v1::CodeSystem::SnomedCt,
        CodeSystem::Loinc => v1::CodeSystem::Loinc,
        CodeSystem::Icd10 => v1::CodeSystem::Icd10,
        CodeSystem::Icd11 => v1::CodeSystem::Icd11,
    };
    v1::Concept {
        system: system as i32,
        code: concept.code,
        display: concept.display,
        designations: concept
            .designations
            .into_iter()
            .map(|term| v1::Designation {
                value: term.value,
                language: term.language,
            })
            .collect(),
        display_language: concept.display_language,
    }
}
