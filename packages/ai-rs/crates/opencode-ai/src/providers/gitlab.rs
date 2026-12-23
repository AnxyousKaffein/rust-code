//! GitLab provider (`gitlab::Gitlab`).
//!
//! Port of the TS builtin `gitlab` plugin's `aisdk:` construction:
//! `createGitLab({instanceUrl, apiKey, aiGatewayHeaders, featureFlags})`
//! with agentic-chat model mapping and DWS workflow models
//! (`duo-workflow*`, see `protocols::gitlab_workflow`).

use std::collections::BTreeMap;

use serde_json::{Map, Value};

use crate::ModelDefinition;
use crate::error::{AiError, Result};
use crate::protocols::gitlab::{GitlabFlavor, GitlabProtocol, agentic_mapping, workflow_mapping};
use crate::protocols::gitlab_workflow::GitlabWorkflowProtocol;
use crate::provider::{AuthSource, Provider};

/// GitLab provider handle.
#[derive(Clone)]
pub struct Gitlab(Provider);

/// Placement for `createGitLab`: instance URL, gateway URL, feature
/// flags and gateway headers (settings + env, like the TS builtin).
#[derive(Clone, Default)]
pub struct GitlabConfig {
    /// GitLab instance URL (default `https://gitlab.com`).
    pub instance_url: Option<String>,
    /// API key / OAuth access token (`GITLAB_TOKEN` env fallback).
    pub api_key: Option<String>,
    /// AI Gateway URL (default `https://cloud.gitlab.com`).
    pub gateway_url: Option<String>,
    /// Feature flags sent as `feature_flags` on `direct_access`.
    pub feature_flags: Map<String, Value>,
    /// Extra headers merged over the direct-access token headers.
    pub gateway_headers: BTreeMap<String, String>,
    /// Host executor for DWS builtin tool requests (plugin `toolExecutor`).
    pub tool_executor: Option<crate::protocols::gitlab_workflow::WorkflowToolExecutor>,
}

impl std::fmt::Debug for GitlabConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitlabConfig")
            .field("instance_url", &self.instance_url)
            .field("api_key", &self.api_key)
            .field("gateway_url", &self.gateway_url)
            .field("feature_flags", &self.feature_flags)
            .field("gateway_headers", &self.gateway_headers)
            .field("tool_executor", &self.tool_executor.is_some())
            .finish()
    }
}

fn resolve_instance(config: &GitlabConfig) -> String {
    config
        .instance_url
        .clone()
        .or_else(|| std::env::var("GITLAB_INSTANCE_URL").ok())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "https://gitlab.com".into())
}

fn resolve_gateway(config: &GitlabConfig) -> String {
    config
        .gateway_url
        .clone()
        .or_else(|| std::env::var("GITLAB_AI_GATEWAY_URL").ok())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "https://cloud.gitlab.com".into())
}

fn resolve_api_key(config: &GitlabConfig) -> Result<String> {
    config
        .api_key
        .clone()
        .or_else(|| std::env::var("GITLAB_TOKEN").ok())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            AiError::invalid_request(
                "GitLab API key is required. Set GITLAB_TOKEN or pass apiKey in provider settings.",
            )
        })
}

impl Gitlab {
    fn protocol(config: &GitlabConfig, flavor: GitlabFlavor) -> Result<GitlabProtocol> {
        Ok(GitlabProtocol::new(
            flavor,
            resolve_instance(config),
            resolve_api_key(config)?,
            resolve_gateway(config),
        )
        .feature_flags(config.feature_flags.clone())
        .gateway_headers(config.gateway_headers.clone()))
    }

    /// Build from explicit config (settings-resolved placement). The
    /// API key resolves here like the package's lazy getter.
    pub fn from_config(config: GitlabConfig) -> Result<Self> {
        // Placeholder base: the protocol rewrites the URL per call with
        // the resolved gateway proxy path; auth also resolves per call.
        let provider = Provider::builder("gitlab")
            .auth(AuthSource::None)
            .base_url("http://gitlab.invalid")
            .api(crate::protocols::gitlab::agentic_anthropic_api(
                Self::protocol(&config, GitlabFlavor::AnthropicMessages)?,
            ))
            .api(crate::protocols::gitlab::agentic_openai_chat_api(
                Self::protocol(&config, GitlabFlavor::OpenAiChat)?,
            ))
            .api(crate::protocols::gitlab::agentic_openai_responses_api(
                Self::protocol(&config, GitlabFlavor::OpenAiResponses)?,
            ))
            .api(crate::protocols::gitlab_workflow::workflow_api(
                GitlabWorkflowProtocol::new(resolve_instance(&config), resolve_api_key(&config)?)
                    .feature_flags(config.feature_flags.clone())
                    .gateway_headers(config.gateway_headers.clone())
                    .with_tool_executor_opt(config.tool_executor.clone()),
            ))
            .build_builtin();
        Ok(Self(provider))
    }

    /// Wrap an already-built GitLab [`Provider`].
    pub fn from_provider(provider: Provider) -> Self {
        Self(provider)
    }

    /// The underlying [`Provider`].
    pub fn provider(&self) -> &Provider {
        &self.0
    }

    /// Build an agentic-chat model for a `duo-chat-*` id. Unknown ids
    /// fail like the package (`Unknown model ID: …`).
    pub fn agentic_chat(&self, model_id: impl Into<String>) -> Result<crate::Model> {
        let model_id = model_id.into();
        let (_, flavor) = agentic_mapping(&model_id).ok_or_else(|| {
            AiError::invalid_request(format!(
                "Unknown GitLab model ID: {model_id}. Model must be registered in MODEL_MAPPINGS."
            ))
        })?;
        let api_id = match flavor {
            GitlabFlavor::AnthropicMessages => "gitlab-agentic-anthropic",
            GitlabFlavor::OpenAiChat => "gitlab-agentic-openai-chat",
            GitlabFlavor::OpenAiResponses => "gitlab-agentic-openai-responses",
        };
        self.0
            .try_model_with(model_id, ModelDefinition::api(api_id))
    }

    /// Build a DWS workflow model for a `duo-workflow*` id. Unknown
    /// workflow ids fail like the package (`Unknown workflow model …`).
    pub fn workflow_chat(&self, model_id: impl Into<String>) -> Result<crate::Model> {
        let model_id = model_id.into();
        if workflow_mapping(&model_id).is_none() {
            return Err(AiError::invalid_request(format!(
                "Unknown workflow model ID: {model_id}. Model must be registered in MODEL_MAPPINGS."
            )));
        }
        self.0
            .try_model_with(model_id, ModelDefinition::api("gitlab-workflow"))
    }

    /// Build a chat model (agentic by default, like TS `languageModel`;
    /// workflow ids route to `workflow_chat` like TS `createDefaultModel`).
    pub fn chat(&self, model_id: impl Into<String>) -> Result<crate::Model> {
        let model_id = model_id.into();
        if workflow_mapping(&model_id).is_some() {
            self.workflow_chat(model_id)
        } else {
            self.agentic_chat(model_id)
        }
    }
}
