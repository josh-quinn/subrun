use futures_util::StreamExt;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::backend::Backend;
use crate::domain::{BackendError, CanonicalEvent, CanonicalRequest, CanonicalRole, StopReason, Usage};

const EVENT_CHANNEL_CAPACITY: usize = 64;

/// Forwards canonical requests to a local OpenAI-compatible VS Code LM bridge.
#[derive(Clone)]
pub struct VscodeLmBackend {
    endpoint_url: String,
    client: reqwest::Client,
}

impl VscodeLmBackend {
    pub fn new(endpoint_url: impl Into<String>) -> Result<Self, BackendError> {
        let client = reqwest::Client::builder()
            .no_proxy()
            .build()
            .map_err(|e| BackendError::Other(format!("failed to build HTTP client: {e}")))?;
        Ok(Self {
            endpoint_url: endpoint_url.into(),
            client,
        })
    }

    fn build_request_body(req: &CanonicalRequest) -> Value {
        let mut messages = Vec::with_capacity(req.messages.len() + 1);
        if let Some(sys) = req.system.as_deref().filter(|s| !s.trim().is_empty()) {
            messages.push(json!({ "role": "system", "content": sys }));
        }
        for msg in &req.messages {
            let role = match msg.role {
                CanonicalRole::System => "system",
                CanonicalRole::User => "user",
                CanonicalRole::Assistant => "assistant",
                CanonicalRole::Tool => "tool",
            };
            messages.push(json!({ "role": role, "content": msg.content }));
        }

        let mut body = json!({
            "model": req.model,
            "messages": messages,
            "stream": true,
        });
        if let Some(max_tokens) = req.max_tokens {
            body["max_tokens"] = json!(max_tokens);
        }
        body
    }
}

impl Backend for VscodeLmBackend {
    async fn complete(
        &self,
        req: CanonicalRequest,
    ) -> Result<mpsc::Receiver<Result<CanonicalEvent, BackendError>>, BackendError> {
        let body = Self::build_request_body(&req);
        let resp = self
            .client
            .post(&self.endpoint_url)
            .json(&body)
            .send()
            .await
            .map_err(|e| BackendError::Other(format!("vscode-lm bridge request failed: {e}")))?;

        let status = resp.status();
        if !status.is_success() {
            let body_text = resp.text().await.unwrap_or_default();
            return Err(BackendError::UpstreamStatus {
                status: status.as_u16(),
                body: body_text,
            });
        }

        let is_sse = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|ct| ct.contains("text/event-stream"));

        let (tx, rx) = mpsc::channel(EVENT_CHANNEL_CAPACITY);

        if !is_sse {
            let text_body = resp
                .text()
                .await
                .map_err(|e| BackendError::Other(format!("failed reading bridge body: {e}")))?;
            tokio::spawn(async move {
                match parse_openai_json_body(&text_body) {
                    Ok(events) => {
                        for event in events {
                            if tx.send(Ok(event)).await.is_err() {
                                return;
                            }
                        }
                    }
                    Err(err) => {
                        let _ = tx.send(Err(err)).await;
                    }
                }
            });
            return Ok(rx);
        }

        let mut byte_stream = resp.bytes_stream();
        tokio::spawn(async move {
            let mut buffer = String::new();
            let mut saw_done = false;
            let mut usage = Usage::default();

            while let Some(chunk_res) = byte_stream.next().await {
                let chunk = match chunk_res {
                    Ok(c) => c,
                    Err(e) => {
                        let _ = tx
                            .send(Err(BackendError::Other(format!(
                                "vscode-lm stream read error: {e}"
                            ))))
                            .await;
                        return;
                    }
                };
                buffer.push_str(&String::from_utf8_lossy(&chunk));

                while let Some(newline_idx) = buffer.find('\n') {
                    let line = buffer[..newline_idx].trim_end_matches('\r').to_owned();
                    buffer.drain(..=newline_idx);

                    match parse_openai_sse_line(&line, &mut usage) {
                        Ok(events) => {
                            for event in events {
                                if saw_done {
                                    continue;
                                }
                                if matches!(event, CanonicalEvent::Done { .. }) {
                                    saw_done = true;
                                }
                                if tx.send(Ok(event)).await.is_err() {
                                    return;
                                }
                            }
                        }
                        Err(err) => {
                            let _ = tx.send(Err(err)).await;
                            return;
                        }
                    }
                }
            }

            if !saw_done {
                let _ = tx.send(Ok(CanonicalEvent::Usage(usage))).await;
                let _ = tx
                    .send(Ok(CanonicalEvent::Done {
                        stop_reason: StopReason::EndTurn,
                    }))
                    .await;
            }
        });

