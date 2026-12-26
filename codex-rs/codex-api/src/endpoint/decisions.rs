use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use codex_http_client::HttpClient;
use codex_http_client::RouteAwareRequestError;
use codex_http_client::RouteFailureClass;
use codex_protocol::protocol::System1TransportCode;
use serde::Serialize;
use serde_json::Value;
use serde_json::json;
use thiserror::Error;
use uuid::Uuid;

pub const DECISIONS_URL: &str = "https://api.openai.com/v1/decisions";
const TYPESAFE_URL: &str = "https://api.typesafe.ai/v1/systemone";
const MAX_RESPONSE_BYTES: usize = 16 * 1024;
// A byte cap also bounds tokens per input item without a tokenizer on the step path.
const MAX_INPUT_ITEM_BYTES: usize = 8192;

#[derive(Clone, Copy, Debug, Error, PartialEq, Eq)]
pub enum DecisionsError {
    #[error("Decision backend credentials are missing or empty")]
    Credentials,
    #[error("Decision request parameters are invalid")]
    InvalidRequest,
    #[error("Decision transport failed")]
    Transport,
    #[error("Decision transport failed ({})", .0.as_str())]
    TransportDetails(System1TransportCode),
    #[error("Decision backend returned HTTP {0}")]
    Http(u16),
    #[error("Decision response exceeds the response limit")]
    ResponseTooLarge,
    #[error("Decision backend returned an invalid answer")]
    InvalidResponse,
}

#[derive(Debug, PartialEq, Eq)]
pub struct DecisionsResponse {
    pub choice: String,
    pub usage: Option<DecisionsUsage>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct DecisionsUsage {
    input_tokens: u64,
    output_tokens: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    cached_input_tokens: Option<u64>,
}

#[derive(Clone, Copy)]
enum DecisionBackend {
    OpenAi,
    TypeSafe,
}

// No Debug implementation: credentials and classification evidence are private.
pub struct DecisionsClient {
    client: HttpClient,
    api_key: String,
    backend: DecisionBackend,
    endpoint: Option<String>,
}

impl DecisionsClient {
    pub fn new(client: HttpClient, api_key: String) -> Result<Self, DecisionsError> {
        if api_key.trim().is_empty() {
            return Err(DecisionsError::Credentials);
        }
        Ok(Self {
            client: client.without_request_logging(),
            api_key,
            backend: DecisionBackend::OpenAi,
            endpoint: None,
        })
    }

    pub fn new_typesafe(client: HttpClient, api_key: String) -> Result<Self, DecisionsError> {
        let mut client = Self::new(client, api_key)?;
        client.backend = DecisionBackend::TypeSafe;
        Ok(client)
    }

    pub fn with_endpoint(mut self, endpoint: String) -> Result<Self, DecisionsError> {
        let url = url::Url::parse(&endpoint).map_err(|_| DecisionsError::InvalidRequest)?;
        let loopback = match url.host() {
            Some(url::Host::Domain(host)) => host == "localhost",
            Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
            Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
            None => false,
        };
        if url.host().is_none()
            || !(url.scheme() == "https" || (url.scheme() == "http" && loopback))
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
        {
            return Err(DecisionsError::InvalidRequest);
        }
        self.endpoint = Some(url.to_string());
        Ok(self)
    }

    pub fn backend_name(&self) -> &'static str {
        match self.backend {
            DecisionBackend::OpenAi => "openai",
            DecisionBackend::TypeSafe => "typesafe",
        }
    }

    // Callers bound input size and own the total deadline, cancellation and fallback policy.
    #[tracing::instrument(skip_all)]
    pub async fn choose_effort(
        &self,
        model: &str,
        input: &str,
        instructions: &str,
        choices: &[(String, String)],
        images: &[String],
    ) -> Result<DecisionsResponse, DecisionsError> {
        let url = match self.backend {
            DecisionBackend::OpenAi => DECISIONS_URL,
            DecisionBackend::TypeSafe => TYPESAFE_URL,
        };
        self.choose_effort_at(
            self.endpoint.as_deref().unwrap_or(url),
            model,
            input,
            instructions,
            choices,
            images,
        )
        .await
    }

