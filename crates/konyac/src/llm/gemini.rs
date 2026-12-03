use super::{
    DriverRequest, HistoryRole, PreparedRequest, ProviderErrorFields, SseAction, StreamFormat,
    apply_custom_headers, combine_system_prompt, provider_error_from_fields, sensitive_header,
    serialize_body, stream_headers,
};
use crate::api::{ErrorCode, KonyacError};
use crate::config::ServiceConfig;
use reqwest::Url;
use reqwest::header::{HeaderMap, HeaderName};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::borrow::Cow;

/// Google Gemini Interactions API driver.
pub struct GeminiDriver {
    endpoint_url: String,
    headers: HeaderMap,
    max_tokens: Option<u32>,
}

#[derive(Serialize)]
struct GeminiTextPart<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    text: &'a str,
}

#[derive(Serialize)]
struct GeminiTurn<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    content: Vec<GeminiTextPart<'a>>,
}

#[derive(Serialize)]
struct GeminiResponseFormat<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    mime_type: &'static str,
    schema: &'a Value,
}

#[derive(Serialize)]
struct GeminiGenerationConfig<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    max_output_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    thinking_level: Option<&'a str>,
}

#[derive(Serialize)]
struct GeminiRequest<'a> {
    model: &'a str,
    input: Vec<GeminiTurn<'a>>,
    stream: bool,
    store: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    system_instruction: Option<Cow<'a, str>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    response_format: Option<GeminiResponseFormat<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    generation_config: Option<GeminiGenerationConfig<'a>>,
}

#[derive(Deserialize)]
struct GeminiStepPart<'a> {
    #[serde(default, rename = "type")]
    part_type: Option<Cow<'a, str>>,
    #[serde(default)]
    text: Option<Cow<'a, str>>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum GeminiStepContent<'a> {
    Parts(#[serde(borrow)] Vec<GeminiStepPart<'a>>),
    Other(serde::de::IgnoredAny),
}

#[derive(Deserialize)]
struct GeminiStep<'a> {
    #[serde(default, rename = "type")]
    step_type: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    content: Option<GeminiStepContent<'a>>,
}

#[derive(Deserialize)]
struct GeminiDelta<'a> {
    #[serde(default, rename = "type")]
    delta_type: Option<Cow<'a, str>>,
    #[serde(default)]
    text: Option<Cow<'a, str>>,
}

#[derive(Deserialize)]
struct GeminiInteraction<'a> {
    #[serde(default)]
    status: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    error: Option<ProviderErrorFields<'a>>,
    #[serde(default, borrow)]
    errors: Vec<ProviderErrorFields<'a>>,
}

#[derive(Deserialize)]
struct GeminiSseEvent<'a> {
    #[serde(default)]
    event_type: Option<Cow<'a, str>>,
    #[serde(default)]
    status: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    error: Option<ProviderErrorFields<'a>>,
    #[serde(default, borrow)]
    step: Option<GeminiStep<'a>>,
    #[serde(default, borrow)]
    delta: Option<GeminiDelta<'a>>,
    #[serde(default, borrow)]
    interaction: Option<GeminiInteraction<'a>>,
}

impl GeminiDriver {
    pub fn new(config: &ServiceConfig) -> Result<Self, String> {
        let mut headers = stream_headers();
        if let Some(key) = config.api_key.as_deref() {
            let key = key.trim();
            if !key.is_empty() {
                headers.insert(
                    HeaderName::from_static("x-goog-api-key"),
                    sensitive_header(key)?,
                );
            }
        }
        apply_custom_headers(&mut headers, &config.headers)?;
        Ok(Self {
            endpoint_url: interactions_url(&config.base_url),
            headers,
            max_tokens: config.max_tokens,
        })
    }

    pub(super) fn prepare_request(
        &self,
        request: DriverRequest<'_>,
    ) -> Result<PreparedRequest<'_>, KonyacError> {
        let DriverRequest {
            model,
            target_lang: _,
            system_prompt,
            extra_prompt,
            history,
            text,
            thinking,
            response_schema,
            cache_key: _,
        } = request;

