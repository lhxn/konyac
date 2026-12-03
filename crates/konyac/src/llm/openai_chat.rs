use super::{
    DriverRequest, PreparedRequest, ProviderErrorFields, SseAction, StreamFormat,
    StreamParserState, apply_custom_headers, combine_system_prompt, provider_error_from_fields,
    sensitive_header, serialize_body, stream_headers,
};
use crate::api::{ErrorCode, KonyacError};
use crate::config::ServiceConfig;
use reqwest::Url;
use reqwest::header::{AUTHORIZATION, HeaderMap};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::borrow::Cow;

const MAX_REFUSAL_BYTES: usize = 4096;

/// OpenAI Chat Completions API driver (`/v1/chat/completions`).
pub struct OpenaiChatDriver {
    endpoint_url: String,
    headers: HeaderMap,
    max_tokens: Option<u32>,
    use_max_completion_tokens: bool,
}

#[derive(Serialize)]
struct ChatCompletionMessage<'a> {
    role: &'static str,
    content: &'a str,
}

#[derive(Serialize)]
struct ChatJsonSchema<'a> {
    name: &'static str,
    schema: &'a Value,
}

#[derive(Serialize)]
struct ChatResponseFormat<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    json_schema: ChatJsonSchema<'a>,
}

#[derive(Serialize)]
struct OpenaiChatRequest<'a> {
    model: &'a str,
    messages: Vec<ChatCompletionMessage<'a>>,
    stream: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_completion_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning_effort: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    response_format: Option<ChatResponseFormat<'a>>,
}

#[derive(Deserialize)]
struct ChatDelta<'a> {
    #[serde(default)]
    content: Option<Cow<'a, str>>,
    #[serde(default)]
    refusal: Option<Cow<'a, str>>,
}

#[derive(Deserialize)]
struct ChatChoice<'a> {
    #[serde(default, borrow)]
    delta: Option<ChatDelta<'a>>,
    #[serde(default)]
    finish_reason: Option<Cow<'a, str>>,
}

#[derive(Deserialize)]
struct ChatStreamChunk<'a> {
    #[serde(default, borrow)]
    choices: Vec<ChatChoice<'a>>,
    #[serde(default, borrow)]
    error: Option<ProviderErrorFields<'a>>,
}

