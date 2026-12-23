//! Experimental one-shot generation beyond text (`Generate` service subset):
//! image, transcription, decisions and video. Model resolution mirrors TS
//! `Generate.missing`: a ref whose type differs is `UnsupportedModelError`
//! (422), an unknown ref is `ModelNotFoundError` (404). Actual provider
//! execution for resolved media models is a later slice.

use hyper::StatusCode;
use hyper::body::{Bytes, Incoming};
use opencode_api_types::{
    InvalidRequestError, ModelNotFoundError, ModelRef, TaggedError, UnsupportedModelError, VideoNotFoundError,
};
use opencode_util::error;
use serde::Deserialize;

use super::json;
use super::session_store::Store;

fn ai_client() -> opencode_ai::Client {
    // Own connection pool per call site: the process-wide client behind
    // `Client::default_http()` binds its pool to the runtime that first
    // used it, which stalls when the same handles cross between the
    // main runtime (HTTP routes) and plugin `run_deep` runtimes.
    opencode_ai::Client::builder()
        .transport(std::sync::Arc::new(opencode_ai::ReqwestTransport::new(
            opencode_ai::ReqwestTransport::fresh_client(),
        )))
        .build()
        .unwrap_or_else(|_| opencode_ai::Client::default_http())
}

fn load_config() -> serde_json::Value {
    match std::env::var("OPENCODE_CONFIG_CONTENT") {
        Ok(text) if !text.trim().is_empty() => serde_json::from_str(&text).unwrap_or_else(|_| serde_json::json!({})),
        _ => serde_json::json!({}),
    }
}

/// Effective package for a model ref: the model's own `package` wins
/// over its provider's (TS `RuntimeInfo.package` resolution).
fn effective_package(config: &serde_json::Value, reference: &ModelRef) -> String {
    config
        .get("providers")
        .and_then(|providers| providers.get(reference.provider_id.as_str()))
        .and_then(|provider| {
            provider
                .get("models")
                .and_then(|models| models.get(reference.id.as_str()))
                .and_then(|model| model.get("package"))
                .and_then(serde_json::Value::as_str)
                .map(ToOwned::to_owned)
                .or_else(|| provider.get("package").and_then(serde_json::Value::as_str).map(ToOwned::to_owned))
        })
        .unwrap_or_default()
}

fn provider_error_reply(reference: &ModelRef, message: String) -> error::Result<(StatusCode, Bytes)> {
    json(
        StatusCode::BAD_GATEWAY,
        opencode_api_types::ProviderRequestError {
            tag: opencode_api_types::ProviderRequestError::TAG.into(),
            provider_id: reference.provider_id.0.clone(),
            reason: opencode_api_types::ProviderRequestErrorReason::Provider,
            message,
            status: None,
            retry_after_ms: None,
        },
    )
}

fn aspect_of(text: &str) -> Option<opencode_ai::schema::options::AspectRatio> {
    use opencode_ai::schema::options::AspectRatio;
    Some(match text {
        "1:1" => AspectRatio::Square,
        "16:9" => AspectRatio::Landscape16x9,
        "9:16" => AspectRatio::Portrait9x16,
        "4:3" => AspectRatio::Landscape4x3,
        "3:4" => AspectRatio::Portrait3x4,
        "3:2" => AspectRatio::Landscape3x2,
        "2:3" => AspectRatio::Portrait2x3,
        "4:5" => AspectRatio::Portrait4x5,
        "5:4" => AspectRatio::Landscape5x4,
        "21:9" => AspectRatio::UltraWide21x9,
        "auto" => AspectRatio::Auto,
        _ => return None,
    })
}

fn resolution_of(text: &str) -> Option<opencode_ai::schema::options::Resolution> {
    use opencode_ai::schema::options::Resolution;
    Some(match text {
        "0.5K" => Resolution::K0_5,
        "1K" => Resolution::K1,
        "2K" => Resolution::K2,
        "4K" => Resolution::K4,
        "480p" => Resolution::P480,
        "720p" => Resolution::P720,
        "768p" => Resolution::P768,
        "1080p" => Resolution::P1080,
        _ => return None,
    })
}

async fn decode_json(body: Incoming) -> Result<serde_json::Value, String> {
    use http_body_util::BodyExt as _;
    let bytes = body.collect().await.map_err(|error| error.to_string())?.to_bytes();
    serde_json::from_slice(&bytes).map_err(|error| error.to_string())
}

fn model_ref_of(value: &serde_json::Value) -> Option<ModelRef> {
    serde_json::from_value(value.clone()).ok()
}

