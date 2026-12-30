use std::collections::BTreeMap;
use std::time::Duration;

use tokio::sync::mpsc;
use tracing::debug;

use crate::backend::Backend;
use crate::backend::pool::PoolSnapshot;
use crate::backend::vscode_lm::VscodeLmBackend;
use crate::config::{LocalPreRouteConfig, ModelAliasTarget};
use crate::domain::{BackendError, CanonicalEvent, CanonicalRequest, OutputFormat};

const EVENT_CHANNEL_CAPACITY: usize = 64;

/// Returns `true` when `req` qualifies for local Ollama / LM Studio pre-routing (`HYBR-01`).
///
/// Conservative defaults keep tool-calling, structured JSON, vision/multimodal, and long
/// multi-turn reasoning prompts on the primary subscription pool while offloading short trivial
/// turns to the local loopback model.
pub fn is_eligible_for_local_preroute(req: &CanonicalRequest, cfg: &LocalPreRouteConfig) -> bool {
    if !cfg.enabled {
        return false;
    }
    if req.messages.len() > cfg.max_messages {
        return false;
    }
    if req.messages.iter().any(|m| !m.images.is_empty()) {
        return false;
    }
    if !cfg.allow_tools && !req.effective_tools().is_empty() {
        return false;
    }
    if !cfg.allow_structured && req.output_format != OutputFormat::Text {
        return false;
    }
    let total_chars: usize = req
        .system
        .as_deref()
        .map(str::len)
        .unwrap_or(0)
        .saturating_add(
            req.messages
                .iter()
                .map(|m| {
                    let tool_call_chars: usize = m
                        .tool_calls
                        .iter()
                        .map(|tc| tc.name.len() + tc.arguments.to_string().len())
                        .sum();
                    let tool_result_chars = m.tool_result.as_ref().map_or(0, |tr| tr.content.len());
                    m.content
                        .len()
                        .saturating_add(tool_call_chars)
                        .saturating_add(tool_result_chars)
                })
                .sum::<usize>(),
        );
    total_chars <= cfg.max_prompt_chars
}

/// Hybrid backend that pre-routes qualifying trivial turns to a loopback Ollama / LM Studio
/// server and transparently falls back pre-stream to the wrapped subscription backend (`HYBR-01`).
pub struct HybridPreRouteBackend<B> {
    config: LocalPreRouteConfig,
    local: VscodeLmBackend,
    fallback: B,
}

impl<B> HybridPreRouteBackend<B> {
    pub fn new(config: LocalPreRouteConfig, fallback: B) -> Result<Self, BackendError> {
        let local =
            VscodeLmBackend::new(config.url.clone())?.with_bearer_token(config.token.clone());
        Ok(Self {
            config,
            local,
            fallback,
        })
    }

    pub fn config(&self) -> &LocalPreRouteConfig {
        &self.config
    }

    pub fn inner(&self) -> &B {
        &self.fallback
    }
}

impl<B: Backend + 'static> Backend for HybridPreRouteBackend<B> {
    fn model_aliases(&self) -> Option<&BTreeMap<String, ModelAliasTarget>> {
        self.fallback.model_aliases()
    }

    fn pool_snapshot(&self) -> Option<PoolSnapshot> {
        self.fallback.pool_snapshot()
    }

    async fn complete(
        &self,
        req: CanonicalRequest,
    ) -> Result<mpsc::Receiver<Result<CanonicalEvent, BackendError>>, BackendError> {
        let alias_targeted = self.fallback.model_aliases().is_some_and(|aliases| {
            crate::config::resolve_model_alias(aliases, &req.model).is_some()
        });
        if alias_targeted || !is_eligible_for_local_preroute(&req, &self.config) {
            return self.fallback.complete(req).await;
        }

        let mut local_req = req.clone();
        local_req.model = self.config.model.clone();
        let timeout = Duration::from_secs(self.config.timeout_secs.max(1));
        let local_label = format!("local:{}", self.config.model);

        match tokio::time::timeout(timeout, self.local.complete(local_req)).await {
            Ok(Ok(mut local_rx)) => match tokio::time::timeout(timeout, local_rx.recv()).await {
                Ok(Some(Ok(first_event))) => {
                    debug!(
                        local_model = %self.config.model,
                        "hybrid pre-route committed on local loopback model"
                    );
                    let (tx, out_rx) = mpsc::channel(EVENT_CHANNEL_CAPACITY);
                    tokio::spawn(async move {
                        let mut sent_selected = false;
                        if matches!(first_event, CanonicalEvent::Done { .. }) {
                            if tx
                                .send(Ok(CanonicalEvent::BackendSelected(local_label.clone())))
                                .await
                                .is_err()
                            {
                                return;
                            }
                            sent_selected = true;
                        }
                        if tx.send(Ok(first_event)).await.is_err() {
                            return;
                        }
                        while let Some(item) = local_rx.recv().await {
                            if matches!(item, Ok(CanonicalEvent::Done { .. })) && !sent_selected {
                                if tx
                                    .send(Ok(CanonicalEvent::BackendSelected(local_label.clone())))
                                    .await
                                    .is_err()
                                {
                                    return;
                                }
                                sent_selected = true;
                            }
                            if tx.send(item).await.is_err() {
                                return;
                            }
                        }
                        if !sent_selected {
                            let _ = tx
                                .send(Ok(CanonicalEvent::BackendSelected(local_label)))
                                .await;
                        }
                    });
                    Ok(out_rx)
                }
                Ok(Some(Err(err))) => {
                    debug!(
                        error = %err,
                        "local pre-route returned pre-stream error; falling back to subscription pool"
                    );
                    self.fallback.complete(req).await
                }
                Ok(None) => {
                    debug!(
                        "local pre-route closed before first event; falling back to subscription pool"
                    );
                    self.fallback.complete(req).await
                }
                Err(_) => {
                    debug!(
                        "local pre-route timed out before first event; falling back to subscription pool"
                    );
                    self.fallback.complete(req).await
                }
            },
            Ok(Err(err)) => {
                debug!(
                    error = %err,
                    "local pre-route unreachable; falling back to subscription pool"
                );
                self.fallback.complete(req).await
            }
            Err(_) => {
                debug!("local pre-route connect timed out; falling back to subscription pool");
                self.fallback.complete(req).await
            }
        }
    }
}
