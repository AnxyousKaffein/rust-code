//! IBM watsonx.ai provider (`watsonx::Watsonx`).
//!
//! Port of the TS `aisdk:watsonx-ai-provider` construction: API key +
//! project ID (settings `apiKey`/`projectId` or the
//! `WATSONX_AI_APIKEY`/`WATSONX_AI_PROJECT_ID` environment variables),
//! regional base URL defaulting to `https://us-south.ml.cloud.ibm.com`.

use crate::ModelDefinition;
use crate::error::{AiError, Result};
use crate::protocols::watsonx::WatsonxProtocol;
use crate::provider::{AuthSource, Provider};

/// watsonx.ai provider handle.
#[derive(Clone)]
pub struct Watsonx(Provider);

impl Watsonx {
    fn build(api_key: String, project_id: String, base_url: String) -> Self {
        // The compiled request needs some base_url to build against;
        // watsonx rewrites it per call with the resolved regional URL in
        // `execute_stream`, so a placeholder origin suffices. Auth also
        // resolves per call (IAM token), hence `AuthSource::None`.
        let protocol = WatsonxProtocol::new(api_key, project_id).base_url(base_url.clone());
        let provider = Provider::builder("watsonx")
            .auth(AuthSource::None)
            .base_url(base_url)
            .api(crate::protocols::watsonx::chat_api(protocol))
            .build_builtin();
        Self(provider)
    }

    /// Build with explicit credentials and base URL.
    pub fn with_credentials(
        api_key: impl Into<String>,
        project_id: impl Into<String>,
        base_url: impl Into<String>,
    ) -> Self {
        Self::build(api_key.into(), project_id.into(), base_url.into())
    }

    /// Build from the `WATSONX_AI_APIKEY` / `WATSONX_AI_PROJECT_ID`
    /// environment variables (like the package's lazy getters).
    pub fn from_env() -> Self {
        Self::build(
            std::env::var("WATSONX_AI_APIKEY").unwrap_or_default(),
            std::env::var("WATSONX_AI_PROJECT_ID").unwrap_or_default(),
            "https://us-south.ml.cloud.ibm.com".into(),
        )
    }

    /// Wrap an already-built watsonx [`Provider`].
    pub fn from_provider(provider: Provider) -> Self {
        Self(provider)
    }

    /// The underlying [`Provider`].
    pub fn provider(&self) -> &Provider {
        &self.0
    }

    /// Build a chat model.
    pub fn chat(&self, model_id: impl Into<String>) -> crate::Model {
        self.0
            .try_model_with(model_id.into(), ModelDefinition::api("watsonx-chat"))
            .expect("watsonx-chat is a built-in language API")
    }
}

/// Resolve credentials the way the package's lazy getters do: settings
/// first (`apiKey`/`projectId` from provider settings), then the
/// `WATSONX_AI_APIKEY` / `WATSONX_AI_PROJECT_ID` environment variables.
pub fn resolve_credentials(
    settings_api_key: Option<&str>,
    settings_project_id: Option<&str>,
) -> Result<(String, String)> {
    let api_key = settings_api_key
        .map(ToOwned::to_owned)
        .or_else(|| std::env::var("WATSONX_AI_APIKEY").ok())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            AiError::invalid_request(
                "IBM Cloud API key is required. Set WATSONX_AI_APIKEY env variable or pass apiKey option.",
            )
        })?;
    let project_id = settings_project_id
        .map(ToOwned::to_owned)
        .or_else(|| std::env::var("WATSONX_AI_PROJECT_ID").ok())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            AiError::invalid_request(
                "watsonx.ai project ID is required. Set WATSONX_AI_PROJECT_ID env variable or pass projectId option.",
            )
        })?;
    Ok((api_key, project_id))
}
