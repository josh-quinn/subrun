use std::collections::{BTreeMap, VecDeque};
use std::convert::Infallible;

use bytes::Bytes;
use futures_util::{Stream, stream};
use serde_json::{Map, Value};
use tokio::sync::mpsc;

use crate::domain::{
    BackendError, CanonicalEvent, ReasoningSignature, StopReason, StreamTransitionError, ToolCall,
    Usage,
};

pub fn format_sse_data(payload: &Value) -> String {
    format!("data: {payload}\n\n")
}

pub fn format_sse_event(event: &str, payload: &Value) -> String {
    format!("event: {event}\ndata: {payload}\n\n")
}

pub fn format_sse_done() -> String {
    "data: [DONE]\n\n".to_owned()
}

pub trait SseEncoder: Send + 'static {
    fn start_frames(&mut self) -> Vec<String>;
    fn encode_frame(&mut self, event: CanonicalEvent)
    -> Result<Vec<String>, StreamTransitionError>;
    fn error_frames(&mut self, message: &str) -> Vec<String>;
    fn finish_frames(&mut self) -> Vec<String>;
}

/// Aggregated result drained from a backend event stream for non-streaming responses.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CollectedResponse {
    pub selected_backend: Option<String>,
    pub text: String,
    pub tool_calls: Vec<ToolCall>,
    pub reasoning_signatures: Vec<ReasoningSignature>,
    pub usage: Usage,
    pub stop_reason: StopReason,
}

struct PartialToolCall {
    id: String,
    name: String,
    arguments_json: String,
}

const MAX_RESPONSE_BUFFER_BYTES: usize = 16 * 1024 * 1024;
const MAX_TOOL_CALLS_COLLECTED: usize = 128;

/// Drains a backend event channel into a [`CollectedResponse`].
pub async fn collect_non_streaming(
    mut rx: mpsc::Receiver<Result<CanonicalEvent, BackendError>>,
) -> Result<CollectedResponse, BackendError> {
    let mut selected_backend = None;
    let mut text = String::new();
    let mut partials: BTreeMap<usize, PartialToolCall> = BTreeMap::new();
    let mut reasoning_signatures = Vec::new();
    let mut usage = Usage::default();
    let mut stop_reason = StopReason::EndTurn;

    while let Some(item) = rx.recv().await {
        match item? {
            CanonicalEvent::BackendSelected(backend) => selected_backend = Some(backend),
            CanonicalEvent::TextDelta(delta) => {
                if text.len().saturating_add(delta.len()) > MAX_RESPONSE_BUFFER_BYTES {
                    return Err(BackendError::Protocol(format!(
                        "response text exceeded {MAX_RESPONSE_BUFFER_BYTES} byte buffer limit"
                    )));
                }
                text.push_str(&delta);
            }
            CanonicalEvent::ReasoningSignature(sig) => {
                if reasoning_signatures.len()
                    < crate::protocol::reasoning_vault::MAX_SIGNATURES_PER_RESPONSE
                {
                    reasoning_signatures.push(sig);
                }
            }
            CanonicalEvent::ToolCallStart { index, id, name } => {
                if !partials.contains_key(&index) && partials.len() >= MAX_TOOL_CALLS_COLLECTED {
                    return Err(BackendError::Protocol(format!(
                        "tool calls exceeded maximum of {MAX_TOOL_CALLS_COLLECTED}"
                    )));
                }
                partials.insert(
                    index,
                    PartialToolCall {
                        id,
                        name,
                        arguments_json: String::new(),
                    },
                );
            }
            CanonicalEvent::ToolCallDelta {
                index,
                arguments_json,
            } => {
                let entry = partials.get_mut(&index).ok_or_else(|| {
                    BackendError::Protocol(format!(
                        "received tool call delta for unknown index {index}"
                    ))
                })?;
                entry.arguments_json.push_str(&arguments_json);
            }
            CanonicalEvent::ToolCallEnd { index } => {
                if !partials.contains_key(&index) {
                    return Err(BackendError::Protocol(format!(
                        "received tool call end for unknown index {index}"
                    )));
                }
            }
            CanonicalEvent::Usage(u) => usage = u,
            CanonicalEvent::Done { stop_reason: sr } => {
                stop_reason = sr;
                break;
            }
        }
    }

    let mut tool_calls = Vec::with_capacity(partials.len());
    for (index, partial) in partials {
        let trimmed = partial.arguments_json.trim();
        let arguments = if trimmed.is_empty() {
            Value::Object(Map::new())
        } else {
            serde_json::from_str::<Value>(trimmed).map_err(|e| {
                BackendError::Protocol(format!(
                    "invalid JSON arguments for tool call '{}' (index {index}): {e}",
                    partial.name
                ))
            })?
        };
        tool_calls.push(ToolCall {
            id: partial.id,
            name: partial.name,
            arguments,
        });
    }

    Ok(CollectedResponse {
        selected_backend,
        text,
        tool_calls,
        reasoning_signatures,
        usage,
        stop_reason,
    })
}

struct StreamState<E: SseEncoder> {
    rx: mpsc::Receiver<Result<CanonicalEvent, BackendError>>,
    encoder: E,
    pending: VecDeque<String>,
    done: bool,
}

/// Converts a backend event channel into an SSE byte stream using `encoder`.
pub fn event_stream_to_sse<E: SseEncoder>(
    rx: mpsc::Receiver<Result<CanonicalEvent, BackendError>>,
    mut encoder: E,
) -> impl Stream<Item = Result<Bytes, Infallible>> + Send + 'static {
    let pending = VecDeque::from(encoder.start_frames());
    let state = StreamState {
        rx,
        encoder,
        pending,
        done: false,
    };

    stream::unfold(state, |mut st| async move {
        loop {
            if let Some(frame) = st.pending.pop_front() {
                return Some((Ok(Bytes::from(frame)), st));
            }
            if st.done {
                return None;
            }
            match st.rx.recv().await {
                Some(Ok(event)) => match st.encoder.encode_frame(event) {
                    Ok(frames) => st.pending.extend(frames),
                    Err(err) => {
                        st.pending.extend(st.encoder.error_frames(&err.to_string()));
                        st.done = true;
                    }
                },
                Some(Err(err)) => {
                    st.pending.extend(st.encoder.error_frames(&err.to_string()));
                    st.done = true;
                }
                None => {
                    st.pending.extend(st.encoder.finish_frames());
                    st.done = true;
                }
            }
        }
    })
}
