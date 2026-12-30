use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::sync::mpsc;

use subrun::backend::Backend;
use subrun::backend::pool::{
    Clock, MAX_STICKY_ENTRIES, PoolConfig, PoolMember, PooledBackend, WINDOW_5H_SECS,
    WINDOW_7D_SECS, classify_rate_limit, is_quota_shed,
};
use subrun::config::{
    BackendQuotaConfig, ConfigError, ModelAliasTarget, QuotaWindowConfig, SubrunConfig,
    load_config_with_default, merge_runtime_config, parse_pool_arg,
};
use subrun::domain::{
    BackendError, BackendId, CanonicalEvent, CanonicalMessage, CanonicalRequest, CanonicalRole,
    OutputFormat, StopReason, ToolChoice, Usage,
};
use subrun::proxy::router::build_router;

#[derive(Clone)]
struct ManualClock {
    now: Arc<Mutex<Instant>>,
}

impl ManualClock {
    fn new() -> Self {
        Self {
            now: Arc::new(Mutex::new(Instant::now())),
        }
    }

    fn advance(&self, dur: Duration) {
        let mut guard = self.now.lock().expect("clock lock");
        *guard += dur;
    }
}

impl Clock for ManualClock {
    fn now(&self) -> Instant {
        *self.now.lock().expect("clock lock")
    }
}

type MockEvent = Result<CanonicalEvent, BackendError>;
type MockOutcome = Result<Vec<MockEvent>, BackendError>;

struct MockBackend {
    calls: AtomicUsize,
    seen_models: Mutex<Vec<String>>,
    outcomes: Mutex<VecDeque<MockOutcome>>,
}

impl MockBackend {
    fn new(outcomes: Vec<MockOutcome>) -> Self {
        Self {
            calls: AtomicUsize::new(0),
            seen_models: Mutex::new(Vec::new()),
            outcomes: Mutex::new(outcomes.into()),
        }
    }

    fn ok_text(text: &str) -> MockOutcome {
        Ok(vec![
            Ok(CanonicalEvent::TextDelta(text.to_owned())),
            Ok(CanonicalEvent::Done {
                stop_reason: StopReason::EndTurn,
            }),
        ])
    }

    fn ok_text_usage(text: &str, input_tokens: u64, output_tokens: u64) -> MockOutcome {
        Ok(vec![
            Ok(CanonicalEvent::TextDelta(text.to_owned())),
            Ok(CanonicalEvent::Usage(Usage {
                input_tokens,
                output_tokens,
            })),
            Ok(CanonicalEvent::Done {
                stop_reason: StopReason::EndTurn,
            }),
        ])
    }

    fn call_count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn seen_models(&self) -> Vec<String> {
        self.seen_models.lock().expect("models lock").clone()
    }
}

impl Backend for MockBackend {
    async fn complete(
        &self,
        req: CanonicalRequest,
    ) -> Result<mpsc::Receiver<Result<CanonicalEvent, BackendError>>, BackendError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.seen_models
            .lock()
            .expect("models lock")
            .push(req.model);
        let outcome = self
            .outcomes
            .lock()
            .expect("outcomes lock")
            .pop_front()
            .unwrap_or_else(|| Self::ok_text("default"))?;
        let (tx, rx) = mpsc::channel(16);
        tokio::spawn(async move {
            for ev in outcome {
                if tx.send(ev).await.is_err() {
                    return;
                }
            }
        });
        Ok(rx)
    }
}

fn make_req(model: &str, system: Option<&str>, content: &str) -> CanonicalRequest {
    CanonicalRequest {
        model: model.to_owned(),
        system: system.map(str::to_owned),
        messages: vec![CanonicalMessage::text(CanonicalRole::User, content)],
        stream: true,
        max_tokens: None,
        tools: Vec::new(),
        tool_choice: ToolChoice::Auto,
        output_format: OutputFormat::Text,
    }
}

async fn drain_events(
    mut rx: mpsc::Receiver<Result<CanonicalEvent, BackendError>>,
) -> Vec<MockEvent> {
    let mut out = Vec::new();
    while let Some(ev) = rx.recv().await {
        out.push(ev);
    }
    out
}