impl OpenaiChatDriver {
    pub fn new(config: &ServiceConfig) -> Result<Self, String> {
        let mut headers = stream_headers();
        if let Some(key) = config.api_key.as_deref() {
            let key = key.trim();
            if !key.is_empty() {
                headers.insert(AUTHORIZATION, sensitive_header(&format!("Bearer {key}"))?);
            }
        }
        apply_custom_headers(&mut headers, &config.headers)?;
        let use_max_completion_tokens = Url::parse(&config.base_url)
            .ok()
            .and_then(|u| {
                u.host_str()
                    .map(|h| h.eq_ignore_ascii_case("api.openai.com"))
            })
            .unwrap_or(false);
        Ok(Self {
            endpoint_url: chat_completions_url(&config.base_url),
            headers,
            max_tokens: config.max_tokens,
            use_max_completion_tokens,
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

        let combined_system = combine_system_prompt(system_prompt, extra_prompt);
        let mut messages = Vec::with_capacity(history.len() + 2);
        if !combined_system.trim().is_empty() {
            messages.push(ChatCompletionMessage {
                role: "system",
                content: &combined_system,
            });
        }
        for message in history {
            messages.push(ChatCompletionMessage {
                role: message.role.as_str(),
                content: message.content,
            });
        }

        messages.push(ChatCompletionMessage {
            role: "user",
            content: text,
        });

        let (max_tokens, max_completion_tokens) = if self.use_max_completion_tokens {
            (None, self.max_tokens)
        } else {
            (self.max_tokens, None)
        };

        let payload = OpenaiChatRequest {
            model,
            messages,
            stream: true,
            max_tokens,
            max_completion_tokens,
            reasoning_effort: thinking.map(|level| level.as_str()),
            response_format: response_schema.map(|schema| ChatResponseFormat {
                kind: "json_schema",
                json_schema: ChatJsonSchema {
                    name: "structured_output",
                    schema,
                },
            }),
        };

        Ok(PreparedRequest {
            endpoint_url: &self.endpoint_url,
            headers: &self.headers,
            body: serialize_body(&payload)?,
            stream_format: StreamFormat::OpenaiChat,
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

fn chat_completions_url(base_url: &str) -> String {
    let Ok(mut url) = Url::parse(base_url) else {
        return base_url.to_string();
    };
    let path = url.path().trim_end_matches('/');
    let endpoint = if path.is_empty() {
        "/v1/chat/completions".to_owned()
    } else if path.ends_with("/chat/completions") {
        path.to_owned()
    } else {
        format!("{path}/chat/completions")
    };
    url.set_path(&endpoint);
    url.into()
}

pub(super) fn parse_sse_event(
    state: &mut StreamParserState,
    _event_type: &str,
    data: &str,
) -> SseAction {
    let trimmed = data.trim();
    if trimmed.is_empty() {
        return SseAction::Ignore;
    }
    if trimmed == "[DONE]" {
        if !state.refusal_buf.is_empty() {
            return SseAction::Finish(Err(KonyacError::new(
                ErrorCode::ContentBlocked,
                std::mem::take(&mut state.refusal_buf),
            )));
        }
        return SseAction::Finish(Ok(()));
    }

    let chunk: ChatStreamChunk<'_> = match serde_json::from_str(trimmed) {
        Ok(chunk) => chunk,
        Err(error) => {
            return SseAction::error(
                ErrorCode::UpstreamError,
                format!("Invalid Chat Completions stream event: {error}"),
            );
        }
    };

    if let Some(error) = chunk.error.as_ref() {
        return SseAction::Finish(Err(provider_error_from_fields("OpenAI Chat", error)));
    }

    let Some(choice) = chunk.choices.first() else {
        return SseAction::Ignore;
    };

    if let Some(refusal) = choice
        .delta
        .as_ref()
        .and_then(|delta| delta.refusal.as_deref())
        .filter(|s| !s.is_empty())
    {
        let remaining = MAX_REFUSAL_BYTES.saturating_sub(state.refusal_buf.len());
        if remaining > 0 {
            if refusal.len() <= remaining {
                state.refusal_buf.push_str(refusal);
            } else {
                let mut cut = remaining;
                while cut > 0 && !refusal.is_char_boundary(cut) {
                    cut -= 1;
                }
                state.refusal_buf.push_str(&refusal[..cut]);
            }
        }
    }

    let text = choice
        .delta
        .as_ref()
        .and_then(|delta| delta.content.as_deref())
        .filter(|s| !s.is_empty());

    match choice.finish_reason.as_deref() {
        Some("stop") => {
            state.saw_stop = true;
            if !state.refusal_buf.is_empty() {
                let err = KonyacError::new(
                    ErrorCode::ContentBlocked,
                    std::mem::take(&mut state.refusal_buf),
                );
                return match text {
                    Some(t) => SseAction::TextAndFinish(t.to_owned(), Err(err)),
                    None => SseAction::Finish(Err(err)),
                };
            }
            match text {
                Some(t) => SseAction::Text(t.to_owned()),
                None => SseAction::Ignore,
            }
        }
        Some(reason) => {
            let err = match reason {
                "length" => KonyacError::new(
                    ErrorCode::OutputTruncated,
                    "Chat Completions output truncated: finish_reason=length",
                ),
                "content_filter" => KonyacError::new(
                    ErrorCode::ContentBlocked,
                    "Chat Completions output blocked: finish_reason=content_filter",
                ),
                other => KonyacError::new(
                    ErrorCode::UpstreamError,
                    format!("Chat Completions ended with unsupported finish_reason={other}"),
                ),
            };
            match text {
                Some(t) => SseAction::TextAndFinish(t.to_owned(), Err(err)),
                None => SseAction::Finish(Err(err)),
            }
        }
        None => match text {
            Some(t) => SseAction::Text(t.to_owned()),
            None => SseAction::Ignore,
        },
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
    fn builds_chat_completions_requests_and_urls() {
        for (base, expected) in [
            (
                "https://api.deepseek.com",
                "https://api.deepseek.com/v1/chat/completions",
            ),
            (
                "http://localhost:11434/v1/",
                "http://localhost:11434/v1/chat/completions",
            ),
            (
                "https://openrouter.ai/api/v1",
                "https://openrouter.ai/api/v1/chat/completions",
            ),
            (
                "https://example.test/v1/chat/completions?k=1",
                "https://example.test/v1/chat/completions?k=1",
            ),
        ] {
            assert_eq!(chat_completions_url(base), expected);
        }

        let mut cfg =
            ServiceConfig::test("deepseek", Protocol::OpenaiChat, "https://api.deepseek.com");
        cfg.api_key = Some("sk-ds".into());
        cfg.max_tokens = Some(4096);
        let driver = OpenaiChatDriver::new(&cfg).unwrap();
        let client = reqwest::Client::new();
        let schema = json!({"type":"object"});
        let req = driver
            .build_request(
                &client,
                DriverRequest {
                    model: "deepseek-flash",
                    target_lang: "zh-CN",
                    system_prompt: "sys",
                    history: &[ChatMessage {
                        role: HistoryRole::User,
                        content: "prev",
                    }],
                    text: "hi",
                    thinking: Some(ThinkingLevel::Low),
                    response_schema: Some(&schema),
                    ..Default::default()
                },
            )
            .build()
            .unwrap();
        assert_eq!(
            req.url().as_str(),
            "https://api.deepseek.com/v1/chat/completions"
        );
        assert_eq!(req.headers()[AUTHORIZATION], "Bearer sk-ds");
        assert_eq!(
            request_json(&req),
            json!({
                "model": "deepseek-flash",
                "stream": true,
                "max_tokens": 4096,
                "reasoning_effort": "low",
                "response_format": {
                    "type": "json_schema",
                    "json_schema": {
                        "name": "structured_output",
                        "schema": schema
                    }
                },
                "messages": [
                    {"role": "system", "content": "sys"},
                    {"role": "user", "content": "prev"},
                    {"role": "user", "content": "hi"}
                ]
            })
        );

        // Official OpenAI uses max_completion_tokens instead of legacy max_tokens.
        let mut openai_cfg = ServiceConfig::test(
            "openai-chat",
            Protocol::OpenaiChat,
            "https://api.openai.com/v1",
        );
        openai_cfg.max_tokens = Some(2048);
        let openai_driver = OpenaiChatDriver::new(&openai_cfg).unwrap();
        let openai_req = openai_driver
            .build_request(
                &client,
                DriverRequest {
                    model: "gpt-5",
                    system_prompt: "sys",
                    text: "hi",
                    ..Default::default()
                },
            )
            .build()
            .unwrap();
        let openai_json = request_json(&openai_req);
        assert_eq!(openai_json["max_completion_tokens"], 2048);
        assert!(openai_json.get("max_tokens").is_none());
    }

    #[test]
    fn parses_chat_completions_stream_events() {
        let mut state = StreamParserState::default();
        assert!(matches!(
            parse_sse_event(
                &mut state,
                "message",
                r#"{"choices":[{"delta":{"content":"Hello"},"finish_reason":null}]}"#
            ),
            SseAction::Text(t) if t == "Hello"
        ));
        assert!(matches!(
            parse_sse_event(
                &mut state,
                "message",
                r#"{"choices":[{"delta":{"content":"!"},"finish_reason":"stop"}]}"#
            ),
            SseAction::Text(t) if t == "!"
        ));
        assert!(state.saw_stop);
        assert!(StreamFormat::OpenaiChat.on_eof(&mut state).is_ok());

        // Usage-only trailing chunk with empty choices
        assert!(matches!(
            parse_sse_event(
                &mut state,
                "message",
                r#"{"choices":[],"usage":{"total_tokens":5}}"#
            ),
            SseAction::Ignore
        ));
        assert!(matches!(
            parse_sse_event(&mut state, "message", "[DONE]"),
            SseAction::Finish(Ok(()))
        ));

        // Streamed delta.refusal followed by finish_reason="stop" surfaces ContentBlocked.
        let mut refusal_state = StreamParserState::default();
        assert!(matches!(
            parse_sse_event(
                &mut refusal_state,
                "message",
                r#"{"choices":[{"delta":{"refusal":"Cannot translate "},"finish_reason":null}]}"#
            ),
            SseAction::Ignore
        ));
        assert!(matches!(
            parse_sse_event(
                &mut refusal_state,
                "message",
                r#"{"choices":[{"delta":{"refusal":"this."},"finish_reason":"stop"}]}"#
            ),
            SseAction::Finish(Err(err)) if err.code == ErrorCode::ContentBlocked && err.message == "Cannot translate this."
        ));

        let mut no_stop_state = StreamParserState::default();
        assert_eq!(
            StreamFormat::OpenaiChat
                .on_eof(&mut no_stop_state)
                .unwrap_err()
                .code,
            ErrorCode::UpstreamInterrupted
        );
        assert!(matches!(
            parse_sse_event(
                &mut no_stop_state,
                "message",
                r#"{"choices":[{"delta":{"content":"cut"},"finish_reason":"length"}]}"#
            ),
            SseAction::TextAndFinish(t, Err(err)) if t == "cut" && err.code == ErrorCode::OutputTruncated
        ));
        assert!(matches!(
            parse_sse_event(
                &mut no_stop_state,
                "message",
                r#"{"choices":[{"delta":{},"finish_reason":"content_filter"}]}"#
            ),
            SseAction::Finish(Err(err)) if err.code == ErrorCode::ContentBlocked
        ));
        assert!(matches!(
            parse_sse_event(
                &mut no_stop_state,
                "message",
                r#"{"error":{"code":"rate_limit_exceeded","message":"busy"}}"#
            ),
            SseAction::Finish(Err(err)) if err.code == ErrorCode::RateLimited
        ));
    }
}
