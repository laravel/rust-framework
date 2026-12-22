//! Cohere, Voyage AI, and Jina reranking provider. Their `/rerank` endpoints share one format and
//! differ only in the names of two fields.

use std::collections::BTreeMap;

use futures_util::future::BoxFuture;
use serde_json::{Value, json};

use super::map_http_error;
use crate::ai::config::{Cohere, Jina, VoyageAi};
use crate::ai::error::ProviderError;
use crate::ai::message::Usage;
use crate::ai::provider::RerankingProvider;
use crate::ai::reranking::{Ranking, RerankingProviderResponse, RerankingRequest};
use crate::http::client;
use crate::{Error, Result};

pub(crate) struct RerankEndpointProvider {
    name: String,
    api_key: Option<String>,
    api_key_variable: &'static str,
    base_url: String,
    headers: BTreeMap<String, String>,
    limit_field: &'static str,
    results_field: &'static str,
}

impl RerankEndpointProvider {
    pub(crate) fn cohere(name: &str, config: Cohere) -> Self {
        Self {
            name: name.to_owned(),
            api_key: config.api_key,
            api_key_variable: "COHERE_API_KEY",
            base_url: config.base_url,
            headers: config.headers,
            limit_field: "top_n",
            results_field: "results",
        }
    }

    pub(crate) fn voyage_ai(name: &str, config: VoyageAi) -> Self {
        Self {
            name: name.to_owned(),
            api_key: config.api_key,
            api_key_variable: "VOYAGEAI_API_KEY",
            base_url: config.base_url,
            headers: config.headers,
            limit_field: "top_k",
            results_field: "data",
        }
    }

    pub(crate) fn jina(name: &str, config: Jina) -> Self {
        Self {
            name: name.to_owned(),
            api_key: config.api_key,
            api_key_variable: "JINA_API_KEY",
            base_url: config.base_url,
            headers: config.headers,
            limit_field: "top_n",
            results_field: "results",
        }
    }

    fn api_key(&self) -> Result<&str> {
        self.api_key.as_deref().filter(|key| !key.is_empty()).ok_or_else(|| {
            Error::msg(format!(
                "AI provider `{}` has no `{}` configured",
                self.name, self.api_key_variable
            ))
        })
    }

    async fn send(&self, request: &RerankingRequest<'_>) -> Result<RerankingProviderResponse> {
        let mut body = request.provider_options.clone();
        body.insert("model".into(), json!(request.model));
        body.insert("query".into(), json!(request.query));
        body.insert("documents".into(), json!(request.documents));
        if let Some(limit) = request.limit {
            body.insert(self.limit_field.into(), json!(limit));
        }

        let mut req = client::post(format!("{}/rerank", self.base_url.trim_end_matches('/')))
            .header("authorization", format!("Bearer {}", self.api_key()?))
            .json(Value::Object(body))
            .total_timeout(request.timeout);
        for (name, value) in self.headers.iter().chain(request.headers) {
            req = req.header(name, value);
        }

        let response = req.await?;
        if !response.successful() {
            return Err(map_http_error(&self.name, &response));
        }

        let payload: Value = response
            .json()
            .map_err(|error| self.invalid_response(format!("invalid reranking response JSON: {error}")))?;

        self.parse_response(request.model, &payload)
    }

    fn parse_response(&self, requested_model: &str, payload: &Value) -> Result<RerankingProviderResponse> {
        let rankings = payload
            .get(self.results_field)
            .and_then(Value::as_array)
            .ok_or_else(|| self.invalid_response(format!("reranking response missing `{}` array", self.results_field)))?
            .iter()
            .map(|result| {
                parse_ranking(result).ok_or_else(|| {
                    self.invalid_response("reranking result missing `index` or `relevance_score`".to_owned())
                })
            })
            .collect::<Result<Vec<_>>>()?;

        // Cohere reports its billed tokens as a JSON double...
        let input_tokens = payload
            .pointer("/usage/total_tokens")
            .or_else(|| payload.pointer("/meta/billed_units/input_tokens"))
            .and_then(Value::as_f64)
            .unwrap_or(0.0) as u64;

        Ok(RerankingProviderResponse {
            rankings,
            usage: Usage {
                input_tokens,
                ..Usage::default()
            },
            model: payload
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or(requested_model)
                .to_owned(),
        })
    }

    fn invalid_response(&self, message: String) -> Error {
        Error::from(ProviderError::new(&self.name, None, message, false))
    }
}

impl RerankingProvider for RerankEndpointProvider {
    fn rerank<'a>(&'a self, request: &'a RerankingRequest<'a>) -> BoxFuture<'a, Result<RerankingProviderResponse>> {
        Box::pin(self.send(request))
    }
}

fn parse_ranking(result: &Value) -> Option<Ranking> {
    let index = usize::try_from(result.get("index")?.as_u64()?).ok()?;
    let score = result.get("relevance_score")?.as_f64()?;

    Some((index, score))
}