#[test]
fn config_validation_rejects_invalid_inputs_and_allows_self_pin_and_empty_pool() {
    let td = TempDir::new().expect("tempdir");

    // Default missing returns Ok(None).
    let missing_default = td.path().join("absent.json");
    assert!(
        load_config_with_default(None, Some(&missing_default))
            .unwrap()
            .is_none()
    );

    // Explicit missing fails closed.
    assert!(matches!(
        load_config_with_default(Some(&missing_default), None),
        Err(ConfigError::Io { .. })
    ));

    // Malformed default fails closed.
    let bad_default = td.path().join("bad.json");
    fs::write(&bad_default, "{ not json").unwrap();
    assert!(matches!(
        load_config_with_default(None, Some(&bad_default)),
        Err(ConfigError::Parse { .. })
    ));

    // Unknown JSON field rejected.
    let unknown_field = r#"{ "pool": ["claude"], "bogus": true }"#;
    assert!(serde_json::from_str::<SubrunConfig>(unknown_field).is_err());

    // Unknown backend rejected.
    let unknown_backend = r#"{ "pool": ["claude", "grok"] }"#;
    assert!(serde_json::from_str::<SubrunConfig>(unknown_backend).is_err());

    // Empty pool with alias + self-pin is allowed (for CLI --backend / --pool).
    let minimal: SubrunConfig = serde_json::from_str(
        r#"{
            "aliases": {
                "claude-sonnet-4-5": { "backend": "claude", "model": "claude-sonnet-4-5" },
                "claude-sonnet-*": { "backend": "claude", "model": "claude-sonnet-4-5" }
            }
        }"#,
    )
    .expect("minimal config parses");
    minimal.validate().expect("empty pool and self-pin allowed");
    assert_eq!(minimal.sticky_ttl_secs, 3600);
    assert_eq!(minimal.default_cooldown_secs, 60);

    // Duplicate pool member rejected.
    let dup: SubrunConfig = serde_json::from_str(r#"{ "pool": ["claude", "claude"] }"#).unwrap();
    assert!(dup.validate().is_err());

    // Zero sticky_ttl_secs / default_cooldown_secs rejected.
    let zero_ttl: SubrunConfig = serde_json::from_str(r#"{ "sticky_ttl_secs": 0 }"#).unwrap();
    assert!(zero_ttl.validate().is_err());
    let zero_cd: SubrunConfig = serde_json::from_str(r#"{ "default_cooldown_secs": 0 }"#).unwrap();
    assert!(zero_cd.validate().is_err());

    // Invalid wildcards rejected.
    for key in ["", "   ", "claude-*-fast", "claude-**"] {
        let cfg = SubrunConfig {
            aliases: BTreeMap::from([(
                key.to_owned(),
                ModelAliasTarget {
                    backend: BackendId::Claude,
                    model: "claude-sonnet-4-5".to_owned(),
                },
            )]),
            ..SubrunConfig::default()
        };
        assert!(cfg.validate().is_err(), "expected invalid key '{key}'");
    }

    // Empty alias target model rejected.
    let empty_target = SubrunConfig {
        aliases: BTreeMap::from([(
            "gpt-4o".to_owned(),
            ModelAliasTarget {
                backend: BackendId::Claude,
                model: "  ".to_owned(),
            },
        )]),
        ..SubrunConfig::default()
    };
    assert!(empty_target.validate().is_err());

    // Target backend absent from non-empty pool rejected.
    let absent_target = SubrunConfig {
        pool: vec![BackendId::Claude],
        aliases: BTreeMap::from([(
            "gpt-4o".to_owned(),
            ModelAliasTarget {
                backend: BackendId::Copilot,
                model: "gpt-4o".to_owned(),
            },
        )]),
        ..SubrunConfig::default()
    };
    assert!(absent_target.validate().is_err());

    // Multi-step alias cycles (exact and prefix) rejected.
    let exact_cycle = SubrunConfig {
        pool: vec![BackendId::Claude, BackendId::Copilot],
        aliases: BTreeMap::from([
            (
                "alpha".to_owned(),
                ModelAliasTarget {
                    backend: BackendId::Claude,
                    model: "beta".to_owned(),
                },
            ),
            (
                "beta".to_owned(),
                ModelAliasTarget {
                    backend: BackendId::Copilot,
                    model: "alpha".to_owned(),
                },
            ),
        ]),
        ..SubrunConfig::default()
    };
    assert!(exact_cycle.validate().is_err());

    let prefix_cycle = SubrunConfig {
        pool: vec![BackendId::Claude, BackendId::Copilot],
        aliases: BTreeMap::from([
            (
                "foo-*".to_owned(),
                ModelAliasTarget {
                    backend: BackendId::Claude,
                    model: "bar-1".to_owned(),
                },
            ),
            (
                "bar-*".to_owned(),
                ModelAliasTarget {
                    backend: BackendId::Copilot,
                    model: "foo-1".to_owned(),
                },
            ),
        ]),
        ..SubrunConfig::default()
    };
    assert!(prefix_cycle.validate().is_err());

    // parse_pool_arg validation.
    assert_eq!(
        parse_pool_arg("claude,copilot,vscode-lm").unwrap(),
        vec![BackendId::Claude, BackendId::Copilot, BackendId::VscodeLm]
    );
    for bad in [
        "",
        "   ",
        "claude,",
        ",copilot",
        "claude, ,agy",
        "claude,unknown",
        "claude,claude",
    ] {
        assert!(parse_pool_arg(bad).is_err(), "expected bad pool '{bad}'");
    }

    // merge_runtime_config precedence and fail-closed missing backend.
    assert!(matches!(
        merge_runtime_config(None, None, None),
        Err(ConfigError::MissingBackendOrPool)
    ));
    let merged = merge_runtime_config(
        Some(SubrunConfig {
            pool: vec![BackendId::Agy],
            ..SubrunConfig::default()
        }),
        None,
        Some(vec![BackendId::Claude, BackendId::Copilot]),
    )
    .unwrap();
    assert_eq!(merged.pool, vec![BackendId::Claude, BackendId::Copilot]);

    // Loopback-only vscode_lm.url validation and CLI override alias target re-validation.
    for good_url in [
        "http://127.0.0.1:4000/v1/chat/completions",
        "http://localhost:4000/v1/chat/completions",
        "http://[::1]:4000/v1/chat/completions",
        "https://127.0.0.2/v1/chat/completions",
    ] {
        let cfg = SubrunConfig {
            vscode_lm: subrun::config::VscodeLmConfig {
                url: Some(good_url.to_owned()),
                token: None,
            },
            ..SubrunConfig::default()
        };
        assert!(
            cfg.validate().is_ok(),
            "expected valid loopback url {good_url}"
        );
    }
    for bad_url in [
        "http://0.0.0.0:4000/v1/chat/completions",
        "http://192.168.1.10:4000/v1/chat/completions",
        "https://evil.example/v1/chat/completions",
        "http://127.0.0.1@evil.example/v1/chat/completions",
        "ftp://127.0.0.1:4000/v1/chat/completions",
        "http://127.0.0.1:0/v1/chat/completions",
    ] {
        let cfg = SubrunConfig {
            vscode_lm: subrun::config::VscodeLmConfig {
                url: Some(bad_url.to_owned()),
                token: None,
            },
            ..SubrunConfig::default()
        };
        assert!(
            cfg.validate().is_err(),
            "expected rejected non-loopback url {bad_url}"
        );
        assert!(
            subrun::backend::vscode_lm::VscodeLmBackend::new(bad_url).is_err(),
            "VscodeLmBackend::new must reject {bad_url}"
        );
    }

    let alias_cfg = SubrunConfig {
        pool: Vec::new(),
        aliases: BTreeMap::from([(
            "gpt-4o".to_owned(),
            ModelAliasTarget {
                backend: BackendId::Copilot,
                model: "gpt-4o".to_owned(),
            },
        )]),
        ..SubrunConfig::default()
    };
    assert!(
        merge_runtime_config(Some(alias_cfg.clone()), Some(BackendId::Claude), None).is_err(),
        "CLI --backend override excluding alias target must fail closed"
    );
    assert!(
        merge_runtime_config(
            Some(alias_cfg.clone()),
            None,
            Some(vec![BackendId::Claude, BackendId::Agy])
        )
        .is_err(),
        "CLI --pool override excluding alias target must fail closed"
    );
    assert!(
        merge_runtime_config(
            Some(alias_cfg),
            None,
            Some(vec![BackendId::Claude, BackendId::Copilot])
        )
        .is_ok(),
        "CLI --pool override containing alias target should succeed"
    );

    // OpenAiSseParser suppresses duplicate Done on trailing data: [DONE] after finish_reason.
    let mut sse_parser = subrun::backend::vscode_lm::OpenAiSseParser::new();
    let finish_events = sse_parser
        .parse_line(
            r#"data: {"choices":[{"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":3,"completion_tokens":5}}"#,
        )
        .unwrap();
    assert!(finish_events.iter().any(|e| matches!(
        e,
        CanonicalEvent::Done {
            stop_reason: StopReason::EndTurn
        }
    )));
    let trailing_done = sse_parser.parse_line("data: [DONE]").unwrap();
    assert!(
        trailing_done.is_empty(),
        "trailing [DONE] after finish_reason must not emit duplicate Done, got: {trailing_done:?}"
    );
}

#[test]
fn model_alias_prefers_exact_then_longest_prefix_single_pass() {
    let cfg = SubrunConfig {
        pool: vec![BackendId::Claude, BackendId::Copilot, BackendId::Agy],
        aliases: BTreeMap::from([
            (
                "claude-*".to_owned(),
                ModelAliasTarget {
                    backend: BackendId::Agy,
                    model: "generic-claude".to_owned(),
                },
            ),
            (
                "claude-sonnet-*".to_owned(),
                ModelAliasTarget {
                    backend: BackendId::Copilot,
                    model: "sonnet-mapped".to_owned(),
                },
            ),
            (
                "claude-sonnet-4-5".to_owned(),
                ModelAliasTarget {
                    backend: BackendId::Claude,
                    model: "exact-sonnet".to_owned(),
                },
            ),
        ]),
        ..SubrunConfig::default()
    };
    cfg.validate().unwrap();

    // Exact match wins over prefix match.
    let exact = cfg.resolve_model_alias("claude-sonnet-4-5").unwrap();
    assert_eq!(exact.backend, BackendId::Claude);
    assert_eq!(exact.model, "exact-sonnet");

    // Longest prefix wins over shorter prefix.
    let prefix = cfg.resolve_model_alias("claude-sonnet-4-6").unwrap();
    assert_eq!(prefix.backend, BackendId::Copilot);
    assert_eq!(prefix.model, "sonnet-mapped");

    let short = cfg.resolve_model_alias("claude-opus-4").unwrap();
    assert_eq!(short.backend, BackendId::Agy);
    assert_eq!(short.model, "generic-claude");

    // Single-pass: does not chain exact -> prefix.
    let chained_cfg = SubrunConfig {
        pool: vec![BackendId::Claude, BackendId::Copilot],
        aliases: BTreeMap::from([
            (
                "alias-a".to_owned(),
                ModelAliasTarget {
                    backend: BackendId::Claude,
                    model: "alias-b".to_owned(),
                },
            ),
            (
                "alias-b".to_owned(),
                ModelAliasTarget {
                    backend: BackendId::Copilot,
                    model: "final-model".to_owned(),
                },
            ),
        ]),
        ..SubrunConfig::default()
    };
    chained_cfg.validate().unwrap();
    let one_hop = chained_cfg.resolve_model_alias("alias-a").unwrap();
    assert_eq!(one_hop.backend, BackendId::Claude);
    assert_eq!(one_hop.model, "alias-b");
}

#[test]
fn quota_shed_integer_boundaries_and_rate_limit_classification() {
    assert!(!is_quota_shed(89, 100));
    assert!(!is_quota_shed(899, 1000));
    assert!(!is_quota_shed(u64::MAX, 0));
    assert!(is_quota_shed(90, 100));
    assert!(is_quota_shed(100, 100));
    assert!(is_quota_shed(u64::MAX, u64::MAX));

    let default_cd = Duration::from_secs(60);
    assert_eq!(
        classify_rate_limit(
            &BackendError::UpstreamStatus {
                status: 429,
                body: String::new()
            },
            default_cd
        ),
        Some(default_cd)
    );
    assert_eq!(
        classify_rate_limit(
            &BackendError::UpstreamStatus {
                status: 529,
                body: String::new()
            },
            default_cd
        ),
        Some(default_cd)
    );
    assert_eq!(
        classify_rate_limit(
            &BackendError::RateLimited {
                retry_after_secs: 12
            },
            default_cd
        ),
        Some(Duration::from_secs(12))
    );
    assert_eq!(
        classify_rate_limit(
            &BackendError::Protocol("RESOURCE_EXHAUSTED: quota exceeded".to_owned()),
            default_cd
        ),
        Some(default_cd)
    );
    assert_eq!(
        classify_rate_limit(
            &BackendError::UpstreamStatus {
                status: 500,
                body: "internal error".to_owned()
            },
            default_cd
        ),
        None
    );
}

#[tokio::test]
async fn rolling_5h_and_7d_windows_shed_at_90_percent_and_evict_with_manual_clock() {
    let clock = ManualClock::new();
    let a = Arc::new(MockBackend::new(vec![
        // Emit Usage as FIRST event to verify pre-relay token accounting.
        Ok(vec![
            Ok(CanonicalEvent::Usage(Usage {
                input_tokens: 45,
                output_tokens: 45,
            })),
            Ok(CanonicalEvent::TextDelta("a-tok".to_owned())),
            Ok(CanonicalEvent::Done {
                stop_reason: StopReason::EndTurn,
            }),
        ]),
        MockBackend::ok_text("a-recovered"),
    ]));
    let b = Arc::new(MockBackend::new(vec![MockBackend::ok_text("b-spill")]));

    let quotas = BTreeMap::from([(
        BackendId::Claude,
        BackendQuotaConfig {
            window_5h: Some(QuotaWindowConfig {
                limit_requests: 0,
                limit_tokens: 100, // 90/100 sheds immediately
            }),
            window_7d: Some(QuotaWindowConfig {
                limit_requests: 10,
                limit_tokens: 0,
            }),
        },
    )]);

    let pool = PooledBackend::with_clock(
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
        PoolConfig {
            sticky_ttl: Duration::from_secs(3600),
            default_cooldown: Duration::from_secs(60),
            quotas,
            aliases: BTreeMap::new(),
        },
        Arc::new(clock.clone()),
    );

    // Turn 1 hits A and records 90 tokens immediately from first_event.
    let rx1 = pool.complete(make_req("m", None, "first")).await.unwrap();
    let evs1 = drain_events(rx1).await;
    assert!(
        evs1.iter()
            .any(|e| matches!(e, Ok(CanonicalEvent::TextDelta(t)) if t == "a-tok"))
    );
    assert_eq!(a.call_count(), 1);
    assert_eq!(b.call_count(), 0);

    // At 5h - 1s, single-event bucket is still retained -> A is still shed, request spills to B.
    clock.advance(Duration::from_secs(WINDOW_5H_SECS - 1));
    let rx2 = pool.complete(make_req("m", None, "second")).await.unwrap();
    let evs2 = drain_events(rx2).await;
    assert!(
        evs2.iter()
            .any(|e| matches!(e, Ok(CanonicalEvent::TextDelta(t)) if t == "b-spill"))
    );
    assert_eq!(a.call_count(), 1);
    assert_eq!(b.call_count(), 1);

    // At 5h exact, bucket evicts deterministically -> A is eligible again!
    clock.advance(Duration::from_secs(1));
    let rx3 = pool.complete(make_req("m", None, "third")).await.unwrap();
    let evs3 = drain_events(rx3).await;
    assert!(
        evs3.iter()
            .any(|e| matches!(e, Ok(CanonicalEvent::TextDelta(t)) if t == "a-recovered"))
    );
    assert_eq!(a.call_count(), 2);

    // Also verify 7d request window sheds at 9/10 and evicts at 7d exact.
    let clock7 = ManualClock::new();
    let p7_a = Arc::new(MockBackend::new(vec![]));
    let p7_b = Arc::new(MockBackend::new(vec![MockBackend::ok_text("b-7d")]));
    let pool7 = PooledBackend::with_clock(
        vec![
            PoolMember {
                id: BackendId::Claude,
                backend: Arc::clone(&p7_a),
            },
            PoolMember {
                id: BackendId::Copilot,
                backend: Arc::clone(&p7_b),
            },
        ],
        PoolConfig {
            quotas: BTreeMap::from([(
                BackendId::Claude,
                BackendQuotaConfig {
                    window_5h: None,
                    window_7d: Some(QuotaWindowConfig {
                        limit_requests: 10,
                        limit_tokens: 0,
                    }),
                },
            )]),
            ..PoolConfig::default()
        },
        Arc::new(clock7.clone()),
    );

    for i in 0..9 {
        let rx = pool7
            .complete(make_req("m", None, &format!("u{i}")))
            .await
            .unwrap();
        let _ = drain_events(rx).await;
    }
    assert_eq!(p7_a.call_count(), 9);
    assert_eq!(p7_b.call_count(), 0);

    // 10th request at 7d - 1s spills to B because 9/10 == 90%.
    clock7.advance(Duration::from_secs(WINDOW_7D_SECS - 1));
    let rx_spill = pool7.complete(make_req("m", None, "u9")).await.unwrap();
    let _ = drain_events(rx_spill).await;
    assert_eq!(p7_b.call_count(), 1);

    // At 7d exact, window evicts and A serves again.
    clock7.advance(Duration::from_secs(1));
    let rx_back = pool7.complete(make_req("m", None, "u10")).await.unwrap();
    let _ = drain_events(rx_back).await;
    assert_eq!(p7_a.call_count(), 10);
}

#[tokio::test]
async fn sticky_affinity_pins_turns_unpins_on_ttl_or_cooldown_and_bounds_capacity() {
    let clock = ManualClock::new();
    let a = Arc::new(MockBackend::new(vec![
        Err(BackendError::UpstreamStatus {
            status: 429,
            body: "limit".to_owned(),
        }),
        MockBackend::ok_text("a-after-ttl"),
    ]));
    let b = Arc::new(MockBackend::new(vec![
        MockBackend::ok_text("b-turn1"),
        MockBackend::ok_text("b-turn2"),
    ]));

    let pool = PooledBackend::with_clock(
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
        PoolConfig {
            sticky_ttl: Duration::from_secs(3600),
            default_cooldown: Duration::from_secs(60),
            quotas: BTreeMap::new(),
            aliases: BTreeMap::new(),
        },
        Arc::new(clock.clone()),
    );

    // Turn 1: A hits 429, fails over to B, pinning conversation to B.
    let mut conv = make_req("m", Some("sys"), "hello");
    let _ = drain_events(pool.complete(conv.clone()).await.unwrap()).await;
    assert_eq!(a.call_count(), 1);
    assert_eq!(b.call_count(), 1);

    // After A's 60s cooldown expires, turn 2 STILL stays sticky on B within 1h TTL.
    clock.advance(Duration::from_secs(61));
    conv.messages
        .push(CanonicalMessage::text(CanonicalRole::Assistant, "hi"));
    conv.messages
        .push(CanonicalMessage::text(CanonicalRole::User, "follow-up"));
    let _ = drain_events(pool.complete(conv.clone()).await.unwrap()).await;
    assert_eq!(a.call_count(), 1);
    assert_eq!(b.call_count(), 2);

    // After sticky TTL expires, turn 3 falls back to fill-first primary A.
    clock.advance(Duration::from_secs(3600));
    let _ = drain_events(pool.complete(conv).await.unwrap()).await;
    assert_eq!(a.call_count(), 2);

    // Empty-message requests remain non-sticky, and > MAX_STICKY_ENTRIES never panics or leaks.
    let cap_a = Arc::new(MockBackend::new(vec![]));
    let cap_pool = PooledBackend::with_clock(
        vec![PoolMember {
            id: BackendId::Claude,
            backend: Arc::clone(&cap_a),
        }],
        PoolConfig::default(),
        Arc::new(clock),
    );
    let empty_req = CanonicalRequest {
        model: "m".to_owned(),
        system: None,
        messages: Vec::new(),
        stream: false,
        max_tokens: None,
        tools: Vec::new(),
        tool_choice: ToolChoice::Auto,
        output_format: OutputFormat::Text,
    };
    let _ = drain_events(cap_pool.complete(empty_req).await.unwrap()).await;
    for i in 0..(MAX_STICKY_ENTRIES + 25) {
        let _ = drain_events(
            cap_pool
                .complete(make_req("m", None, &format!("conv-{i}")))
                .await
                .unwrap(),
        )
        .await;
    }
    assert_eq!(cap_a.call_count(), MAX_STICKY_ENTRIES + 26);
}

#[tokio::test]
async fn must_not_1_no_concurrent_speculative_requests_when_primary_succeeds() {
    let a = Arc::new(MockBackend::new(vec![MockBackend::ok_text_usage(
        "primary-ok",
        10,
        5,
    )]));
    let b = Arc::new(MockBackend::new(vec![MockBackend::ok_text(
        "should-not-run",
    )]));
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

    let events = drain_events(pool.complete(make_req("m", None, "once")).await.unwrap()).await;
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Ok(CanonicalEvent::TextDelta(t)) if t == "primary-ok"))
    );
    assert_eq!(a.call_count(), 1);
    assert_eq!(b.call_count(), 0);
}