/// TS `Generate.missing` against the preview catalog for this location.
/// Returns `Some(reply)` when the ref must fail, `None` when it resolves.
async fn missing_reply(
    reference: &ModelRef,
    capability: &str,
    store: &Store,
    root: &str,
) -> error::Result<Option<(StatusCode, Bytes)>> {
    let models = super::catalogs::all_models_for(root, store).await?;
    let found = models
        .iter()
        .find(|model| model.provider_id.as_str() == reference.provider_id.as_str() && model.id == reference.id);
    // TS `loadMedia` resolves in `models.available([kind])`: a media
    // model enters only when its provider is available through a real
    // integration connection backed by a stored credential (activation,
    // a literal `settings.apiKey`, and config env names alone do not
    // count — all probe-verified 404 in TS). Fall back to the effective
    // config only under that rule, for an exact provider/id/type match.
    let config_found = if found.is_none() {
        let config = load_config();
        let provider = config.get("providers").and_then(|providers| providers.get(reference.provider_id.as_str()));
        let type_matches = provider
            .and_then(|provider| provider.get("models"))
            .and_then(|models| models.get(reference.id.as_str()))
            .and_then(|model| model.get("type"))
            .and_then(serde_json::Value::as_str)
            .is_some_and(|kind| kind == capability);
        let integration_id = provider
            .and_then(|provider| provider.get("integrationID"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or(reference.provider_id.as_str())
            .to_owned();
        let has_credential = store
            .credential_all()
            .await
            .map(|entries| {
                entries.iter().any(|entry| entry.integration_id.as_str() == integration_id.as_str() && entry.active)
            })
            .unwrap_or(false);
        type_matches && has_credential
    } else {
        false
    };
    if config_found {
        return Ok(None);
    }
    match found {
        Some(model) => {
            let other = model.r#type.as_deref().unwrap_or("chat");
            if other == capability {
                return Ok(None);
            }
            json(
                StatusCode::UNPROCESSABLE_ENTITY,
                UnsupportedModelError {
                    tag: UnsupportedModelError::TAG.into(),
                    provider_id: reference.provider_id.0.clone(),
                    model_id: reference.id.clone(),
                    capability: capability.to_owned(),
                    message: format!(
                        "{}/{} is a {other} model, not a {capability} model",
                        reference.provider_id.0, reference.id
                    ),
                },
            )
            .map(Some)
        }
        None => json(
            StatusCode::NOT_FOUND,
            ModelNotFoundError {
                tag: ModelNotFoundError::TAG.into(),
                provider_id: reference.provider_id.0.clone(),
                model_id: reference.id.clone(),
                message: format!("Model not found: {}/{}", reference.provider_id.0, reference.id),
            },
        )
        .map(Some),
    }
}

async fn payload_error(reason: String) -> error::Result<(StatusCode, Bytes)> {
    json(
        StatusCode::BAD_REQUEST,
        InvalidRequestError {
            tag: InvalidRequestError::TAG.into(),
            message: reason,
            kind: Some("Payload".into()),
            field: None,
        },
    )
}

/// `POST /api/experimental/generate/image`
pub(super) async fn image(body: Incoming, store: &Store, root: &str) -> error::Result<(StatusCode, Bytes)> {
    let value = match decode_json(body).await {
        Ok(value) => value,
        Err(reason) => return payload_error(reason).await,
    };
    match image_typed(&value, store, root).await? {
        Ok(data) => json(StatusCode::OK, serde_json::json!({ "data": data })),
        Err(reply) => Ok(reply),
    }
}

/// Typed image core shared by the HTTP route and the plugin host
/// (`experimental.generate.image`). Failures keep their HTTP reply.
async fn image_typed(
    value: &serde_json::Value,
    store: &Store,
    root: &str,
) -> error::Result<Result<serde_json::Value, (StatusCode, Bytes)>> {
    let Some(reference) = value.get("model").and_then(model_ref_of) else {
        return payload_error("Missing required field: model".into()).await.map(Result::Err);
    };
    if value.get("prompt").and_then(serde_json::Value::as_str).is_none() {
        return payload_error("Missing required field: prompt".into()).await.map(Result::Err);
    }
    match missing_reply(&reference, "image", store, root).await? {
        Some(reply) => Ok(Result::Err(reply)),
        None => {
            let config = load_config();
            let provider = match super::runner::provider_for(&reference, &config) {
                Ok(provider) => provider,
                Err(message) => return provider_error_reply(&reference, message).map(Result::Err),
            };
            let model = provider.image(reference.id.clone());
            let client = ai_client();
            let mut request = opencode_ai::media::image::ImageRequest::new(
                model,
                value.get("prompt").and_then(serde_json::Value::as_str).unwrap_or("").to_owned(),
            );
            if let Some(images) = value.get("images").and_then(serde_json::Value::as_array) {
                for file in images {
                    let data = file.get("data").and_then(serde_json::Value::as_str).unwrap_or("");
                    let mime =
                        file.get("mime").and_then(serde_json::Value::as_str).unwrap_or("application/octet-stream");
                    request =
                        request.image(opencode_ai::schema::media::MediaAsset::base64(data.to_owned(), mime.to_owned()));
                }
            }
            if let Some(n) = value.get("n").and_then(serde_json::Value::as_u64)
                && let Some(count) = std::num::NonZeroU32::new(n as u32)
            {
                request = request.n(count);
            }
            if let Some(aspect) = value.get("aspect").and_then(serde_json::Value::as_str)
                && let Some(aspect) = aspect_of(aspect)
            {
                request = request.aspect(aspect);
            }
            if let Some(resolution) = value.get("resolution").and_then(serde_json::Value::as_str)
                && let Some(resolution) = resolution_of(resolution)
            {
                request = request.resolution(resolution);
            }
            match client.image().generate(request).await {
                Ok(response) => {
                    let mut images = Vec::new();
                    for asset in &response.images {
                        match client.base64(asset).await {
                            Ok(data) => images
                                .push(serde_json::json!({ "type": "image", "data": data, "mime": asset.media_type })),
                            Err(error) => return provider_error_reply(&reference, error.to_string()).map(Result::Err),
                        }
                    }
                    let mut data = serde_json::json!({ "images": images });
                    if let Some(warnings) = &response.warnings
                        && !warnings.is_empty()
                    {
                        data["warnings"] = serde_json::json!(warnings);
                    }
                    if let Some(usage) = &response.usage {
                        data["tokens"] =
                            serde_json::json!({ "input": usage.input_tokens, "output": usage.output_tokens });
                    }
                    if let Some(native) = &response.native {
                        data["native"] = serde_json::to_value(native).unwrap_or(serde_json::Value::Null);
                    }
                    Ok(Result::Ok(data))
                }
                Err(error) => provider_error_reply(&reference, error.to_string()).map(Result::Err),
            }
        }
    }
}

/// Image core for the plugin host (`experimental.generate.image`):
/// the result `data`, or the failure message carried by the reply.
pub(super) async fn image_for_host(
    value: serde_json::Value,
    store: &Store,
    root: &str,
) -> Result<serde_json::Value, String> {
    match image_typed(&value, store, root).await {
        Ok(Ok(data)) => Ok(data),
        Ok(Err((_, body))) => Err(reply_message(&body)),
        Err(error) => Err(error.to_string()),
    }
}

/// Extracts the `message` field from an HTTP error reply body.
fn reply_message(body: &[u8]) -> String {
    serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|value| value.get("message").and_then(serde_json::Value::as_str).map(ToOwned::to_owned))
        .unwrap_or_else(|| String::from_utf8_lossy(body).trim().to_owned())
}

/// `POST /api/experimental/generate/transcription`
pub(super) async fn transcription(body: Incoming, store: &Store, root: &str) -> error::Result<(StatusCode, Bytes)> {
    let value = match decode_json(body).await {
        Ok(value) => value,
        Err(reason) => return payload_error(reason).await,
    };
    match transcription_typed(&value, store, root).await? {
        Ok(data) => json(StatusCode::OK, serde_json::json!({ "data": data })),
        Err(reply) => Ok(reply),
    }
}

/// Typed transcription core shared by the HTTP route and the plugin host
/// (`experimental.generate.transcription`).
async fn transcription_typed(
    value: &serde_json::Value,
    store: &Store,
    root: &str,
) -> error::Result<Result<serde_json::Value, (StatusCode, Bytes)>> {
    let Some(reference) = value.get("model").and_then(model_ref_of) else {
        return payload_error("Missing required field: model".into()).await.map(Result::Err);
    };
    if value.get("audio").is_none() {
        return payload_error("Missing required field: audio".into()).await.map(Result::Err);
    }
    match missing_reply(&reference, "transcription", store, root).await? {
        Some(reply) => Ok(Result::Err(reply)),
        None => {
            let config = load_config();
            let model = match super::runner::transcription_model_for(&reference, &config) {
                Ok(model) => model,
                Err(message) => return provider_error_reply(&reference, message).map(Result::Err),
            };
            let client = ai_client();
            let audio = value.get("audio").cloned().unwrap_or(serde_json::Value::Null);
            let data_b64 = audio.get("data").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
            let mime =
                audio.get("mime").and_then(serde_json::Value::as_str).unwrap_or("application/octet-stream").to_owned();
            let mut request = opencode_ai::media::transcription::TranscriptionRequest::new(
                model,
                opencode_ai::schema::media::MediaAsset::base64(data_b64, mime),
            );
            if let Some(language) = value.get("language").and_then(serde_json::Value::as_str) {
                request.language = Some(language.to_owned());
            }
            if let Some(prompt) = value.get("prompt").and_then(serde_json::Value::as_str) {
                request.prompt = Some(prompt.to_owned());
            }
            match client.transcription().generate(request).await {
                Ok(response) => {
                    let mut data = serde_json::json!({ "text": response.text });
                    if let Some(language) = &response.language {
                        data["language"] = serde_json::json!(language);
                    }
                    if let Some(duration) = response.duration_seconds {
                        data["duration"] = serde_json::json!(duration);
                    }
                    if let Some(usage) = &response.usage {
                        data["tokens"] =
                            serde_json::json!({ "input": usage.input_tokens, "output": usage.output_tokens });
                    }
                    if let Some(native) = &response.native {
                        data["native"] = serde_json::to_value(native).unwrap_or(serde_json::Value::Null);
                    }
                    Ok(Result::Ok(data))
                }
                Err(error) => provider_error_reply(&reference, error.to_string()).map(Result::Err),
            }
        }
    }
}

/// Transcription core for the plugin host (`experimental.generate.transcription`).
pub(super) async fn transcription_for_host(
    value: serde_json::Value,
    store: &Store,
    root: &str,
) -> Result<serde_json::Value, String> {
    match transcription_typed(&value, store, root).await {
        Ok(Ok(data)) => Ok(data),
        Ok(Err((_, body))) => Err(reply_message(&body)),
        Err(error) => Err(error.to_string()),
    }
}

#[derive(Clone)]
struct VideoJob {
    #[allow(dead_code)]
    remote_id: String,
    #[allow(dead_code)]
    model: ModelRef,
    #[allow(dead_code)]
    root: String,
    /// `running`, or terminal `(status, error, reason, blob ids)`.
    state: VideoJobState,
    #[allow(dead_code)]
    created: f64,
}

#[derive(Clone)]
enum VideoJobState {
    Running,
    Completed { blobs: Vec<String> },
    Error { reason: String, error: String },
}

static VIDEO_JOBS: std::sync::OnceLock<tokio::sync::Mutex<std::collections::HashMap<String, VideoJob>>> =
    std::sync::OnceLock::new();

fn video_jobs() -> &'static tokio::sync::Mutex<std::collections::HashMap<String, VideoJob>> {
    VIDEO_JOBS.get_or_init(|| tokio::sync::Mutex::new(std::collections::HashMap::new()))
}

