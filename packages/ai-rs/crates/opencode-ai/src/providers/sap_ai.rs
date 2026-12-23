//! SAP AI Core provider (`sap_ai::SapAi`).
//!
//! Port of the TS builtin `sap-ai-core` plugin + `@jerome-benoit/sap-ai-provider*`
//! wire behavior: OAuth2 client-credentials from the service key, deployment
//! resolution, and the orchestration (default) / foundation-models /
//! responses APIs.

use crate::ModelDefinition;
use crate::error::{AiError, Result};
use crate::protocols::sap_ai::{SapAiProtocol, SapApi, SapServiceKey};
use crate::provider::{AuthSource, Provider};

/// SAP AI provider handle.
#[derive(Clone)]
pub struct SapAi(Provider);

impl SapAi {
    fn build(
        service_key: SapServiceKey,
        deployment_id: Option<String>,
        resource_group: String,
    ) -> Self {
        fn protocol(
            api: SapApi,
            key: &SapServiceKey,
            deployment_id: &Option<String>,
            rg: &str,
        ) -> SapAiProtocol {
            let mut protocol = SapAiProtocol::new(api, key.clone()).resource_group(rg.to_owned());
            if let Some(id) = deployment_id {
                protocol = protocol.deployment_id(id.clone());
            }
            protocol
        }
        // The compiled request needs some base_url to build against;
        // SAP replaces it per call with the resolved deployment URL in
        // `execute_stream`, so a placeholder origin suffices.
        let provider = Provider::builder("sap-ai")
            .auth(AuthSource::None)
            .base_url("http://sap-ai.invalid")
            .api(crate::protocols::sap_ai::orchestration_api(protocol(
                SapApi::Orchestration,
                &service_key,
                &deployment_id,
                &resource_group,
            )))
            .api(crate::protocols::sap_ai::foundation_models_api(protocol(
                SapApi::FoundationModels,
                &service_key,
                &deployment_id,
                &resource_group,
            )))
            .api(crate::protocols::sap_ai::responses_api(protocol(
                SapApi::Responses,
                &service_key,
                &deployment_id,
                &resource_group,
            )))
            .build_builtin();
        Self(provider)
    }

    /// Build from an explicit service key (settings `serviceKey` or the
    /// `AICORE_SERVICE_KEY` environment variable).
    pub fn from_service_key(service_key: SapServiceKey) -> Self {
        Self::build(service_key, None, "default".into())
    }

    /// Build with an explicit deployment ID and resource group.
    pub fn with_deployment(
        service_key: SapServiceKey,
        deployment_id: Option<String>,
        resource_group: impl Into<String>,
    ) -> Self {
        Self::build(service_key, deployment_id, resource_group.into())
    }

    /// Wrap an already-built SAP AI [`Provider`].
    pub fn from_provider(provider: Provider) -> Self {
        Self(provider)
    }

    /// The underlying [`Provider`].
    pub fn provider(&self) -> &Provider {
        &self.0
    }

    /// Build an orchestration model (the default SAP API).
    pub fn orchestration(&self, model_id: impl Into<String>) -> crate::Model {
        self.0
            .try_model_with(
                model_id.into(),
                ModelDefinition::api("sap-ai-orchestration"),
            )
            .expect("sap-ai-orchestration is a built-in language API")
    }

    /// Build a foundation-models model (OpenAI Chat shape through AI Core).
    pub fn foundation_models(&self, model_id: impl Into<String>) -> crate::Model {
        self.0
            .try_model_with(
                model_id.into(),
                ModelDefinition::api("sap-ai-foundation-models"),
            )
            .expect("sap-ai-foundation-models is a built-in language API")
    }

    /// Build a responses model (OpenAI Responses shape through AI Core).
    pub fn responses(&self, model_id: impl Into<String>) -> crate::Model {
        self.0
            .try_model_with(model_id.into(), ModelDefinition::api("sap-ai-responses"))
            .expect("sap-ai-responses is a built-in language API")
    }

    /// Build a chat model (orchestration by default, like TS).
    pub fn chat(&self, model_id: impl Into<String>) -> crate::Model {
        self.orchestration(model_id)
    }
}

/// Resolve the service key the way TS's builtin does: the
/// `AICORE_SERVICE_KEY` environment variable first, then the
/// provider settings `serviceKey` the hook forwards into the env.
pub fn resolve_service_key(settings_service_key: Option<&str>) -> Result<SapServiceKey> {
    if let Some(key) = SapServiceKey::from_env() {
        return Ok(key);
    }
    match settings_service_key {
        Some(raw) => SapServiceKey::parse(raw),
        None => Err(AiError::invalid_request(
            "SAP AI Core requires a service key (AICORE_SERVICE_KEY or settings.serviceKey)",
        )),
    }
}
