use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::mpsc;

use crate::backend::Backend;
use crate::config::{
    BackendQuotaConfig, DEFAULT_COOLDOWN_SECS, DEFAULT_STICKY_TTL_SECS, ModelAliasTarget,
    resolve_model_alias,
};
use crate::domain::{BackendError, BackendId, CanonicalEvent, CanonicalRequest};

const EVENT_CHANNEL_CAPACITY: usize = 64;

/// Monotonic clock abstraction enabling deterministic cooldown and window tests.
pub trait Clock: Send + Sync {
    fn now(&self) -> Instant;
}

/// Production clock backed by [`Instant::now`].
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// Single member inside a [`PooledBackend`].
pub struct PoolMember<B> {
    pub id: BackendId,
    pub backend: Arc<B>,
}

/// Runtime policy controlling alias resolution, cooldowns, quotas, and stickiness.
#[derive(Debug, Clone)]
pub struct PoolConfig {
    pub sticky_ttl: Duration,
    pub default_cooldown: Duration,
    pub quotas: BTreeMap<BackendId, BackendQuotaConfig>,
    pub aliases: BTreeMap<String, ModelAliasTarget>,
}

impl Default for PoolConfig {
    fn default() -> Self {
        Self {
            sticky_ttl: Duration::from_secs(DEFAULT_STICKY_TTL_SECS),
            default_cooldown: Duration::from_secs(DEFAULT_COOLDOWN_SECS),
            quotas: BTreeMap::new(),
            aliases: BTreeMap::new(),
        }
    }
}

#[derive(Default)]
struct PoolState {
    cooldowns: BTreeMap<BackendId, Instant>,
}

/// Sequential, pre-stream-failover subscription pool implementing [`Backend`].
pub struct PooledBackend<B> {
    members: Vec<PoolMember<B>>,
    config: PoolConfig,
    clock: Arc<dyn Clock>,
    state: Mutex<PoolState>,
}

impl<B> PooledBackend<B> {
    pub fn new(members: Vec<PoolMember<B>>, config: PoolConfig) -> Self {
        Self::with_clock(members, config, Arc::new(SystemClock))
    }

    pub fn with_clock(
        members: Vec<PoolMember<B>>,
        config: PoolConfig,
        clock: Arc<dyn Clock>,
    ) -> Self {
        assert!(!members.is_empty(), "PooledBackend requires at least one member");
        Self {
            members,
            config,
            clock,
            state: Mutex::new(PoolState::default()),
        }
    }

    pub fn primary_backend_id(&self) -> BackendId {
        self.members[0].id
    }

    pub fn member_ids(&self) -> Vec<BackendId> {
        self.members.iter().map(|m| m.id).collect()
    }

    fn candidate_indices(&self, preferred: Option<BackendId>, now: Instant) -> Vec<usize> {
        let mut state = self.state.lock().expect("pool state lock poisoned");
        state.cooldowns.retain(|_, until| *until > now);

        let mut indices = Vec::with_capacity(self.members.len());
        if let Some(target_id) = preferred
            && let Some(idx) = self.members.iter().position(|m| m.id == target_id)
            && !state.cooldowns.contains_key(&target_id)
        {
            indices.push(idx);
        }

        for (idx, member) in self.members.iter().enumerate() {
            if !indices.contains(&idx) && !state.cooldowns.contains_key(&member.id) {
                indices.push(idx);
            }
        }
        indices
    }

    fn record_cooldown(&self, backend_id: BackendId, now: Instant) {
        let mut state = self.state.lock().expect("pool state lock poisoned");
        let until = now + self.config.default_cooldown;
        state
            .cooldowns
            .entry(backend_id)
            .and_modify(|existing| {
                if until > *existing {
                    *existing = until;
                }
            })
            .or_insert(until);
    }

    fn next_retry_after_secs(&self, now: Instant) -> u64 {
        let state = self.state.lock().expect("pool state lock poisoned");
        state
            .cooldowns
            .values()
            .filter_map(|until| until.checked_duration_since(now))
            .map(|dur| dur.as_secs().max(1))
            .min()
            .unwrap_or(1)
    }
}