        let mut input = Vec::with_capacity(history.len() + 1);
        for message in history {
            let kind = match message.role {
                HistoryRole::User => "user_input",
                HistoryRole::Assistant => "model_output",
            };
            input.push(GeminiTurn {
                kind,
                content: vec![GeminiTextPart {
                    kind: "text",
                    text: message.content,
                }],
            });
        }

        input.push(GeminiTurn {
            kind: "user_input",
            content: vec![GeminiTextPart { kind: "text", text }],
        });

        let combined_system = combine_system_prompt(system_prompt, extra_prompt);
        let system_instruction = (!combined_system.trim().is_empty()).then_some(combined_system);

        let generation_config =
            (self.max_tokens.is_some() || thinking.is_some()).then(|| GeminiGenerationConfig {
                max_output_tokens: self.max_tokens,
                thinking_level: thinking.map(|level| level.as_str()),
            });

        let payload = GeminiRequest {
            model: model.trim_start_matches("models/"),
            input,
            stream: true,
            store: false,
            system_instruction,
            response_format: response_schema.map(|schema| GeminiResponseFormat {
                kind: "text",
                mime_type: "application/json",
                schema,
            }),
            generation_config,
        };

        Ok(PreparedRequest {
            endpoint_url: &self.endpoint_url,
            headers: &self.headers,
            body: serialize_body(&payload)?,
            stream_format: StreamFormat::Gemini,
        })
    }

    #[cfg(test)]
    fn build_request(
        &self,
        client: &reqwest::Client,
        request: DriverRequest<'_>,
    ) -> reqwest::RequestBuilder {
        let prepared = self.prepare_request(request).unwrap();
        client
            .post(prepared.endpoint_url)
            .headers(prepared.headers.clone())
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(prepared.body)
    }
}

fn interactions_url(base_url: &str) -> String {
    let Ok(mut url) = Url::parse(base_url) else {
        return base_url.to_string();
    };
    let path = url.path().trim_end_matches('/');
    let new_path = if path.ends_with("/interactions") {
        path.to_owned()
    } else if path.ends_with("/v1") || path.ends_with("/v1beta") {
        format!("{path}/interactions")
    } else {
        format!("{path}/v1/interactions")
    };
    url.set_path(&new_path);
    url.into()
}

pub(super) fn parse_sse_event(event_type: &str, data: &str) -> SseAction {
    if event_type == "done" || data.trim().is_empty() {
        return SseAction::Ignore;
    }
    let val: GeminiSseEvent<'_> = match serde_json::from_str(data) {
        Ok(val) => val,
        Err(error) => {
            return SseAction::error(
                ErrorCode::UpstreamError,
                format!("Invalid Gemini stream event: {error}"),
            );
        }
    };
    if let Some(error) = val.error.as_ref() {
        return SseAction::Finish(Err(provider_error_from_fields("Gemini", error)));
    }

    match val.event_type.as_deref().unwrap_or(event_type) {
        "step.start" => {
            let Some(step) = val
                .step
                .as_ref()
                .filter(|s| s.step_type.as_deref() == Some("model_output"))
            else {
                return SseAction::Ignore;
            };
            let Some(GeminiStepContent::Parts(parts)) = step.content.as_ref() else {
                return SseAction::Ignore;
            };
            let text: String = parts
                .iter()
                .filter(|part| part.part_type.as_deref() == Some("text"))
                .filter_map(|part| part.text.as_deref())
                .collect();
            if text.is_empty() {
                SseAction::Ignore
            } else {
                SseAction::Text(text)
            }
        }
        "step.delta" => match val.delta.as_ref() {
            Some(delta) if delta.delta_type.as_deref() == Some("text") => {
                match delta.text.as_deref() {
                    Some(text) if !text.is_empty() => SseAction::Text(text.to_owned()),
                    _ => SseAction::Ignore,
                }
            }
            _ => SseAction::Ignore,
        },
        "interaction.completed" => {
            let status = val
                .interaction
                .as_ref()
                .and_then(|i| i.status.as_deref())
                .or(val.status.as_deref());
            match status {
                Some("completed") => SseAction::Finish(Ok(())),
                _ => {
                    if let Some(err) = val
                        .interaction
                        .as_ref()
                        .and_then(|i| i.error.as_ref().or_else(|| i.errors.first()))
                    {
                        return SseAction::Finish(Err(provider_error_from_fields("Gemini", err)));
                    }
                    match status {
                        Some(status) => terminal_error(status),
                        None => SseAction::error(
                            ErrorCode::UpstreamError,
                            "Gemini completed without a status",
                        ),
                    }
                }
            }
        }
        "interaction.status_update" => match val.status.as_deref() {
            Some(status @ ("incomplete" | "requires_continuation" | "cancelled" | "failed")) => {
                terminal_error(status)
            }
            _ => SseAction::Ignore,
        },
        "error" => SseAction::error(ErrorCode::UpstreamError, "Unknown Gemini interaction error"),
        _ => SseAction::Ignore,
    }
}

