use super::{
    DriverRequest, PreparedRequest, ProviderErrorFields, SseAction, StreamFormat, TextOrOther,
    apply_custom_headers, combine_system_prompt, provider_error_from_fields, sensitive_header,
    serialize_body, stream_headers,
};
use crate::api::{ErrorCode, KonyacError};
use crate::config::ServiceConfig;
use reqwest::Url;
use reqwest::header::{AUTHORIZATION, HeaderMap};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::borrow::Cow;

/// OpenAI Responses API driver.
pub struct OpenaiDriver {
    service_name: String,
    endpoint_url: String,
    headers: HeaderMap,
    max_tokens: Option<u32>,
    prompt_cache: bool,
}

#[derive(Serialize)]
struct OpenaiInputMessage<'a> {
    role: &'static str,
    content: &'a str,
}

#[derive(Serialize)]
struct OpenaiReasoning<'a> {
    effort: &'a str,
}

#[derive(Serialize)]
struct OpenaiTextFormat<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    name: &'static str,
    schema: &'a Value,
}

#[derive(Serialize)]
struct OpenaiTextConfig<'a> {
    format: OpenaiTextFormat<'a>,
}

#[derive(Serialize)]
struct OpenaiRequest<'a> {
    model: &'a str,
    input: Vec<OpenaiInputMessage<'a>>,
    stream: bool,
    store: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_output_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning: Option<OpenaiReasoning<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<OpenaiTextConfig<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    prompt_cache_key: Option<Cow<'a, str>>,
}

#[derive(Deserialize)]
struct OpenaiIncompleteDetails<'a> {
    #[serde(default)]
    reason: Option<Cow<'a, str>>,
}

#[derive(Deserialize)]
struct OpenaiResponseObj<'a> {
    #[serde(default, borrow)]
    incomplete_details: Option<OpenaiIncompleteDetails<'a>>,
    #[serde(default, borrow)]
    error: Option<ProviderErrorFields<'a>>,
}

#[derive(Deserialize)]
struct OpenaiSseEvent<'a> {
    #[serde(default, rename = "type")]
    event_type: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    delta: Option<TextOrOther<'a>>,
    #[serde(default)]
    refusal: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    error: Option<ProviderErrorFields<'a>>,
    #[serde(default, borrow)]
    response: Option<OpenaiResponseObj<'a>>,
    #[serde(default)]
    code: Option<Value>,
    #[serde(default)]
    status: Option<Value>,
    #[serde(default)]
    message: Option<Cow<'a, str>>,
}

impl OpenaiDriver {
    pub fn new(config: &ServiceConfig) -> Result<Self, String> {
        let mut headers = stream_headers();
        if let Some(key) = config.api_key.as_deref() {
            let key = key.trim();
            if !key.is_empty() {
                headers.insert(AUTHORIZATION, sensitive_header(&format!("Bearer {key}"))?);
            }
        }
        apply_custom_headers(&mut headers, &config.headers)?;
        Ok(Self {
            service_name: config.name.clone(),
            endpoint_url: responses_url(&config.base_url),
            headers,
            max_tokens: config.max_tokens,
            prompt_cache: config.prompt_cache,
        })
    }

    pub(super) fn prepare_request(
        &self,
        request: DriverRequest<'_>,
    ) -> Result<PreparedRequest<'_>, KonyacError> {
        let DriverRequest {
            model,
            target_lang,
            system_prompt,
            extra_prompt,
            history,
            text,
            thinking,
            response_schema,
            cache_key,
        } = request;

        let combined_system = combine_system_prompt(system_prompt, extra_prompt);
        let mut input = Vec::with_capacity(history.len() + 2);
        if !combined_system.trim().is_empty() {
            input.push(OpenaiInputMessage {
                role: "system",
                content: &combined_system,
            });
        }
        for message in history {
            input.push(OpenaiInputMessage {
                role: message.role.as_str(),
                content: message.content,
            });
        }
        input.push(OpenaiInputMessage {
            role: "user",
            content: text,
        });

        let prompt_cache_key = if let Some(key) = cache_key {
            Some(Cow::Borrowed(key))
        } else if self.prompt_cache {
            Some(Cow::Owned(format!(
                "konyac:{}:{model}:{target_lang}",
                self.service_name
            )))
        } else {
            None
        };

        let payload = OpenaiRequest {
            model,
            input,
            stream: true,
            store: false,
            max_output_tokens: self.max_tokens,
            reasoning: thinking.map(|level| OpenaiReasoning {
                effort: level.as_str(),
            }),
            text: response_schema.map(|schema| OpenaiTextConfig {
                format: OpenaiTextFormat {
                    kind: "json_schema",
                    name: "structured_output",
                    schema,
                },
            }),
            prompt_cache_key,
        };