fn video_job_id() -> String {
    format!("video_{}", opencode_api::id::descending())
}

async fn poll_video(job_id: String, remote_id: String, reference: ModelRef, config: serde_json::Value, store: Store) {
    let model = match super::runner::video_model_for(&reference, &config) {
        Ok(model) => model,
        Err(_) => return,
    };
    let client = ai_client();
    let deadline = opencode_util::time::now_ms() as f64 + 2.0 * 3600.0 * 1000.0;
    loop {
        if opencode_util::time::now_ms() as f64 > deadline {
            let mut jobs = video_jobs().lock().await;
            if let Some(job) = jobs.get_mut(&job_id)
                && matches!(job.state, VideoJobState::Running)
            {
                job.state = VideoJobState::Error {
                    reason: "unknown".into(),
                    error: "The provider had no result 2 hours after submission".into(),
                };
            }
            return;
        }
        if let Ok(status) = client.video().status(&model, remote_id.clone()).await {
            use opencode_ai::media::job::JobStatus;
            match status {
                JobStatus::Running { .. } => {}
                JobStatus::Completed => match client.video().result(&model, remote_id.clone()).await {
                    Ok(response) => {
                        let mut blob_ids = Vec::new();
                        let mut failed: Option<String> = None;
                        for asset in &response.videos {
                            match client.bytes(asset).await {
                                Ok(bytes) if !bytes.is_empty() => {
                                    use base64::engine::general_purpose::STANDARD;
                                    use ring::digest::{SHA256, digest};
                                    let hash: String =
                                        digest(&SHA256, &bytes).as_ref().iter().map(|b| format!("{b:02x}")).collect();
                                    let dir = opencode_local::paths::temp().join("opencode").join("blob");
                                    let _ = tokio::fs::create_dir_all(&dir).await;
                                    if tokio::fs::write(dir.join(&hash), &bytes).await.is_ok() {
                                        let blob_id = format!("blob_{}", opencode_api::id::ascending());
                                        let now = opencode_util::time::now_ms() as f64;
                                        let mime = asset.media_type.clone();
                                        let row = super::session_store::BlobRow {
                                            id: blob_id.clone(),
                                            session_id: None,
                                            hash: hash.clone(),
                                            mime,
                                            bytes: bytes.len() as u64,
                                            name: None,
                                            width: None,
                                            height: None,
                                            duration_ms: None,
                                            metadata: None,
                                            time_created: now,
                                            time_updated: now,
                                        };
                                        let _ = store.blob_insert(&row).await;
                                        blob_ids.push(blob_id);
                                        let _ = STANDARD;
                                    } else {
                                        failed = Some("Could not store video blob".into());
                                    }
                                }
                                Ok(_) => failed = Some("The provider returned an empty video".into()),
                                Err(error) => failed = Some(error.to_string()),
                            }
                        }
                        let mut jobs = video_jobs().lock().await;
                        if let Some(job) = jobs.get_mut(&job_id)
                            && matches!(job.state, VideoJobState::Running)
                        {
                            job.state = match failed {
                                Some(error) => VideoJobState::Error { reason: "failed".into(), error },
                                None => VideoJobState::Completed { blobs: blob_ids },
                            };
                        }
                        return;
                    }
                    Err(error) => {
                        let mut jobs = video_jobs().lock().await;
                        if let Some(job) = jobs.get_mut(&job_id)
                            && matches!(job.state, VideoJobState::Running)
                        {
                            job.state = VideoJobState::Error { reason: "failed".into(), error: error.to_string() };
                        }
                        return;
                    }
                },
                JobStatus::Failed { error } => {
                    let mut jobs = video_jobs().lock().await;
                    if let Some(job) = jobs.get_mut(&job_id)
                        && matches!(job.state, VideoJobState::Running)
                    {
                        job.state = VideoJobState::Error { reason: "failed".into(), error: error.to_string() };
                    }
                    return;
                }
                JobStatus::Cancelled => {
                    let mut jobs = video_jobs().lock().await;
                    if let Some(job) = jobs.get_mut(&job_id)
                        && matches!(job.state, VideoJobState::Running)
                    {
                        job.state = VideoJobState::Error {
                            reason: "cancelled".into(),
                            error: "The provider cancelled the job".into(),
                        };
                    }
                    return;
                }
                JobStatus::Expired => {
                    let mut jobs = video_jobs().lock().await;
                    if let Some(job) = jobs.get_mut(&job_id)
                        && matches!(job.state, VideoJobState::Running)
                    {
                        job.state = VideoJobState::Error {
                            reason: "expired".into(),
                            error: "The provider expired the job".into(),
                        };
                    }
                    return;
                }
            }
        }
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        // Stop polling if the job was finished elsewhere.
        let still_running = {
            let jobs = video_jobs().lock().await;
            matches!(jobs.get(&job_id).map(|job| &job.state), Some(VideoJobState::Running))
        };
        if !still_running {
            return;
        }
    }
}