fn terminal_error(status: &str) -> SseAction {
    let code = match status {
        "incomplete" | "requires_continuation" => ErrorCode::OutputTruncated,
        "cancelled" => ErrorCode::UpstreamInterrupted,
        _ => ErrorCode::UpstreamError,
    };
    SseAction::error(
        code,
        format!("Gemini interaction ended with status={status}"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::ThinkingLevel;
    use crate::config::Protocol;
    use crate::llm::{ChatMessage, request_json};
    use serde_json::json;

    #[test]
    fn builds_stateless_interactions_with_text_history() {
        let mut cfg = ServiceConfig::test(
            "gemini-test",
            Protocol::Gemini,
            "https://generativelanguage.googleapis.com",
        );
        cfg.api_key = Some("test-key".into());
        let driver = GeminiDriver::new(&cfg).unwrap();
        let client = reqwest::Client::new();
        let history = [ChatMessage {
            role: HistoryRole::Assistant,
            content: "previous translation",
        }];
        let request = driver
            .build_request(
                &client,
                DriverRequest {
                    model: "models/gemini-3.8-flash",
                    target_lang: "zh-CN",
                    system_prompt: "sys",
                    history: &history,
                    text: "hi",
                    ..Default::default()
                },
            )
            .build()
            .unwrap();
        assert_eq!(
            request.url().as_str(),
            "https://generativelanguage.googleapis.com/v1/interactions"
        );
        assert_eq!(request.headers()["x-goog-api-key"], "test-key");
        assert!(request.headers()["x-goog-api-key"].is_sensitive());

        let mut bad_cfg = cfg.clone();
        bad_cfg.api_key = Some("bad\nkey".into());
        assert!(GeminiDriver::new(&bad_cfg).is_err());

        assert_eq!(
            request_json(&request),
            json!({
                "model": "gemini-3.8-flash",
                "system_instruction": "sys",
                "stream": true,
                "store": false,
                "input": [
                    {"type":"model_output","content":[{"type":"text","text":"previous translation"}]},
                    {"type":"user_input","content":[{"type":"text","text":"hi"}]}
                ]
            })
        );

        cfg.max_tokens = Some(4096);
        cfg.headers.insert("X-Tenant".into(), "team-a".into());
        let enhanced_driver = GeminiDriver::new(&cfg).unwrap();
        let schema = json!({"type": "object", "properties": {"translation": {"type": "string"}}});
        let req2 = enhanced_driver
            .build_request(
                &client,
                DriverRequest {
                    model: "gemini-3.8-flash",
                    target_lang: "zh-CN",
                    system_prompt: "sys",
                    text: "hi",
                    thinking: Some(ThinkingLevel::High),
                    response_schema: Some(&schema),
                    ..Default::default()
                },
            )
            .build()
            .unwrap();
        assert_eq!(req2.headers()["x-tenant"], "team-a");
        assert!(req2.headers()["x-tenant"].is_sensitive());
        let body2 = request_json(&req2);
        assert_eq!(
            body2["generation_config"],
            json!({"max_output_tokens": 4096, "thinking_level": "high"})
        );
        assert_eq!(
            body2.pointer("/response_format"),
            Some(&json!({"type": "text", "mime_type": "application/json", "schema": schema}))
        );
        assert!(body2.get("tools").is_none() && body2.get("tool_choice").is_none());
        assert_eq!(
            body2["input"][0],
            json!({
                "type": "user_input",
                "content": [
                    {"type": "text", "text": "hi"}
                ]
            })
        );
    }

    #[test]
    fn resolves_interactions_endpoints() {
        for (base, expected) in [
            (
                "https://example.test/proxy/",
                "https://example.test/proxy/v1/interactions",
            ),
            (
                "https://example.test/proxy/v1",
                "https://example.test/proxy/v1/interactions",
            ),
            (
                "https://generativelanguage.googleapis.com/v1beta",
                "https://generativelanguage.googleapis.com/v1beta/interactions",
            ),
            (
                "https://example.test/proxy/v1/interactions/?key=1",
                "https://example.test/proxy/v1/interactions?key=1",
            ),
        ] {
            assert_eq!(interactions_url(base), expected);
        }
    }

    #[test]
    fn reads_interaction_output_and_terminal_events() {
        assert!(matches!(
            parse_sse_event("step.start", r#"{"step":{"type":"model_output","content":[{"type":"text","text":"Hello"},{"type":"text","text":" world"}]}}"#),
            SseAction::Text(text) if text == "Hello world"
        ));
        assert!(matches!(
            parse_sse_event("message", r#"{"event_type":"step.delta","delta":{"type":"text","text":"!"}}"#),
            SseAction::Text(text) if text == "!"
        ));
        assert!(matches!(
            parse_sse_event(
                "step.delta",
                r#"{"delta":{"type":"thought_summary","content":{"type":"text","text":"thinking"}}}"#
            ),
            SseAction::Ignore
        ));
        assert!(matches!(
            parse_sse_event(
                "interaction.completed",
                r#"{"interaction":{"status":"completed"}}"#
            ),
            SseAction::Finish(Ok(()))
        ));
        // Completed status with diagnostic errors array still succeeds.
        assert!(matches!(
            parse_sse_event(
                "interaction.completed",
                r#"{"interaction":{"status":"completed","errors":[{"code":"minor","message":"diag"}]}}"#
            ),
            SseAction::Finish(Ok(()))
        ));
        // Failed status with interaction.errors[0] extracts provider error.
        assert!(matches!(
            parse_sse_event(
                "interaction.completed",
                r#"{"interaction":{"status":"failed","errors":[{"code":"RESOURCE_EXHAUSTED","message":"quota"}]}}"#
            ),
            SseAction::Finish(Err(error)) if error.code == ErrorCode::RateLimited
        ));
        assert!(matches!(
            parse_sse_event(
                "interaction.completed",
                r#"{"interaction":{"status":"incomplete"}}"#
            ),
            SseAction::Finish(Err(error)) if error.code == ErrorCode::OutputTruncated
        ));
        assert!(matches!(
            parse_sse_event(
                "error",
                r#"{"error":{"code":"rate_limit_exceeded","message":"quota"}}"#
            ),
            SseAction::Finish(Err(error)) if error.code == ErrorCode::RateLimited
        ));
        assert!(matches!(
            parse_sse_event(
                "error",
                r#"{"error":{"code":"gateway_timeout","message":"deadline"}}"#
            ),
            SseAction::Finish(Err(error)) if error.code == ErrorCode::UpstreamTimeout
        ));
        assert!(matches!(
            parse_sse_event("error", r#"{"error":{"code":"safety","message":"blocked"}}"#),
            SseAction::Finish(Err(error)) if error.code == ErrorCode::ContentBlocked
        ));
        assert!(matches!(
            parse_sse_event(
                "step.start",
                r#"{"step":{"type":"thought","content":{"unexpected":true}}}"#
            ),
            SseAction::Ignore
        ));
        assert!(matches!(
            parse_sse_event(
                "interaction.status_update",
                r#"{"event_type":"interaction.status_update","status":"failed"}"#
            ),
            SseAction::Finish(Err(error)) if error.code == ErrorCode::UpstreamError
        ));
    }
}