    #[tracing::instrument(skip_all)]
    async fn choose_effort_at(
        &self,
        url: &str,
        model: &str,
        input: &str,
        instructions: &str,
        choices: &[(String, String)],
        images: &[String],
    ) -> Result<DecisionsResponse, DecisionsError> {
        if model.trim().is_empty()
            || (input.trim().is_empty() && images.is_empty())
            || instructions.trim().is_empty()
            || !(2..=255).contains(&choices.len())
            || choices.iter().any(|(choice, description)| {
                choice.trim().is_empty()
                    || description.trim().is_empty()
                    || description.len() > 8192
            })
            || choices.iter().enumerate().any(|(index, (choice, _))| {
                choices[..index]
                    .iter()
                    .any(|(previous, _)| previous == choice)
            })
        {
            return Err(DecisionsError::InvalidRequest);
        }
        let image = match images {
            [] => None,
            [url] => {
                let (media_type, base64) =
                    url.split_once(",").ok_or(DecisionsError::InvalidRequest)?;
                let mime = match media_type {
                    "data:image/png;base64" => "image/png",
                    "data:image/jpeg;base64" => "image/jpeg",
                    _ => return Err(DecisionsError::InvalidRequest),
                };
                if base64.is_empty() {
                    return Err(DecisionsError::InvalidRequest);
                }
                Some((url, mime, base64))
            }
            _ => return Err(DecisionsError::InvalidRequest),
        };
        let mut chunks = Vec::new();
        let mut remaining = input;
        while !remaining.is_empty() {
            let mut end = remaining.floor_char_boundary(remaining.len().min(MAX_INPUT_ITEM_BYTES));
            if remaining.len() > MAX_INPUT_ITEM_BYTES
                && let Some(newline) = remaining[..end].rfind('\n')
            {
                end = newline + 1;
            }
            let (text, rest) = remaining.split_at(end);
            chunks.push(text);
            remaining = rest;
        }
        let request = self.client.post(url).bearer_auth(&self.api_key);
        let request = match self.backend {
            DecisionBackend::OpenAi => {
                let mut input_items: Vec<_> = chunks.iter().map(|text|
                    json!({"role": "user", "content": [{"type": "input_text", "text": text}]})
                ).collect();
                if let Some((url, _, _)) = image {
                    input_items.insert(
                        0,
                        json!({"role": "user", "content": [
                            {"type": "input_image", "image_url": url, "detail": "low"}
                        ]}),
                    );
                }
                tracing::debug!(
                    input_bytes = input.len(),
                    input_items = input_items.len(),
                    "Decisions input bounded"
                );
                // Move the prepared values instead of serializing them through json! twice.
                let mut body = json!({
                    "model": model,
                    "input": null,
                    "questions": [{
                        "type": "choice",
                        "name": "reasoning_effort",
                        "instructions": instructions,
                        "choices": null
                    }]
                });
                body["input"] = Value::Array(input_items);
                body["questions"][0]["choices"] = choices
                    .iter()
                    .map(|(value, description)| json!({"value": value, "description": description}))
                    .collect();
                request.json(&body)
            }
            DecisionBackend::TypeSafe => {
                let criteria: serde_json::Map<String, Value> = choices
                    .iter()
                    .map(|(choice, description)| {
                        (choice.clone(), Value::String(description.clone()))
                    })
                    .collect();
                let mut body = json!({
                    "model": model,
                    "state": null,
                    "questions": {
                        "reasoning_effort": {
                            "type": "choice",
                            "instructions": instructions,
                            "criteria": null
                        }
                    }
                });
                body["questions"]["reasoning_effort"]["criteria"] = Value::Object(criteria);
                if let Some((_, mime, base64)) = image {
                    let bytes = STANDARD
                        .decode(base64)
                        .map_err(|_| DecisionsError::InvalidRequest)?;
                    let boundary = Uuid::new_v4().simple().to_string();
                    let asset_ref = format!("<system1-image-{boundary}>");
                    // TypeSafe resolves references in state through the multipart request's asset map.
                    chunks.insert(0, &asset_ref);
                    body["state"] = json!(chunks);
                    body["assets"] = json!({asset_ref: {"type": "image", "part": "asset-0"}});
                    let mut multipart = format!(
                        "--{boundary}\r\nContent-Disposition: form-data; name=\"request\"\r\nContent-Type: application/json\r\n\r\n{body}\r\n\
                        --{boundary}\r\nContent-Disposition: form-data; name=\"asset-0\"; filename=\"asset-0\"\r\nContent-Type: {mime}\r\n\r\n"
                    ).into_bytes();
                    multipart.extend_from_slice(&bytes);
                    multipart.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
                    request
                        .header(
                            "content-type",
                            format!("multipart/form-data; boundary={boundary}"),
                        )
                        .header("typesafe-danger-zone-images", "true")
                        .body(multipart)
                } else {
                    body["state"] = if chunks.len() == 1 {
                        input.into()
                    } else {
                        json!(chunks)
                    };
                    request.json(&body)
                }
            }
        };
        let mut response = request
            .send()
            .await
            .map_err(|error| DecisionsError::TransportDetails(classify_send_error(&error)))?;
        if !response.status().is_success() {
            return Err(DecisionsError::Http(response.status().as_u16()));
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|error| {
            DecisionsError::TransportDetails(if error.is_timeout() {
                System1TransportCode::BodyTimeout
            } else {
                System1TransportCode::BodyRead
            })
        })? {
            if bytes.len().saturating_add(chunk.len()) > MAX_RESPONSE_BYTES {
                return Err(DecisionsError::ResponseTooLarge);
            }
            bytes.extend_from_slice(&chunk);
        }
        let body: Value =
            serde_json::from_slice(&bytes).map_err(|_| DecisionsError::InvalidResponse)?;
        let answer = match self.backend {
            DecisionBackend::OpenAi => {
                let answers = body["answers"]
                    .as_array()
                    .ok_or(DecisionsError::InvalidResponse)?;
                if answers.len() != 1 || answers[0]["name"] != "reasoning_effort" {
                    return Err(DecisionsError::InvalidResponse);
                }
                &answers[0]
            }
            DecisionBackend::TypeSafe => {
                let answers = body["answers"]
                    .as_object()
                    .ok_or(DecisionsError::InvalidResponse)?;
                if answers.len() != 1 {
                    return Err(DecisionsError::InvalidResponse);
                }
                answers
                    .get("reasoning_effort")
                    .ok_or(DecisionsError::InvalidResponse)?
            }
        };
        if answer["type"] != "choice" {
            return Err(DecisionsError::InvalidResponse);
        }
        let choice = answer["choice"]
            .as_str()
            .ok_or(DecisionsError::InvalidResponse)?;
        let choice = choices
            .iter()
            .find(|(allowed, _)| allowed.as_str() == choice)
            .map(|(allowed, _)| allowed.clone())
            .ok_or(DecisionsError::InvalidResponse)?;
        // Usage is diagnostic only: a missing or invalid count cannot reject a valid choice.
        let usage = match self.backend {
            DecisionBackend::OpenAi => {
                let usage = &body["usage"];
                usage["input_tokens"]
                    .as_u64()
                    .zip(usage["output_tokens"].as_u64())
                    .map(|(input_tokens, output_tokens)| DecisionsUsage {
                        input_tokens,
                        output_tokens,
                        cached_input_tokens: usage["input_tokens_details"]["cached_tokens"]
                            .as_u64()
                            .filter(|&cached| cached <= input_tokens),
                    })
            }
            DecisionBackend::TypeSafe => None,
        };
        Ok(DecisionsResponse { choice, usage })
    }
}

