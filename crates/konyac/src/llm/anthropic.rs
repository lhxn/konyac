use super::{
    DriverRequest, HistoryRole, PreparedRequest, ProviderErrorFields, SseAction, StreamFormat,
    apply_custom_headers, combine_system_prompt, provider_error_from_fields, sensitive_header,
    serialize_body, stream_headers,
};
use crate::api::{ErrorCode, KonyacError, ThinkingLevel};
use crate::config::ServiceConfig;
use reqwest::Url;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::borrow::Cow;

const DEFAULT_MAX_TOKENS: u32 = 8192;

/// Anthropic Messages protocol driver.
pub struct AnthropicDriver {
    endpoint_url: String,
    headers: HeaderMap,
    max_tokens: u32,
    prompt_cache: bool,
}

#[derive(Serialize)]
struct CacheControl {
    #[serde(rename = "type")]
    kind: &'static str,
}

const EPHEMERAL_CACHE: CacheControl = CacheControl { kind: "ephemeral" };

#[derive(Serialize)]
struct AnthropicTextBlock<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    text: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    cache_control: Option<CacheControl>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum AnthropicContent<'a> {
    Text(&'a str),
    TextBlocks(Vec<AnthropicTextBlock<'a>>),
}

#[derive(Serialize)]
struct AnthropicMessage<'a> {
    role: &'static str,
    content: AnthropicContent<'a>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum AnthropicSystem<'a> {
    Text(Cow<'a, str>),
    Blocks(Vec<AnthropicTextBlock<'a>>),
}

#[derive(Serialize)]
struct AnthropicFormat<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    schema: &'a Value,
}

#[derive(Serialize)]
struct AnthropicOutputConfig<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    effort: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    format: Option<AnthropicFormat<'a>>,
}

#[derive(Serialize)]
struct AnthropicRequest<'a> {
    model: &'a str,
    messages: Vec<AnthropicMessage<'a>>,
    max_tokens: u32,
    stream: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    system: Option<AnthropicSystem<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    output_config: Option<AnthropicOutputConfig<'a>>,
}

#[derive(Deserialize)]
struct AnthropicDelta<'a> {
    #[serde(default, rename = "type")]
    delta_type: Option<Cow<'a, str>>,
    #[serde(default)]
    text: Option<Cow<'a, str>>,
    #[serde(default)]
    stop_reason: Option<Cow<'a, str>>,
}

#[derive(Deserialize)]
struct AnthropicSseEvent<'a> {
    #[serde(default, rename = "type")]
    event_type: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    delta: Option<AnthropicDelta<'a>>,
    #[serde(default, borrow)]
    error: Option<ProviderErrorFields<'a>>,
}