/// `POST /api/experimental/generate/video`
pub(super) async fn video_create(body: Incoming, store: &Store, root: &str) -> error::Result<(StatusCode, Bytes)> {
    let value = match decode_json(body).await {
        Ok(value) => value,
        Err(reason) => return payload_error(reason).await,
    };
    let Some(reference) = value.get("model").and_then(model_ref_of) else {
        return payload_error("Missing required field: model".into()).await;
    };
    if value.get("prompt").and_then(serde_json::Value::as_str).is_none() {
        return payload_error("Missing required field: prompt".into()).await;
    }
    match missing_reply(&reference, "video", store, root).await? {
        Some(reply) => Ok(reply),
        None => {
            let config = load_config();
            // TS `importPackage`: `@ai-sdk/bytedance` exports no
            // `model(modelID, settings)` (it exposes `createByteDance`),
            // so construction fails with this exact 400.
            if effective_package(&config, &reference) == "aisdk:@ai-sdk/bytedance" {
                return json(
                    StatusCode::BAD_REQUEST,
                    InvalidRequestError {
                        tag: InvalidRequestError::TAG.into(),
                        message: format!(
                            "Cannot initialize {}/{}: Provider package @ai-sdk/bytedance does not export model(modelID, settings)",
                            reference.provider_id.as_str(),
                            reference.id
                        ),
                        kind: None,
                        field: Some("model".into()),
                    },
                );
            }
            let model = match super::runner::video_model_for(&reference, &config) {
                Ok(model) => model,
                Err(message) => return provider_error_reply(&reference, message),
            };
            let client = ai_client();
            let mut request = opencode_ai::media::video::VideoRequest::new(
                model,
                value.get("prompt").and_then(serde_json::Value::as_str).unwrap_or("").to_owned(),
            );
            let asset_of = |file: &serde_json::Value| {
                let data = file.get("data").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
                let mime = file
                    .get("mime")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("application/octet-stream")
                    .to_owned();
                opencode_ai::schema::media::MediaAsset::base64(data, mime)
            };
            if let Some(start) = value.get("start") {
                request = request.start(asset_of(start));
            }
            if let Some(end) = value.get("end") {
                request = request.end(asset_of(end));
            }
            if let Some(references) = value.get("references").and_then(serde_json::Value::as_array) {
                for reference_file in references {
                    request = request.reference(asset_of(reference_file));
                }
            }
            if let Some(duration) = value.get("duration").and_then(serde_json::Value::as_u64) {
                request = request.duration(std::time::Duration::from_secs(duration));
            }
            if let Some(aspect) = value.get("aspect").and_then(serde_json::Value::as_str)
                && let Some(aspect) = aspect_of(aspect)
            {
                request = request.aspect(aspect);
            }
            if let Some(resolution) = value.get("resolution").and_then(serde_json::Value::as_str)
                && let Some(resolution) = resolution_of(resolution)
            {
                request = request.resolution(resolution);
            }
            if let Some(sound) = value.get("sound").and_then(serde_json::Value::as_bool) {
                request = request.sound(sound);
            }
            match client.video().start(request).await {
                Ok(started) => {
                    let job_id = video_job_id();
                    let job = VideoJob {
                        remote_id: started.id.clone(),
                        model: reference.clone(),
                        root: root.to_owned(),
                        state: VideoJobState::Running,
                        created: opencode_util::time::now_ms() as f64,
                    };
                    video_jobs().lock().await.insert(job_id.clone(), job);
                    let remote = started.id.clone();
                    let store_clone = store.clone();
                    let reference_clone = reference.clone();
                    let config_clone = config.clone();
                    let poll_job_id = job_id.clone();
                    tokio::spawn(async move {
                        poll_video(poll_job_id, remote, reference_clone, config_clone, store_clone).await;
                    });
                    json(StatusCode::OK, serde_json::json!({ "data": { "id": job_id, "status": "running" } }))
                }
                Err(error) => provider_error_reply(&reference, error.to_string()),
            }
        }
    }
}

