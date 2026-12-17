//! xAI Grok text (`/v1/responses`) and image generation (`/v1/images/generations`) provider (`xai`).

use futures_util::future::BoxFuture;
use serde_json::{Map, Value, json};

use super::{OpenAiProvider, map_http_error};
use crate::ai::config::{OpenAi, Xai};
use crate::ai::error::ProviderError;
use crate::ai::image::{GeneratedImage, ImageProviderResponse, ImageQuality, ImageRequest, ImageUsage};
use crate::ai::media::decode_base64;
use crate::ai::provider::{ImageProvider, TextProvider};
use crate::ai::step::{StepRequest, StepResponse, StepStream};
use crate::http::client;
use crate::{Error, Result};

pub(crate) struct XaiProvider {
    name: String,
    config: Xai,
    responses: OpenAiProvider,
}

impl XaiProvider {
    pub(crate) fn new(name: &str, config: Xai) -> Self {
        let openai_config = OpenAi {
            api_key: config.api_key.clone(),
            base_url: config.base_url.clone(),
            organization: None,
            project: None,
            default_model: config.default_model.clone(),
            cheapest_model: config.cheapest_model.clone(),
            smartest_model: config.smartest_model.clone(),
            embedding_model: String::new(),
            embedding_dimensions: None,
            image_model: config.image_model.clone(),
            audio_model: String::new(),
            transcription_model: String::new(),
        };
        let responses = OpenAiProvider::for_xai(name, openai_config, config.headers.clone());
        Self {
            name: name.to_owned(),
            config,
            responses,
        }
    }

    fn api_key(&self) -> Result<&str> {
        self.config
            .api_key
            .as_deref()
            .filter(|k| !k.is_empty())
            .ok_or_else(|| Error::msg(format!("AI provider `{}` has no `XAI_API_KEY` configured", self.name)))
    }

    fn images_endpoint(&self) -> String {
        format!("{}/images/generations", self.config.base_url.trim_end_matches('/'))
    }

    async fn generate(&self, request: &ImageRequest) -> Result<ImageProviderResponse> {
        if !request.attachments.is_empty() {
            return Err(Error::msg(
                "xAI image generation doesn't support reference image attachments; use `openai` or `gemini`",
            ));
        }

        let api_key = self.api_key()?;
        let mut body = Map::new();
        body.extend(request.provider_options.clone());
        body.insert("model".into(), json!(request.model));
        body.insert("prompt".into(), json!(request.prompt));
        body.entry("response_format").or_insert_with(|| json!("b64_json"));

        if let Some(size) = &request.size {
            body.insert("aspect_ratio".into(), json!(size.as_str()));
        }
        if let Some(quality) = request.quality {
            let resolution = match quality {
                ImageQuality::Low => "1k",
                ImageQuality::Medium | ImageQuality::High => "2k",
            };
            body.insert("resolution".into(), json!(resolution));
        }

        let mut req = client::post(self.images_endpoint())
            .token(api_key)
            .json(Value::Object(body))
            .total_timeout(request.timeout);
        for (name, value) in &self.config.headers {
            req = req.header(name, value);
        }
        for (name, value) in &request.headers {
            req = req.header(name, value);
        }

        let response = req.await?;
        if !response.successful() {
            return Err(map_xai_http_error(&self.name, &response));
        }

        let payload: Value = response.json().map_err(|error| {
            Error::from(ProviderError::new(
                &self.name,
                Some(response.status().as_u16()),
                format!("invalid xAI image response JSON: {error}"),
                false,
            ))
        })?;

        let items = payload.get("data").and_then(Value::as_array).ok_or_else(|| {
            Error::from(ProviderError::new(
                &self.name,
                None,
                "xAI image response missing `data` array",
                false,
            ))
        })?;

        let mut images = Vec::with_capacity(items.len());
        for item in items {
            let encoded = item.get("b64_json").and_then(Value::as_str).ok_or_else(|| {
                Error::from(ProviderError::new(
                    &self.name,
                    None,
                    "xAI image item missing `b64_json` field",
                    false,
                ))
            })?;
            let bytes = decode_base64(&self.name, encoded, "image")?;
            images.push(GeneratedImage::new(bytes, "image/jpeg"));
        }

        Ok(ImageProviderResponse {
            images,
            usage: ImageUsage::default(),
            model: request.model.clone(),
        })
    }
}

impl ImageProvider for XaiProvider {
    fn generate_image<'a>(&'a self, request: &'a ImageRequest) -> BoxFuture<'a, Result<ImageProviderResponse>> {
        Box::pin(self.generate(request))
    }
}

impl TextProvider for XaiProvider {
    async fn stream_step(&self, request: &StepRequest) -> Result<StepStream> {
        self.responses.stream_step(request).await
    }

    async fn generate_step(&self, request: &StepRequest) -> Result<StepResponse> {
        self.responses.generate_step(request).await
    }
}

fn map_xai_http_error(provider: &str, response: &client::Response) -> Error {
    if response.status().as_u16() == 400
        && let Ok(payload) = response.json::<Value>()
        && let Some(message) = payload.get("error").and_then(Value::as_str)
        && message.starts_with("Incorrect API key")
    {
        return Error::from(ProviderError::new(provider, Some(400), message, false));
    }
    map_http_error(provider, response)
}