impl AnthropicDriver {
    pub fn new(config: &ServiceConfig) -> Result<Self, String> {
        let mut headers = stream_headers();
        headers.insert(
            HeaderName::from_static("anthropic-version"),
            HeaderValue::from_static("2026-10-21"),
        );

        if let Some(key) = config.api_key.as_deref() {
            let trimmed = key.trim();
            if !trimmed.is_empty() {
                headers.insert(
                    HeaderName::from_static("x-api-key"),
                    sensitive_header(trimmed)?,
                );
            }
        }
        apply_custom_headers(&mut headers, &config.headers)?;

        Ok(Self {
            endpoint_url: messages_url(&config.base_url),
            headers,
            max_tokens: config.max_tokens.unwrap_or(DEFAULT_MAX_TOKENS),
            prompt_cache: config.prompt_cache,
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

        if let Some(first) = history.first()
            && first.role == HistoryRole::Assistant
        {
            return Err(KonyacError::new(
                ErrorCode::InvalidRequest,
                "Field 'history[0].role' must be 'user' for Anthropic services",
            ));
        }
        for (idx, message) in history.iter().enumerate() {
            if message.content.trim().is_empty() {
                return Err(KonyacError::new(
                    ErrorCode::InvalidRequest,
                    format!(
                        "Field 'history[{idx}].content' cannot be empty for Anthropic services"
                    ),
                ));
            }
        }

        let mut messages = Vec::with_capacity(history.len() + 1);
        let last_history = history.len().saturating_sub(1);
        for (idx, message) in history.iter().enumerate() {
            let content = if self.prompt_cache && idx == last_history {
                AnthropicContent::TextBlocks(vec![AnthropicTextBlock {
                    kind: "text",
                    text: message.content,
                    cache_control: Some(EPHEMERAL_CACHE),
                }])
            } else {
                AnthropicContent::Text(message.content)
            };
            messages.push(AnthropicMessage {
                role: message.role.as_str(),
                content,
            });
        }

        messages.push(AnthropicMessage {
            role: "user",
            content: AnthropicContent::Text(text),
        });

        let has_base_system = !system_prompt.trim().is_empty();
        let system = if self.prompt_cache {
            let mut blocks = Vec::new();
            if has_base_system {
                blocks.push(AnthropicTextBlock {
                    kind: "text",
                    text: system_prompt,
                    cache_control: Some(EPHEMERAL_CACHE),
                });
            }
            if let Some(extra) = extra_prompt {
                blocks.push(AnthropicTextBlock {
                    kind: "text",
                    text: extra,
                    cache_control: None,
                });
            }
            (!blocks.is_empty()).then_some(AnthropicSystem::Blocks(blocks))
        } else {
            let combined = combine_system_prompt(system_prompt, extra_prompt);
            (!combined.trim().is_empty()).then_some(AnthropicSystem::Text(combined))
        };

        let effort = thinking.map(|level| match level {
            ThinkingLevel::Minimal | ThinkingLevel::Low => "low",
            ThinkingLevel::Medium => "medium",
            ThinkingLevel::High => "high",
        });
        let format = response_schema.map(|schema| AnthropicFormat {
            kind: "json_schema",
            schema,
        });
        let output_config = (effort.is_some() || format.is_some())
            .then_some(AnthropicOutputConfig { effort, format });

        let payload = AnthropicRequest {
            model,
            messages,
            max_tokens: self.max_tokens,
            stream: true,
            system,
            output_config,
        };

        Ok(PreparedRequest {
            endpoint_url: &self.endpoint_url,
            headers: &self.headers,
            body: serialize_body(&payload)?,
            stream_format: StreamFormat::Anthropic,
        })
    }

    #[cfg(test)]
    fn build_request(
        &self,
        client: &reqwest::Client,
        request: DriverRequest<'_>,
    ) -> Result<reqwest::RequestBuilder, KonyacError> {
        let prepared = self.prepare_request(request)?;
        Ok(client
            .post(prepared.endpoint_url)
            .headers(prepared.headers.clone())
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(prepared.body))
    }
}

fn messages_url(base_url: &str) -> String {
    let Ok(mut url) = Url::parse(base_url) else {
        return base_url.to_string();
    };
    let path = url.path().trim_end_matches('/');
    let endpoint = if path.is_empty()
        && url
            .host_str()
            .is_some_and(|host| host.eq_ignore_ascii_case("api.anthropic.com"))
    {
        "/v1/messages".to_owned()
    } else if path.ends_with("/messages") {
        path.to_owned()
    } else {
        format!("{path}/messages")
    };
    url.set_path(&endpoint);
    url.into()
}

pub(super) fn parse_sse_event(event_type: &str, event_data: &str) -> SseAction {
    let trimmed = event_data.trim();
    if trimmed.is_empty() {
        return SseAction::Ignore;
    }
    if event_type == "message_stop" {
        return SseAction::Finish(Ok(()));
    }

    let val: AnthropicSseEvent<'_> = match serde_json::from_str(trimmed) {
        Ok(val) => val,
        Err(err) => {
            return SseAction::error(
                ErrorCode::UpstreamError,
                format!("Invalid Anthropic stream event: {err}"),
            );
        }
    };

    let msg_type = val.event_type.as_deref().unwrap_or(event_type);
    if msg_type == "message_stop" {
        return SseAction::Finish(Ok(()));
    }
    if let Some(error) = val.error.as_ref() {
        return SseAction::Finish(Err(provider_error_from_fields("Anthropic", error)));
    }
    if msg_type == "error" || event_type == "error" {
        return SseAction::error(ErrorCode::UpstreamError, "Unknown Anthropic error");
    }

    if msg_type == "message_delta" {
        if let Some(reason) = val.delta.as_ref().and_then(|d| d.stop_reason.as_deref())
            && !matches!(reason, "end_turn" | "stop_sequence")
        {
            let code = match reason {
                "max_tokens" | "model_context_window_exceeded" => ErrorCode::OutputTruncated,
                "refusal" => ErrorCode::ContentBlocked,
                _ => ErrorCode::UpstreamError,
            };
            return SseAction::error(
                code,
                format!("Anthropic translation ended with stop_reason={reason}"),
            );
        }
        return SseAction::Ignore;
    }

    if msg_type == "content_block_delta" || event_type == "content_block_delta" {
        return match val.delta.as_ref() {
            Some(delta) if delta.delta_type.as_deref() == Some("text_delta") => {
                match delta.text.as_deref() {
                    Some(text) if !text.is_empty() => SseAction::Text(text.to_owned()),
                    _ => SseAction::Ignore,
                }
            }
            _ => SseAction::Ignore,
        };
    }

    SseAction::Ignore
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::ThinkingLevel;
    use crate::config::Protocol;
    use crate::llm::{ChatMessage, HistoryRole, request_json};
    use serde_json::json;

    #[test]
    fn test_anthropic_driver() {
        let mut cfg = ServiceConfig::test(
            "anthropic-test",
            Protocol::Anthropic,
            "https://api.anthropic.com",
        );
        cfg.api_key = Some("sk-ant-test".into());
        let driver = AnthropicDriver::new(&cfg).unwrap();
        assert_eq!(driver.endpoint_url, "https://api.anthropic.com/v1/messages");
        assert_eq!(
            messages_url("https://proxy.test/v1?tenant=1"),
            "https://proxy.test/v1/messages?tenant=1"
        );
        let mut bad_cfg = cfg.clone();
        bad_cfg.api_key = Some("bad\nkey".into());
        assert!(AnthropicDriver::new(&bad_cfg).is_err());

        cfg.base_url = "https://api.anthropic.com/v1".into();
        cfg.max_tokens = Some(16384);
        let custom_driver = AnthropicDriver::new(&cfg).unwrap();

        let client = reqwest::Client::new();
        // Leading assistant turn is rejected cleanly as InvalidRequest.
        let leading_assistant = custom_driver
            .build_request(
                &client,
                DriverRequest {
                    model: "claude-model",
                    system_prompt: "sys",
                    history: &[ChatMessage {
                        role: HistoryRole::Assistant,
                        content: "invalid first turn",
                    }],
                    text: "hi",
                    ..Default::default()
                },
            )
            .unwrap_err();
        assert_eq!(leading_assistant.code, ErrorCode::InvalidRequest);

        let req = custom_driver
            .build_request(
                &client,
                DriverRequest {
                    model: "claude-model",
                    system_prompt: "sys",
                    history: &[
                        ChatMessage {
                            role: HistoryRole::User,
                            content: "previous input",
                        },
                        ChatMessage {
                            role: HistoryRole::Assistant,
                            content: "previous translation",
                        },
                    ],
                    text: "hi",
                    ..Default::default()
                },
            )
            .unwrap()
            .build()
            .unwrap();
        assert_eq!(req.headers().get("x-api-key").unwrap(), "sk-ant-test");
        assert!(req.headers().get("x-api-key").unwrap().is_sensitive());
        assert_eq!(req.headers()["anthropic-version"], "2026-10-21");
        let payload = request_json(&req);
        assert_eq!(payload["max_tokens"], 16384);
        assert_eq!(payload["system"], "sys");
        assert_eq!(
            payload["messages"],
            json!([
                {"role": "user", "content": "previous input"},
                {"role": "assistant", "content": "previous translation"},
                {"role": "user", "content": "hi"}
            ])
        );

        cfg.prompt_cache = true;
        cfg.headers
            .insert("X-Anthropic-Custom".into(), "custom".into());
        let cached_driver = AnthropicDriver::new(&cfg).unwrap();
        let schema = json!({"type": "object"});
        let req2 = cached_driver
            .build_request(
                &client,
                DriverRequest {
                    model: "claude-model",
                    system_prompt: "sys",
                    extra_prompt: Some("extra context"),
                    history: &[
                        ChatMessage {
                            role: HistoryRole::User,
                            content: "u1",
                        },
                        ChatMessage {
                            role: HistoryRole::Assistant,
                            content: "prev",
                        },
                    ],
                    text: "hi",
                    thinking: Some(ThinkingLevel::Minimal),
                    response_schema: Some(&schema),
                    ..Default::default()
                },
            )
            .unwrap()
            .build()
            .unwrap();
        assert_eq!(req2.headers()["x-anthropic-custom"], "custom");
        assert!(req2.headers()["x-anthropic-custom"].is_sensitive());
        let payload2 = request_json(&req2);
        assert_eq!(
            payload2["system"],
            json!([
                {"type": "text", "text": "sys", "cache_control": {"type": "ephemeral"}},
                {"type": "text", "text": "extra context"}
            ])
        );
        assert_eq!(
            payload2["messages"],
            json!([
                {"role": "user", "content": "u1"},
                {
                    "role": "assistant",
                    "content": [{"type": "text", "text": "prev", "cache_control": {"type": "ephemeral"}}]
                },
                {"role": "user", "content": "hi"}
            ])
        );
        assert_eq!(
            payload2["output_config"],
            json!({
                "effort": "low",
                "format": {"type": "json_schema", "schema": schema}
            })
        );
        assert!(payload2.get("tools").is_none() && payload2.get("tool_choice").is_none());

        assert!(matches!(
            parse_sse_event(
                "content_block_delta",
                r#"{"type":"content_block_delta","delta":{"type":"text_delta","text":"Hi"}}"#
            ),
            SseAction::Text(t) if t == "Hi"
        ));
        assert!(matches!(
            parse_sse_event(
                "content_block_delta",
                r#"{"type":"content_block_delta","delta":{"type":"thinking_delta","text":"hmm"}}"#
            ),
            SseAction::Ignore
        ));
        assert!(matches!(
            parse_sse_event(
                "content_block_start",
                r#"{"type":"content_block_start","delta":{"unexpected":[1,2,3]}}"#
            ),
            SseAction::Ignore
        ));
        assert!(matches!(
            parse_sse_event("message_stop", r#"{"type":"message_stop"}"#),
            SseAction::Finish(Ok(()))
        ));
        assert!(matches!(
            parse_sse_event(
                "error",
                r#"{"error":{"type":"timeout_error","message":"upstream stopped waiting"}}"#
            ),
            SseAction::Finish(Err(e)) if e.code == ErrorCode::UpstreamTimeout
        ));
        assert!(matches!(
            parse_sse_event(
                "message_delta",
                r#"{"type":"message_delta","delta":{"stop_reason":"max_tokens"}}"#
            ),
            SseAction::Finish(Err(e)) if e.code == ErrorCode::OutputTruncated
        ));
    }
}
