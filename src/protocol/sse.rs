use std::collections::VecDeque;
use std::convert::Infallible;

use bytes::Bytes;
use futures_util::{Stream, stream};
use serde_json::Value;
use tokio::sync::mpsc;

use crate::domain::{BackendError, CanonicalEvent, StopReason, StreamTransitionError, Usage};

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
    fn encode_frame(
        &mut self,
        event: CanonicalEvent,
    ) -> Result<Vec<String>, StreamTransitionError>;
    fn error_frames(&mut self, message: &str) -> Vec<String>;
    fn finish_frames(&mut self) -> Vec<String>;
}

/// Drains a backend event channel into a complete response tuple.
pub async fn collect_non_streaming(
    mut rx: mpsc::Receiver<Result<CanonicalEvent, BackendError>>,
) -> Result<(String, Usage, StopReason), BackendError> {
    let mut text = String::new();
    let mut usage = Usage::default();
    let mut stop_reason = StopReason::EndTurn;

    while let Some(item) = rx.recv().await {
        match item? {
            CanonicalEvent::TextDelta(delta) => text.push_str(&delta),
            CanonicalEvent::Usage(u) => usage = u,
            CanonicalEvent::Done { stop_reason: sr } => {
                stop_reason = sr;
                break;
            }
        }
    }

    Ok((text, usage, stop_reason))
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