/// `GET /api/experimental/generate/video/:id`
pub(super) async fn video_get(id: &str, store: &Store) -> error::Result<(StatusCode, Bytes)> {
    if !valid_video_id(id) {
        return json(
            StatusCode::BAD_REQUEST,
            InvalidRequestError {
                tag: InvalidRequestError::TAG.into(),
                message: "Expected a string matching the RegExp ^video_[0-9a-f]{12}[0-9A-Za-z]{14}$\n  at [\"id\"]"
                    .into(),
                kind: Some("Params".into()),
                field: None,
            },
        );
    }
    let job = video_jobs().lock().await.get(id).cloned();
    match job {
        Some(job) => match job.state {
            VideoJobState::Running => {
                json(StatusCode::OK, serde_json::json!({ "data": { "id": id, "status": "running" } }))
            }
            VideoJobState::Error { reason, error } => json(
                StatusCode::OK,
                serde_json::json!({ "data": { "id": id, "status": "error", "error": error, "reason": reason } }),
            ),
            VideoJobState::Completed { blobs } => {
                let mut infos = Vec::new();
                for blob_id in &blobs {
                    if let Some(row) = store.blob_get(blob_id).await? {
                        infos.push(super::blob::to_info_pub(&row));
                    }
                }
                json(StatusCode::OK, serde_json::json!({ "data": { "id": id, "status": "completed", "blobs": infos } }))
            }
        },
        None => json(
            StatusCode::NOT_FOUND,
            VideoNotFoundError {
                tag: VideoNotFoundError::TAG.into(),
                video_id: id.to_owned(),
                message: format!("Video not found: {id}"),
            },
        ),
    }
}