#[tokio::test]
async fn must_not_2_no_mid_stream_failover_after_first_text_delta() {
    let a = Arc::new(MockBackend::new(vec![Ok(vec![
        Ok(CanonicalEvent::TextDelta("partial".to_owned())),
        Err(BackendError::UpstreamStatus {
            status: 429,
            body: "mid-stream rate limit".to_owned(),
        }),
    ])]));
    let b = Arc::new(MockBackend::new(vec![MockBackend::ok_text("never-called")]));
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

    let events = drain_events(pool.complete(make_req("m", None, "stream")).await.unwrap()).await;
    assert_eq!(events.len(), 2);
    assert!(matches!(&events[0], Ok(CanonicalEvent::TextDelta(t)) if t == "partial"));
    assert!(matches!(
        &events[1],
        Err(BackendError::UpstreamStatus { status: 429, .. })
    ));
    assert_eq!(a.call_count(), 1);
    assert_eq!(b.call_count(), 0);

    // Subsequent turn avoids A because mid-stream 429 recorded a cooldown for future turns.
    let events2 = drain_events(pool.complete(make_req("m", None, "next")).await.unwrap()).await;
    assert!(
        events2
            .iter()
            .any(|e| matches!(e, Ok(CanonicalEvent::TextDelta(t)) if t == "never-called"))
    );
    assert_eq!(a.call_count(), 1);
    assert_eq!(b.call_count(), 1);
}