        Ok(rx)
    }
}

fn parse_openai_json_body(raw: &str) -> Result<Vec<CanonicalEvent>, BackendError> {
    let val: Value = serde_json::from_str(raw)
        .map_err(|e| BackendError::Protocol(format!("invalid vscode-lm JSON response: {e}")))?;
    let mut events = Vec::new();
    if let Some(text) = val
        .get("choices")
        .and_then(|c| c.get(0))
        .and_then(|c| c.get("message"))
        .and_then(|m| m.get("content"))
        .and_then(Value::as_str)
        && !text.is_empty()
    {
        events.push(CanonicalEvent::TextDelta(text.to_owned()));
    }
    if let Some(u) = val.get("usage") {
        events.push(CanonicalEvent::Usage(parse_openai_usage(u)));
    }
    let stop_reason = val
        .get("choices")
        .and_then(|c| c.get(0))
        .and_then(|c| c.get("finish_reason"))
        .and_then(Value::as_str)
        .map(map_openai_finish_reason)
        .unwrap_or(StopReason::EndTurn);
    events.push(CanonicalEvent::Done { stop_reason });
    Ok(events)
}

/// Parses one OpenAI SSE line from a `vscode-lm` bridge stream.
pub fn parse_openai_sse_line(
    line: &str,
    usage: &mut Usage,
) -> Result<Vec<CanonicalEvent>, BackendError> {
    let trimmed = line.trim();
    let Some(data) = trimmed.strip_prefix("data:") else {
        return Ok(Vec::new());
    };
    let data = data.trim();
    if data.is_empty() {
        return Ok(Vec::new());
    }
    if data == "[DONE]" {
        return Ok(vec![
            CanonicalEvent::Usage(*usage),
            CanonicalEvent::Done {
                stop_reason: StopReason::EndTurn,
            },
        ]);
    }

    let val: Value = serde_json::from_str(data)
        .map_err(|e| BackendError::Protocol(format!("invalid vscode-lm SSE JSON: {e}")))?;

    if let Some(u) = val.get("usage") {
        *usage = parse_openai_usage(u);
    }

    let mut events = Vec::new();
    if let Some(choice) = val.get("choices").and_then(|c| c.get(0)) {
        if let Some(text) = choice
            .get("delta")
            .and_then(|d| d.get("content"))
            .and_then(Value::as_str)
            && !text.is_empty()
        {
            events.push(CanonicalEvent::TextDelta(text.to_owned()));
        }
        if let Some(finish) = choice.get("finish_reason").and_then(Value::as_str) {
            events.push(CanonicalEvent::Usage(*usage));
            events.push(CanonicalEvent::Done {
                stop_reason: map_openai_finish_reason(finish),
            });
        }
    }
    Ok(events)
}

fn parse_openai_usage(u: &Value) -> Usage {
    Usage {
        input_tokens: u.get("prompt_tokens").and_then(Value::as_u64).unwrap_or(0),
        output_tokens: u
            .get("completion_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0),
    }
}

fn map_openai_finish_reason(raw: &str) -> StopReason {
    match raw {
        "length" => StopReason::MaxTokens,
        "tool_calls" => StopReason::ToolUse,
        _ => StopReason::EndTurn,
    }
}