fn valid_video_id(id: &str) -> bool {
    let Some(rest) = id.strip_prefix("video_") else { return false };
    if rest.len() != 26 {
        return false;
    }
    let (hex, tail) = rest.split_at(12);
    hex.bytes().all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        && tail.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

/// Decision request fields shared by the HTTP route and the plugin host.
#[derive(Deserialize)]
struct RawDecisions {
    model: ModelRef,
    #[serde(default)]
    #[allow(dead_code)]
    input: Vec<serde_json::Value>,
    questions: Vec<serde_json::Value>,
}

/// `POST /api/experimental/generate/decisions`
pub(super) async fn decisions(body: Incoming, store: &Store, root: &str) -> error::Result<(StatusCode, Bytes)> {
    let value = match decode_json(body).await {
        Ok(value) => value,
        Err(reason) => return payload_error(reason).await,
    };
    match decisions_typed(&value, store, root).await? {
        Ok(data) => json(StatusCode::OK, serde_json::json!({ "data": data })),
        Err(reply) => Ok(reply),
    }
}

/// Typed decisions core shared by the HTTP route and the plugin host
/// (`experimental.generate.decisions`).
async fn decisions_typed(
    value: &serde_json::Value,
    store: &Store,
    root: &str,
) -> error::Result<Result<serde_json::Value, (StatusCode, Bytes)>> {
    let raw: RawDecisions = match serde_json::from_value(value.clone()) {
        Ok(raw) => raw,
        Err(reason) => return payload_error(reason.to_string()).await.map(Result::Err),
    };
    let mut names = std::collections::HashSet::new();
    for question in &raw.questions {
        if let Some(name) = question.get("name").and_then(serde_json::Value::as_str)
            && !names.insert(name.to_owned())
        {
            return json(
                StatusCode::BAD_REQUEST,
                InvalidRequestError {
                    tag: InvalidRequestError::TAG.into(),
                    message: "Decision question names must be unique".into(),
                    kind: None,
                    field: Some("questions".into()),
                },
            )
            .map(Result::Err);
        }
    }
    match missing_reply(&raw.model, "decision", store, root).await? {
        Some(reply) => Ok(Result::Err(reply)),
        None => {
            let config = load_config();
            // TS `importPackage`: the `@ai-sdk/typesafe-ai` package exports
            // no `model(modelID, settings)`, so construction fails with
            // this exact 400 (the native decisions entrypoint works).
            let effective_package = config
                .get("providers")
                .and_then(|providers| providers.get(raw.model.provider_id.as_str()))
                .and_then(|provider| {
                    provider
                        .get("models")
                        .and_then(|models| models.get(raw.model.id.as_str()))
                        .and_then(|model| model.get("package"))
                        .and_then(serde_json::Value::as_str)
                        .map(ToOwned::to_owned)
                        .or_else(|| provider.get("package").and_then(serde_json::Value::as_str).map(ToOwned::to_owned))
                })
                .unwrap_or_default();
            if effective_package == "aisdk:@ai-sdk/typesafe-ai" {
                return json(
                    StatusCode::BAD_REQUEST,
                    InvalidRequestError {
                        tag: InvalidRequestError::TAG.into(),
                        message: format!(
                            "Cannot initialize {}/{}: Provider package @ai-sdk/typesafe-ai does not export model(modelID, settings)",
                            raw.model.provider_id.as_str(),
                            raw.model.id.as_str()
                        ),
                        kind: None,
                        field: Some("model".into()),
                    },
                )
                .map(Result::Err);
            }
            let model = match super::runner::decision_model_for(&raw.model, &config) {
                Ok(model) => model,
                Err(message) => return provider_error_reply(&raw.model, message).map(Result::Err),
            };
            let client = ai_client();
            let mut parts: Vec<opencode_ai::media::decision::DecisionPart> = Vec::new();
            for part in &raw.input {
                match part.get("type").and_then(serde_json::Value::as_str) {
                    Some("text") => parts.push(opencode_ai::media::decision::DecisionPart::text(
                        part.get("text").and_then(serde_json::Value::as_str).unwrap_or("").to_owned(),
                    )),
                    Some("json") => parts.push(opencode_ai::media::decision::DecisionPart::json(
                        part.get("value").cloned().unwrap_or(serde_json::Value::Null),
                    )),
                    Some("file") => {
                        let data = part.get("data").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
                        let mime = part
                            .get("mime")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("application/octet-stream")
                            .to_owned();
                        parts.push(opencode_ai::media::decision::DecisionPart::Media {
                            media: opencode_ai::schema::media::MediaAsset::base64(data, mime),
                            filename: part.get("name").and_then(serde_json::Value::as_str).map(ToOwned::to_owned),
                        });
                    }
                    _ => {}
                }
            }
            #[allow(clippy::too_many_lines)]
            let mut questions: Vec<opencode_ai::media::decision::DecisionQuestion> = Vec::new();
            for question in &raw.questions {
                let name = question.get("name").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
                let instructions =
                    question.get("instructions").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
                match question.get("type").and_then(serde_json::Value::as_str) {
                    Some("choice") => {
                        let choices = question
                            .get("choices")
                            .and_then(serde_json::Value::as_array)
                            .map(|items| {
                                items
                                    .iter()
                                    .map(|item| {
                                        let value = match item.get("value") {
                                            Some(serde_json::Value::Bool(flag)) => {
                                                opencode_ai::media::decision::ChoiceValue::Bool(*flag)
                                            }
                                            _ => opencode_ai::media::decision::ChoiceValue::String(
                                                item.get("value")
                                                    .and_then(serde_json::Value::as_str)
                                                    .unwrap_or("")
                                                    .to_owned(),
                                            ),
                                        };
                                        match item.get("description").and_then(serde_json::Value::as_str) {
                                            Some(description) => {
                                                opencode_ai::media::decision::ChoiceOption::with_description(
                                                    value,
                                                    description.to_owned(),
                                                )
                                            }
                                            None => opencode_ai::media::decision::ChoiceOption::new(value),
                                        }
                                    })
                                    .collect::<Vec<_>>()
                            })
                            .unwrap_or_default();
                        questions.push(opencode_ai::media::decision::DecisionQuestion::choice(
                            name,
                            instructions,
                            choices,
                        ));
                    }
                    Some("score") => {
                        let levels = question
                            .get("levels")
                            .and_then(serde_json::Value::as_array)
                            .map(|items| {
                                items
                                    .iter()
                                    .map(|item| {
                                        let label = item
                                            .get("label")
                                            .and_then(serde_json::Value::as_str)
                                            .unwrap_or("")
                                            .to_owned();
                                        match item.get("description").and_then(serde_json::Value::as_str) {
                                            Some(description) => {
                                                opencode_ai::media::decision::ScoreLevel::with_description(
                                                    label,
                                                    description.to_owned(),
                                                )
                                            }
                                            None => opencode_ai::media::decision::ScoreLevel::new(label),
                                        }
                                    })
                                    .collect::<Vec<_>>()
                            })
                            .unwrap_or_default();
                        questions.push(opencode_ai::media::decision::DecisionQuestion::score(
                            name,
                            instructions,
                            levels,
                        ));
                    }
                    _ => {
                        let criteria =
                            question.get("criteria").map(|value| opencode_ai::media::decision::PredicateCriteria {
                                when_true: value.get("true").and_then(serde_json::Value::as_str).map(ToOwned::to_owned),
                                when_false: value
                                    .get("false")
                                    .and_then(serde_json::Value::as_str)
                                    .map(ToOwned::to_owned),
                            });
                        questions.push(match criteria {
                            Some(criteria) => opencode_ai::media::decision::DecisionQuestion::predicate_with_criteria(
                                name,
                                instructions,
                                criteria,
                            ),
                            None => opencode_ai::media::decision::DecisionQuestion::predicate(name, instructions),
                        });
                    }
                }
            }
            let request = opencode_ai::media::decision::DecisionRequest::new(model, parts, questions);
            match client.decide(request).await {
                Ok(response) => {
                    let answers: Vec<serde_json::Value> = response
                        .answers
                        .iter()
                        .map(|answer| {
                            use opencode_ai::media::decision::DecisionAnswer;
                            match answer {
                                DecisionAnswer::Predicate { name, probability } => {
                                    serde_json::json!({ "type": "predicate", "name": name, "probability": probability })
                                }
                                DecisionAnswer::Choice { name, choice, probabilities, confidence } => {
                                    let choice_value = match choice {
                                        opencode_ai::media::decision::ChoiceValue::Bool(flag) => serde_json::json!(flag),
                                        opencode_ai::media::decision::ChoiceValue::String(text) => serde_json::json!(text),
                                    };
                                    let probs: Vec<serde_json::Value> = probabilities
                                        .iter()
                                        .map(|prob| {
                                            let value = match &prob.value {
                                                opencode_ai::media::decision::ChoiceValue::Bool(flag) => serde_json::json!(flag),
                                                opencode_ai::media::decision::ChoiceValue::String(text) => serde_json::json!(text),
                                            };
                                            serde_json::json!({ "value": value, "probability": prob.probability })
                                        })
                                        .collect();
                                    serde_json::json!({
                                        "type": "choice", "name": name, "choice": choice_value,
                                        "probabilities": probs, "confidence": confidence,
                                    })
                                }
                                DecisionAnswer::Score { name, score, probabilities, confidence } => {
                                    let probs: Vec<serde_json::Value> = probabilities
                                        .iter()
                                        .map(|prob| {
                                            serde_json::json!({ "value": prob.value, "label": prob.label, "probability": prob.probability })
                                        })
                                        .collect();
                                    serde_json::json!({
                                        "type": "score", "name": name, "score": score,
                                        "probabilities": probs, "confidence": confidence,
                                    })
                                }
                                DecisionAnswer::Error { name, reason, message, .. } => {
                                    let reason_text = match reason {
                                        opencode_ai::media::decision::DecisionErrorReason::Refusal => "refusal",
                                        opencode_ai::media::decision::DecisionErrorReason::Unknown => "unknown",
                                    };
                                    let mut value = serde_json::json!({ "type": "error", "name": name, "reason": reason_text });
                                    if let Some(message) = message {
                                        value["message"] = serde_json::json!(message);
                                    }
                                    value
                                }
                            }
                        })
                        .collect();
                    let mut data = serde_json::json!({ "answers": answers });
                    if let Some(usage) = &response.usage {
                        data["tokens"] =
                            serde_json::json!({ "input": usage.input_tokens, "output": usage.output_tokens });
                    }
                    if let Some(native) = &response.native {
                        data["native"] = serde_json::to_value(native).unwrap_or(serde_json::Value::Null);
                    }
                    Ok(Result::Ok(data))
                }
                Err(error) => provider_error_reply(&raw.model, error.to_string()).map(Result::Err),
            }
        }
    }
}

/// Decisions core for the plugin host (`experimental.generate.decisions`).
pub(super) async fn decisions_for_host(
    value: serde_json::Value,
    store: &Store,
    root: &str,
) -> Result<serde_json::Value, String> {
    match decisions_typed(&value, store, root).await {
        Ok(Ok(data)) => Ok(data),
        Ok(Err((_, body))) => Err(reply_message(&body)),
        Err(error) => Err(error.to_string()),
    }
}