#[tokio::test]
async fn router_returns_200_on_pre_stream_failover_and_429_with_retry_after_when_exhausted() {
    let clock = ManualClock::new();
    let a = Arc::new(MockBackend::new(vec![Err(BackendError::UpstreamStatus {
        status: 429,
        body: "primary limited".to_owned(),
    })]));
    let b = Arc::new(MockBackend::new(vec![
        MockBackend::ok_text("recovered-via-b"),
        Err(BackendError::UpstreamStatus {
            status: 429,
            body: "secondary limited".to_owned(),
        }),
    ]));

    let pool = Arc::new(PooledBackend::with_clock(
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
        PoolConfig {
            default_cooldown: Duration::from_secs(45),
            ..PoolConfig::default()
        },
        Arc::new(clock),
    ));

    let router = build_router(Arc::clone(&pool), BackendId::Claude);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });

    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    // Pre-stream failover succeeds with HTTP 200 OK.
    let ok_resp = client
        .post(format!("http://{addr}/v1/chat/completions"))
        .json(&json!({
            "model": "gpt-4o",
            "stream": false,
            "messages": [{ "role": "user", "content": "hi" }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(ok_resp.status(), reqwest::StatusCode::OK);
    let ok_json: Value = ok_resp.json().await.unwrap();
    assert_eq!(
        ok_json["choices"][0]["message"]["content"],
        "recovered-via-b"
    );

    // Exhaust secondary too -> OpenAI returns 429 + Retry-After + OpenAI error JSON.
    let oai_429 = client
        .post(format!("http://{addr}/v1/chat/completions"))
        .json(&json!({
            "model": "gpt-4o",
            "stream": false,
            "messages": [{ "role": "user", "content": "hi again" }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(oai_429.status(), reqwest::StatusCode::TOO_MANY_REQUESTS);
    let retry_oai: u64 = oai_429
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .expect("Retry-After header on OpenAI 429")
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!(retry_oai >= 1);
    let oai_err: Value = oai_429.json().await.unwrap();
    assert_eq!(oai_err["error"]["type"], "rate_limit_error");

    // Anthropic route also returns 429 + Retry-After + Anthropic error JSON.
    let ant_429 = client
        .post(format!("http://{addr}/v1/messages"))
        .json(&json!({
            "model": "claude-sonnet-4-5",
            "max_tokens": 64,
            "messages": [{ "role": "user", "content": "hi anthropic" }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(ant_429.status(), reqwest::StatusCode::TOO_MANY_REQUESTS);
    let retry_ant: u64 = ant_429
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .expect("Retry-After header on Anthropic 429")
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!(retry_ant >= 1);
    let ant_err: Value = ant_429.json().await.unwrap();
    assert_eq!(ant_err["type"], "error");
    assert_eq!(ant_err["error"]["type"], "rate_limit_error");

    server.abort();

    // Verify all-shed quota exhaustion also returns HTTP 429 + Retry-After, and alias rewrites model.
    let q_clock = ManualClock::new();
    let q_only = Arc::new(MockBackend::new(vec![MockBackend::ok_text("used-quota")]));
    let q_pool = Arc::new(PooledBackend::with_clock(
        vec![PoolMember {
            id: BackendId::Claude,
            backend: Arc::clone(&q_only),
        }],
        PoolConfig {
            quotas: BTreeMap::from([(
                BackendId::Claude,
                BackendQuotaConfig {
                    window_5h: Some(QuotaWindowConfig {
                        limit_requests: 1,
                        limit_tokens: 0,
                    }),
                    window_7d: None,
                },
            )]),
            aliases: BTreeMap::from([(
                "fast-alias".to_owned(),
                ModelAliasTarget {
                    backend: BackendId::Claude,
                    model: "claude-sonnet-4-5".to_owned(),
                },
            )]),
            ..PoolConfig::default()
        },
        Arc::new(q_clock),
    ));
    let q_router = build_router(Arc::clone(&q_pool), BackendId::Claude);
    let q_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let q_addr = q_listener.local_addr().unwrap();
    let q_server = tokio::spawn(async move {
        axum::serve(q_listener, q_router).await.unwrap();
    });

    let q_ok = client
        .post(format!("http://{q_addr}/v1/chat/completions"))
        .json(&json!({
            "model": "fast-alias",
            "stream": false,
            "messages": [{ "role": "user", "content": "one" }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(q_ok.status(), reqwest::StatusCode::OK);
    assert_eq!(q_only.seen_models(), vec!["claude-sonnet-4-5".to_owned()]);

    let q_429 = client
        .post(format!("http://{q_addr}/v1/chat/completions"))
        .json(&json!({
            "model": "fast-alias",
            "stream": false,
            "messages": [{ "role": "user", "content": "two" }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(q_429.status(), reqwest::StatusCode::TOO_MANY_REQUESTS);
    let q_retry: u64 = q_429
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .expect("Retry-After header on quota-shed 429")
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!((1..=WINDOW_5H_SECS).contains(&q_retry));
    q_server.abort();
}

#[tokio::test]
async fn models_endpoint_reflects_configured_aliases_without_duplicates_or_wildcards() {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    // 1. Empty aliases preserve baseline defaults.
    let plain_backend = Arc::new(MockBackend::new(vec![]));
    let plain_router = build_router(plain_backend, BackendId::Claude);
    let plain_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let plain_addr = plain_listener.local_addr().unwrap();
    let plain_server = tokio::spawn(async move {
        axum::serve(plain_listener, plain_router).await.unwrap();
    });

    let plain_body: serde_json::Value = client
        .get(format!("http://{plain_addr}/v1/models"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let plain_entries: Vec<(&str, &str)> = plain_body["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| (m["id"].as_str().unwrap(), m["owned_by"].as_str().unwrap()))
        .collect();
    assert_eq!(
        plain_entries,
        vec![
            ("subrun-default", "subrun"),
            ("gpt-4o", "subrun"),
            ("claude-sonnet-4-5", "subrun"),
        ]
    );
    plain_server.abort();

    // 2. PooledBackend with exact and wildcard aliases advertises dynamic models cleanly.
    let mut aliases = BTreeMap::new();
    aliases.insert(
        "gpt-4o".to_owned(),
        ModelAliasTarget {
            backend: BackendId::Copilot,
            model: "gpt-4o".to_owned(),
        },
    );
    aliases.insert(
        "fast".to_owned(),
        ModelAliasTarget {
            backend: BackendId::Agy,
            model: "gemini-2.5-flash".to_owned(),
        },
    );
    aliases.insert(
        "claude-sonnet-*".to_owned(),
        ModelAliasTarget {
            backend: BackendId::Claude,
            model: "claude-sonnet-4-5".to_owned(),
        },
    );
    aliases.insert(
        "o3-*".to_owned(),
        ModelAliasTarget {
            backend: BackendId::Copilot,
            model: "o3-mini".to_owned(),
        },
    );

    let member = Arc::new(MockBackend::new(vec![]));
    let pool = Arc::new(PooledBackend::new(
        vec![
            PoolMember {
                id: BackendId::Claude,
                backend: Arc::clone(&member),
            },
            PoolMember {
                id: BackendId::Copilot,
                backend: Arc::clone(&member),
            },
            PoolMember {
                id: BackendId::Agy,
                backend: Arc::clone(&member),
            },
        ],
        PoolConfig {
            aliases,
            ..PoolConfig::default()
        },
    ));
    let router = build_router(pool, BackendId::Claude);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });

    for path in ["/v1/models", "/openai/v1/models"] {
        let body: serde_json::Value = client
            .get(format!("http://{addr}{path}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(body["object"], "list");
        let entries: Vec<(&str, &str)> = body["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| (m["id"].as_str().unwrap(), m["owned_by"].as_str().unwrap()))
            .collect();
        assert_eq!(
            entries,
            vec![
                ("subrun-default", "subrun"),
                ("gpt-4o", "copilot"),
                ("claude-sonnet-4-5", "claude"),
                ("fast", "agy"),
                ("o3-mini", "copilot"),
            ],
            "unexpected /v1/models payload on {path}"
        );
        assert!(
            entries.iter().all(|(id, _)| !id.contains('*')),
            "wildcard pattern must not appear as a literal model id"
        );
    }
    server.abort();
}

#[test]
fn config_example_json_loads_and_validates_cleanly() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("config.example.json");
    let cfg = subrun::config::load_config(Some(&path))
        .expect("config.example.json must parse and validate cleanly")
        .expect("config.example.json must exist");
    assert!(cfg.pool.contains(&BackendId::CodexAcp));
    assert!(cfg.pool.contains(&BackendId::Gemini));
    assert!(cfg.local_preroute.is_some());
}