// Reuse the HTTP layer's typed classifier, never its potentially sensitive messages.
fn classify_send_error(error: &RouteAwareRequestError) -> System1TransportCode {
    use System1TransportCode as Code;
    match error.failure_class() {
        Some(RouteFailureClass::ConnectTimeout) => return Code::SendTimeout,
        Some(RouteFailureClass::TlsError) => return Code::SendTls,
        Some(RouteFailureClass::ProxyAuthenticationRequired) => {
            return Code::SendProxyAuthentication;
        }
        Some(RouteFailureClass::InvalidProxyConfig | RouteFailureClass::UnsupportedProxyScheme) => {
            return Code::SendProxyConfiguration;
        }
        Some(RouteFailureClass::ProxyResolutionUnavailable | RouteFailureClass::ResolverError) => {
            return Code::SendProxyResolution;
        }
        None => {}
    }
    match error {
        RouteAwareRequestError::Policy(_) => Code::SendPolicy,
        RouteAwareRequestError::Build(_) => Code::SendBuild,
        RouteAwareRequestError::UnsupportedRedirectScheme(_)
        | RouteAwareRequestError::TooManyRedirects => Code::SendRedirect,
        RouteAwareRequestError::Request(error) if error.is_connect() => Code::SendConnect,
        RouteAwareRequestError::Request(error) if error.is_builder() => Code::SendBuild,
        RouteAwareRequestError::Route(_) | RouteAwareRequestError::Request(_) => Code::SendOther,
        RouteAwareRequestError::Timeout => Code::SendTimeout,
    }
}

#[cfg(test)]
#[path = "decisions_tests.rs"]
mod tests;