        Ok(PreparedRequest {
            endpoint_url: &self.endpoint_url,
            headers: &self.headers,
            body: serialize_body(&payload)?,
            stream_format: StreamFormat::Openai,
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

fn responses_url(base_url: &str) -> String {
    let Ok(mut url) = Url::parse(base_url) else {
        return base_url.to_string();
    };
    let path = url.path().trim_end_matches('/');
    let endpoint = if path.is_empty()
        && url
            .host_str()
            .is_some_and(|h| h.eq_ignore_ascii_case("api.openai.com"))
    {
        "/v1/responses".to_owned()
    } else if path.ends_with("/responses") {
        path.to_owned()
    } else {
        format!("{path}/responses")
    };
    url.set_path(&endpoint);
    url.into()
}

pub(super) fn parse_sse_event(event_type: &str, data: &str) -> SseAction {
    let trimmed = data.trim();
    if trimmed.is_empty() || trimmed == "[DONE]" {
        return SseAction::Ignore;
    }
    let val: OpenaiSseEvent<'_> = match serde_json::from_str(trimmed) {
        Ok(val) => val,
        Err(error) => {
            return SseAction::error(
                ErrorCode::UpstreamError,
                format!("Invalid Responses API stream event: {error}"),
            );
        }
    };
    if let Some(error) = val.error.as_ref() {
        return SseAction::Finish(Err(provider_error_from_fields("Responses", error)));
    }

    let resolved_type = val.event_type.as_deref().unwrap_or(event_type);
    match resolved_type {
        "response.output_text.delta" => match val.delta {
            Some(TextOrOther::Str(delta)) if !delta.is_empty() => {
                SseAction::Text(delta.into_owned())
            }
            Some(TextOrOther::Str(_)) | None => SseAction::Ignore,
            Some(TextOrOther::Other(_)) => {
                SseAction::error(ErrorCode::UpstreamError, "Invalid Responses API text delta")
            }
        },
        "response.completed" => SseAction::Finish(Ok(())),
        "response.incomplete" => {
            let reason = val
                .response
                .as_ref()
                .and_then(|r| r.incomplete_details.as_ref())
                .and_then(|d| d.reason.as_deref())
                .unwrap_or("unknown");
            let code = if reason == "content_filter" {
                ErrorCode::ContentBlocked
            } else {
                ErrorCode::OutputTruncated
            };
            SseAction::error(code, format!("Responses API output incomplete: {reason}"))
        }
        "response.refusal.done" => SseAction::error(
            ErrorCode::ContentBlocked,
            val.refusal
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or("Upstream model refused the request"),
        ),
        "response.failed" => match val.response.as_ref().and_then(|r| r.error.as_ref()) {
            Some(error) => SseAction::Finish(Err(provider_error_from_fields("Responses", error))),
            None => SseAction::error(ErrorCode::UpstreamError, "Responses API request failed"),
        },
        "error" => {
            let fields = ProviderErrorFields {
                code: val.code,
                err_type: val.event_type,
                status: val.status,
                message: val.message,
            };
            SseAction::Finish(Err(provider_error_from_fields("Responses", &fields)))
        }
        _ => SseAction::Ignore,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::ThinkingLevel;
    use crate::config::Protocol;
    use crate::llm::{ChatMessage, HistoryRole, request_json};
    use serde_json::json;

    #[test]
    fn builds_responses_requests_with_text_history() {
        let mut cfg =
            ServiceConfig::test("openai-test", Protocol::Openai, "https://api.openai.com/v1");
        cfg.api_key = Some("sk-test-key".into());
        let driver = OpenaiDriver::new(&cfg).unwrap();
        let history = [
            ChatMessage {
                role: HistoryRole::User,
                content: "previous input",
            },
            ChatMessage {
                role: HistoryRole::Assistant,
                content: "previous translation",
            },
        ];
        let client = reqwest::Client::new();
        let request = driver
            .build_request(
                &client,
                DriverRequest {
                    model: "mock-model",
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
            "https://api.openai.com/v1/responses"
        );
        assert_eq!(request.headers()[AUTHORIZATION], "Bearer sk-test-key");
        assert!(request.headers()[AUTHORIZATION].is_sensitive());

        let mut bad_cfg = cfg.clone();
        bad_cfg.api_key = Some("bad\nkey".into());
        assert!(OpenaiDriver::new(&bad_cfg).is_err());

        assert_eq!(
            request_json(&request),
            json!({
                "model": "mock-model",
                "input": [
                    {"role":"system","content":"sys"},
                    {"role":"user","content":"previous input"},
                    {"role":"assistant","content":"previous translation"},
                    {"role":"user","content":"hi"}
                ],
                "stream": true,
                "store": false
            })
        );

        cfg.max_tokens = Some(2048);
        cfg.prompt_cache = true;
        cfg.headers.insert("X-Proxy".into(), "proxy-secret".into());
        let enhanced_driver = OpenaiDriver::new(&cfg).unwrap();
        let schema = json!({"type": "object", "properties": {"translation": {"type": "string"}}});
        let req2 = enhanced_driver
            .build_request(
                &client,
                DriverRequest {
                    model: "gpt-5",
                    target_lang: "ja",
                    system_prompt: "sys",
                    text: "hello",
                    thinking: Some(ThinkingLevel::Low),
                    response_schema: Some(&schema),
                    ..Default::default()
                },
            )
            .build()
            .unwrap();
        assert_eq!(req2.headers()["x-proxy"], "proxy-secret");
        assert!(req2.headers()["x-proxy"].is_sensitive());
        let payload2 = request_json(&req2);
        assert_eq!(payload2["max_output_tokens"], 2048);
        assert_eq!(payload2["reasoning"], json!({"effort": "low"}));
        assert_eq!(payload2["prompt_cache_key"], "konyac:openai-test:gpt-5:ja");
        assert_eq!(
            payload2.pointer("/text/format"),
            Some(&json!({"type": "json_schema", "name": "structured_output", "schema": schema}))
        );
        assert!(payload2.get("tools").is_none() && payload2.get("tool_choice").is_none());
        assert_eq!(payload2["input"][1]["content"], "hello");
    }

    #[test]
    fn resolves_responses_endpoints() {
        for (base, expected) in [
            (
                "https://api.openai.com",
                "https://api.openai.com/v1/responses",
            ),
            (
                "http://localhost:11434/v1/",
                "http://localhost:11434/v1/responses",
            ),
            (
                "https://example.test/proxy/v1/responses?tenant=1",
                "https://example.test/proxy/v1/responses?tenant=1",
            ),
            (
                "https://api.deepseek.com",
                "https://api.deepseek.com/responses",
            ),
        ] {
            assert_eq!(responses_url(base), expected);
        }
    }

    #[test]
    fn parses_semantic_events_without_emitting_reasoning_or_duplicate_text() {
        assert!(matches!(
            parse_sse_event("message", r#"{"type":"response.output_text.delta","delta":"Hello"}"#),
            SseAction::Text(text) if text == "Hello"
        ));
        assert!(matches!(
            parse_sse_event("message", "[DONE]"),
            SseAction::Ignore
        ));
        for (name, data) in [
            (
                "response.reasoning_summary_text.delta",
                r#"{"delta":"reasoning"}"#,
            ),
            (
                "response.function_call_arguments.delta",
                r#"{"type":"response.custom_tool.delta","delta":{"nested":true}}"#,
            ),
            ("response.output_text.done", r#"{"text":"Hello"}"#),
            ("response.refusal.delta", r#"{"delta":"refusal"}"#),
        ] {
            assert!(matches!(parse_sse_event(name, data), SseAction::Ignore));
        }
        assert!(matches!(
            parse_sse_event(
                "response.completed",
                r#"{"response":{"status":"completed"}}"#
            ),
            SseAction::Finish(Ok(()))
        ));
        for (name, data, expected) in [
            (
                "response.incomplete",
                r#"{"response":{"incomplete_details":{"reason":"max_output_tokens"}}}"#,
                ErrorCode::OutputTruncated,
            ),
            (
                "response.incomplete",
                r#"{"response":{"incomplete_details":{"reason":"content_filter"}}}"#,
                ErrorCode::ContentBlocked,
            ),
            (
                "response.refusal.done",
                r#"{"refusal":"Cannot comply"}"#,
                ErrorCode::ContentBlocked,
            ),
            (
                "response.failed",
                r#"{"response":{"error":{"code":"rate_limit_exceeded","message":"quota"}}}"#,
                ErrorCode::RateLimited,
            ),
            (
                "error",
                r#"{"type":"error","code":"request_timeout","message":"deadline"}"#,
                ErrorCode::UpstreamTimeout,
            ),
        ] {
            assert!(
                matches!(parse_sse_event(name, data), SseAction::Finish(Err(error)) if error.code == expected)
            );
        }
    }
}