impl<B: Backend + 'static> Backend for PooledBackend<B> {
    async fn complete(
        &self,
        req: CanonicalRequest,
    ) -> Result<mpsc::Receiver<Result<CanonicalEvent, BackendError>>, BackendError> {
        let mut effective_req = req;
        let preferred_backend = resolve_model_alias(&self.config.aliases, &effective_req.model)
            .map(|target| {
                effective_req.model = target.model.clone();
                target.backend
            });

        let now = self.clock.now();
        let candidates = self.candidate_indices(preferred_backend, now);
        if candidates.is_empty() {
            return Err(BackendError::RateLimited {
                retry_after_secs: self.next_retry_after_secs(now),
            });
        }

        for idx in candidates {
            let member = &self.members[idx];
            let mut rx = match member.backend.complete(effective_req.clone()).await {
                Ok(rx) => rx,
                Err(_) => {
                    self.record_cooldown(member.id, self.clock.now());
                    continue;
                }
            };

            match rx.recv().await {
                Some(Ok(first_event)) => {
                    let (out_tx, out_rx) = mpsc::channel(EVENT_CHANNEL_CAPACITY);
                    tokio::spawn(async move {
                        if out_tx.send(Ok(first_event)).await.is_err() {
                            return;
                        }
                        while let Some(item) = rx.recv().await {
                            if out_tx.send(item).await.is_err() {
                                return;
                            }
                        }
                    });
                    return Ok(out_rx);
                }
                Some(Err(_)) | None => {
                    self.record_cooldown(member.id, self.clock.now());
                }
            }
        }

        Err(BackendError::RateLimited {
            retry_after_secs: self.next_retry_after_secs(self.clock.now()),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::backend::AnyBackend;
    use crate::config::SubrunConfig;
    use crate::domain::{CanonicalMessage, CanonicalRole, OutputFormat, StopReason, ToolChoice};

    type ScriptedEvent = Result<CanonicalEvent, BackendError>;
    type ScriptedOutcome = Result<Vec<ScriptedEvent>, BackendError>;

    struct ScriptedBackend {
        calls: AtomicUsize,
        outcome: Mutex<VecDeque<ScriptedOutcome>>,
    }

    impl ScriptedBackend {
        fn new(outcomes: Vec<ScriptedOutcome>) -> Self {
            Self {
                calls: AtomicUsize::new(0),
                outcome: Mutex::new(outcomes.into()),
            }
        }

        fn call_count(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    impl Backend for ScriptedBackend {
        async fn complete(
            &self,
            _req: CanonicalRequest,
        ) -> Result<mpsc::Receiver<Result<CanonicalEvent, BackendError>>, BackendError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let next = self
                .outcome
                .lock()
                .expect("scripted lock")
                .pop_front()
                .expect("scripted outcome available")?;
            let (tx, rx) = mpsc::channel(16);
            tokio::spawn(async move {
                for ev in next {
                    let _ = tx.send(ev).await;
                }
            });
            Ok(rx)
        }
    }

    fn sample_req(model: &str) -> CanonicalRequest {
        CanonicalRequest {
            model: model.to_owned(),
            system: None,
            messages: vec![CanonicalMessage::text(CanonicalRole::User, "ping")],
            stream: true,
            max_tokens: None,
            tools: Vec::new(),
            tool_choice: ToolChoice::Auto,
            output_format: OutputFormat::Text,
        }
    }

    #[test]
    fn config_deserializes_and_resolves_exact_model_alias() {
        let json = r#"{
            "pool": ["claude", "copilot", "agy"],
            "quotas": {
                "claude": { "window_5h": { "limit_requests": 100, "limit_tokens": 50000 } }
            },
            "aliases": {
                "gpt-4o": { "backend": "copilot", "model": "claude-sonnet-4-5" }
            },
            "vscode_lm": { "url": "http://127.0.0.1:4001/v1/chat/completions", "token": "tok" }
        }"#;
        let cfg: SubrunConfig = serde_json::from_str(json).expect("valid config");
        cfg.validate().expect("validates");
        let resolved = cfg.resolve_model_alias("gpt-4o").expect("alias resolved");
        assert_eq!(resolved.backend, BackendId::Copilot);
        assert_eq!(resolved.model, "claude-sonnet-4-5");
    }

    #[tokio::test]
    async fn tracer_failover_is_pre_stream_and_commits_on_first_ok_event() {
        let a = Arc::new(ScriptedBackend::new(vec![
            Err(BackendError::UpstreamStatus {
                status: 429,
                body: "slow down".to_owned(),
            }),
        ]));
        let b = Arc::new(ScriptedBackend::new(vec![Ok(vec![
            Ok(CanonicalEvent::TextDelta("from-b".to_owned())),
            Ok(CanonicalEvent::Done {
                stop_reason: StopReason::EndTurn,
            }),
        ])]));

        let pool = PooledBackend::new(
            vec![
                PoolMember {
                    id: BackendId::Claude,
                    backend: Arc::clone(&a),
                },
                PoolMember {
                    id: BackendId::Copilot,
                    backend: Arc::clone(&b),
                },
            ],
            PoolConfig::default(),
        );

        let mut rx = pool.complete(sample_req("claude-sonnet-4-5")).await.unwrap();
        assert_eq!(
            rx.recv().await.unwrap().unwrap(),
            CanonicalEvent::TextDelta("from-b".to_owned())
        );
        assert_eq!(a.call_count(), 1);
        assert_eq!(b.call_count(), 1);

        // Verify post-first-event commit never fails over.
        let c = Arc::new(ScriptedBackend::new(vec![Ok(vec![
            Ok(CanonicalEvent::TextDelta("partial".to_owned())),
            Err(BackendError::Other("mid-stream boom".to_owned())),
        ])]));
        let d = Arc::new(ScriptedBackend::new(vec![]));
        let pool2 = PooledBackend::new(
            vec![
                PoolMember {
                    id: BackendId::Claude,
                    backend: Arc::clone(&c),
                },
                PoolMember {
                    id: BackendId::Copilot,
                    backend: Arc::clone(&d),
                },
            ],
            PoolConfig::default(),
        );

        let mut rx2 = pool2.complete(sample_req("claude-sonnet-4-5")).await.unwrap();
        assert_eq!(
            rx2.recv().await.unwrap().unwrap(),
            CanonicalEvent::TextDelta("partial".to_owned())
        );
        assert!(rx2.recv().await.unwrap().is_err());
        assert_eq!(c.call_count(), 1);
        assert_eq!(d.call_count(), 0);
    }

    #[test]
    fn any_backend_pool_compiles_without_recursion() {
        let member = AnyBackend::new(
            BackendId::VscodeLm,
            "http://127.0.0.1:4000/v1/chat/completions".to_owned(),
            crate::domain::ToolBridgeMode::Auto,
        )
        .expect("vscode-lm backend");
        let pooled = AnyBackend::Pool(Box::new(PooledBackend::new(
            vec![PoolMember {
                id: BackendId::VscodeLm,
                backend: Arc::new(member),
            }],
            PoolConfig::default(),
        )));
        match pooled {
            AnyBackend::Pool(p) => assert_eq!(p.primary_backend_id(), BackendId::VscodeLm),
            _ => panic!("expected Pool variant"),
        }
    }
}
