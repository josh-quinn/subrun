use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;
use tokio::sync::mpsc;
use tracing::debug;

use crate::backend::Backend;
use crate::config::{
    BackendQuotaConfig, DEFAULT_COOLDOWN_SECS, DEFAULT_STICKY_TTL_SECS, ModelAliasTarget,
    QuotaWindowConfig, resolve_model_alias,
};
use crate::domain::{BackendError, BackendId, CanonicalEvent, CanonicalRequest, Usage};

const EVENT_CHANNEL_CAPACITY: usize = 64;

pub const WINDOW_5H_SECS: u64 = 18_000;
pub const WINDOW_5H_BUCKET_WIDTH_SECS: u64 = 60;
pub const WINDOW_7D_SECS: u64 = 604_800;
pub const WINDOW_7D_BUCKET_WIDTH_SECS: u64 = 3_600;
pub const TRANSIENT_FAILURE_COOLDOWN_SECS: u64 = 15;
pub const MAX_STICKY_ENTRIES: usize = 1_024;
pub const QUOTA_SHED_PERCENT: u128 = 90;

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

/// Returns `true` when `used / limit >= 90%` using exact `u128` arithmetic (`limit == 0` is unlimited).
pub fn is_quota_shed(used: u64, limit: u64) -> bool {
    if limit == 0 {
        return false;
    }
    u128::from(used) * 100 >= u128::from(limit) * QUOTA_SHED_PERCENT
}

/// Classifies upstream errors that warrant a full rate-limit cooldown rather than a short transient backoff.
pub fn classify_rate_limit(err: &BackendError, default_cooldown: Duration) -> Option<Duration> {
    match err {
        BackendError::RateLimited { retry_after_secs } => {
            return Some(Duration::from_secs((*retry_after_secs).max(1)));
        }
        BackendError::UpstreamStatus {
            status: 429 | 529, ..
        } => {
            return Some(default_cooldown);
        }
        BackendError::InvalidRequest(_) | BackendError::SpawnFailed { .. } => {
            return None;
        }
        _ => {}
    }

    let msg = err.to_string().to_ascii_lowercase();
    const PATTERNS: &[&str] = &[
        "http 429",
        "status 429",
        "status=429",
        "error 429",
        "rate_limit",
        "rate limit",
        "too many requests",
        "overloaded",
        "quota exceeded",
        "resource_exhausted",
    ];
    if PATTERNS.iter().any(|p| msg.contains(p)) {
        Some(default_cooldown)
    } else {
        None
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

#[derive(Debug, Clone, Copy)]
struct WindowBucket {
    bucket_start_secs: u64,
    last_ts_secs: u64,
    requests: u64,
    tokens: u64,
}

/// Fixed-width integer sliding window for rolling quota accounting.
///
/// Single-event buckets evict strictly when `last_ts_secs + window_secs <= now_secs`.
/// Multi-event buckets sharing a `bucket_width_secs` slot share `last_ts_secs`, giving a
/// conservative `<= bucket_width_secs - 1` retention bound (`<= 59s` on `5h` buckets,
/// `<= 3599s` on `7d` buckets) — safe against over-burning quotas, memory-bounded,
/// float-free, and deterministic with an injectable [`Clock`].
#[derive(Debug, Clone)]
struct SlidingWindow {
    window_secs: u64,
    bucket_width_secs: u64,
    buckets: VecDeque<WindowBucket>,
}

impl SlidingWindow {
    fn new(window_secs: u64, bucket_width_secs: u64) -> Self {
        Self {
            window_secs,
            bucket_width_secs,
            buckets: VecDeque::new(),
        }
    }

    fn evict(&mut self, now_secs: u64) {
        while let Some(front) = self.buckets.front() {
            if front.last_ts_secs.saturating_add(self.window_secs) <= now_secs {
                self.buckets.pop_front();
            } else {
                break;
            }
        }
    }

    fn bucket_mut(&mut self, now_secs: u64) -> &mut WindowBucket {
        let bucket_start_secs = (now_secs / self.bucket_width_secs) * self.bucket_width_secs;
        let matches_back = self
            .buckets
            .back()
            .is_some_and(|b| b.bucket_start_secs == bucket_start_secs);
        if !matches_back {
            self.buckets.push_back(WindowBucket {
                bucket_start_secs,
                last_ts_secs: now_secs,
                requests: 0,
                tokens: 0,
            });
        }
        let bucket = self.buckets.back_mut().expect("bucket just pushed");
        if now_secs > bucket.last_ts_secs {
            bucket.last_ts_secs = now_secs;
        }
        bucket
    }

    fn record_request(&mut self, now_secs: u64) {
        self.evict(now_secs);
        let bucket = self.bucket_mut(now_secs);
        bucket.requests = bucket.requests.saturating_add(1);
    }

    fn record_tokens(&mut self, now_secs: u64, tokens: u64) {
        if tokens == 0 {
            return;
        }
        self.evict(now_secs);
        let bucket = self.bucket_mut(now_secs);
        bucket.tokens = bucket.tokens.saturating_add(tokens);
    }

    fn totals(&mut self, now_secs: u64) -> (u64, u64) {
        self.evict(now_secs);
        let mut reqs = 0u64;
        let mut toks = 0u64;
        for b in &self.buckets {
            reqs = reqs.saturating_add(b.requests);
            toks = toks.saturating_add(b.tokens);
        }
        (reqs, toks)
    }

    fn is_shed(&mut self, now_secs: u64, limit: QuotaWindowConfig) -> bool {
        let (reqs, toks) = self.totals(now_secs);
        is_quota_shed(reqs, limit.limit_requests) || is_quota_shed(toks, limit.limit_tokens)
    }

    fn secs_until_below_shed(&mut self, now_secs: u64, limit: QuotaWindowConfig) -> Option<u64> {
        let (mut reqs, mut toks) = self.totals(now_secs);
        if !is_quota_shed(reqs, limit.limit_requests) && !is_quota_shed(toks, limit.limit_tokens) {
            return None;
        }
        for bucket in &self.buckets {
            reqs = reqs.saturating_sub(bucket.requests);
            toks = toks.saturating_sub(bucket.tokens);
            if !is_quota_shed(reqs, limit.limit_requests)
                && !is_quota_shed(toks, limit.limit_tokens)
            {
                let expiry = bucket.last_ts_secs.saturating_add(self.window_secs);
                return Some(expiry.saturating_sub(now_secs).max(1));
            }
        }
        Some(1)
    }
}

struct BackendWindows {
    window_5h: SlidingWindow,
    window_7d: SlidingWindow,
}

impl Default for BackendWindows {
    fn default() -> Self {
        Self {
            window_5h: SlidingWindow::new(WINDOW_5H_SECS, WINDOW_5H_BUCKET_WIDTH_SECS),
            window_7d: SlidingWindow::new(WINDOW_7D_SECS, WINDOW_7D_BUCKET_WIDTH_SECS),
        }
    }
}

impl BackendWindows {
    fn record_request(&mut self, now_secs: u64) {
        self.window_5h.record_request(now_secs);
        self.window_7d.record_request(now_secs);
    }

    fn record_tokens(&mut self, now_secs: u64, tokens: u64) {
        self.window_5h.record_tokens(now_secs, tokens);
        self.window_7d.record_tokens(now_secs, tokens);
    }

    fn is_shed(&mut self, now_secs: u64, cfg: &BackendQuotaConfig) -> bool {
        let shed_5h = cfg
            .window_5h
            .is_some_and(|lim| self.window_5h.is_shed(now_secs, lim));
        let shed_7d = cfg
            .window_7d
            .is_some_and(|lim| self.window_7d.is_shed(now_secs, lim));
        shed_5h || shed_7d
    }

    fn secs_until_below_shed(&mut self, now_secs: u64, cfg: &BackendQuotaConfig) -> Option<u64> {
        let wait_5h = cfg
            .window_5h
            .and_then(|lim| self.window_5h.secs_until_below_shed(now_secs, lim));
        let wait_7d = cfg
            .window_7d
            .and_then(|lim| self.window_7d.secs_until_below_shed(now_secs, lim));
        match (wait_5h, wait_7d) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct StickyEntry {
    backend_id: BackendId,
    expires_at: Instant,
    last_used: Instant,
}

/// Rolling usage and shed state for one quota window (`5h` or `7d`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct PoolWindowSnapshot {
    pub requests_used: u64,
    pub requests_limit: u64,
    pub tokens_used: u64,
    pub tokens_limit: u64,
    pub utilization_pct: u8,
    pub shed: bool,
}

/// Live health, quota, and operator-control state for a single pool member.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BackendPoolStatus {
    pub backend: BackendId,
    pub primary: bool,
    pub pinned: bool,
    pub drained: bool,
    pub cooldown_remaining_secs: u64,
    pub shed: bool,
    pub window_5h: PoolWindowSnapshot,
    pub window_7d: PoolWindowSnapshot,
}

/// Point-in-time snapshot of the subscription pool exposed to the localhost control plane.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PoolSnapshot {
    pub is_pool: bool,
    pub sticky_sessions: usize,
    pub pinned_backend: Option<BackendId>,
    pub members: Vec<BackendPoolStatus>,
}

fn utilization_pct(used: u64, limit: u64) -> u8 {
    if limit == 0 {
        return 0;
    }
    let pct = (u128::from(used) * 100) / u128::from(limit);
    pct.min(100) as u8
}

#[derive(Default)]
struct PoolState {
    cooldowns: BTreeMap<BackendId, Instant>,
    windows: BTreeMap<BackendId, BackendWindows>,
    sticky: BTreeMap<[u8; 32], StickyEntry>,
    pinned_backend: Option<BackendId>,
    drained: BTreeSet<BackendId>,
}

impl PoolState {
    fn evict_expired(&mut self, now: Instant) {
        self.cooldowns.retain(|_, until| *until > now);
        self.sticky.retain(|_, entry| entry.expires_at > now);
    }

    fn record_cooldown(&mut self, backend_id: BackendId, now: Instant, cooldown: Duration) {
        let until = now + cooldown;
        self.cooldowns
            .entry(backend_id)
            .and_modify(|existing| {
                if until > *existing {
                    *existing = until;
                }
            })
            .or_insert(until);
    }

    fn record_request(&mut self, backend_id: BackendId, now_secs: u64) {
        self.windows
            .entry(backend_id)
            .or_default()
            .record_request(now_secs);
    }

    fn record_usage(&mut self, backend_id: BackendId, now_secs: u64, usage: Usage) {
        let total = usage.input_tokens.saturating_add(usage.output_tokens);
        self.windows
            .entry(backend_id)
            .or_default()
            .record_tokens(now_secs, total);
    }

    fn set_sticky(
        &mut self,
        key: [u8; 32],
        backend_id: BackendId,
        now: Instant,
        sticky_ttl: Duration,
    ) {
        self.sticky.retain(|_, entry| entry.expires_at > now);
        if !self.sticky.contains_key(&key) && self.sticky.len() >= MAX_STICKY_ENTRIES {
            let oldest_key = self
                .sticky
                .iter()
                .min_by_key(|(_, entry)| (entry.last_used, entry.expires_at))
                .map(|(k, _)| *k);
            if let Some(evict_key) = oldest_key {
                self.sticky.remove(&evict_key);
            }
        }
        self.sticky.insert(
            key,
            StickyEntry {
                backend_id,
                expires_at: now + sticky_ttl,
                last_used: now,
            },
        );
    }

    fn is_backend_shed(
        &mut self,
        backend_id: BackendId,
        now_secs: u64,
        quotas: &BTreeMap<BackendId, BackendQuotaConfig>,
    ) -> bool {
        let Some(cfg) = quotas.get(&backend_id) else {
            return false;
        };
        self.windows
            .entry(backend_id)
            .or_default()
            .is_shed(now_secs, cfg)
    }

    fn retry_after_secs(
        &mut self,
        member_ids: &[BackendId],
        now: Instant,
        now_secs: u64,
        quotas: &BTreeMap<BackendId, BackendQuotaConfig>,
    ) -> u64 {
        let mut earliest: Option<u64> = None;
        for &id in member_ids {
            if self.drained.contains(&id) {
                continue;
            }
            let cool_wait = self
                .cooldowns
                .get(&id)
                .and_then(|until| until.checked_duration_since(now))
                .map(ceil_duration_secs);
            let quota_wait = quotas.get(&id).and_then(|cfg| {
                self.windows
                    .entry(id)
                    .or_default()
                    .secs_until_below_shed(now_secs, cfg)
            });
            let backend_wait = match (cool_wait, quota_wait) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (Some(a), None) => Some(a),
                (None, Some(b)) => Some(b),
                (None, None) => None,
            };
            if let Some(wait) = backend_wait {
                earliest = Some(earliest.map_or(wait, |cur| cur.min(wait)));
            }
        }
        earliest.unwrap_or(1).max(1)
    }
}

/// Sequential, session-sticky, quota-aware subscription pool implementing [`Backend`].
pub struct PooledBackend<B> {
    members: Vec<PoolMember<B>>,
    config: PoolConfig,
    clock: Arc<dyn Clock>,
    origin: Instant,
    state: Arc<Mutex<PoolState>>,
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
        assert!(
            !members.is_empty(),
            "PooledBackend requires at least one member"
        );
        let origin = clock.now();
        Self {
            members,
            config,
            clock,
            origin,
            state: Arc::new(Mutex::new(PoolState::default())),
        }
    }

    pub fn primary_backend_id(&self) -> BackendId {
        self.members[0].id
    }

    pub fn member_ids(&self) -> Vec<BackendId> {
        self.members.iter().map(|m| m.id).collect()
    }

    /// Returns a live snapshot of all pool members, rolling `5h`/`7d` windows, cooldowns, and pins.
    pub fn snapshot(&self) -> PoolSnapshot {
        let now = self.clock.now();
        let now_secs = self.elapsed_secs(now);
        let mut state = self.state.lock().expect("pool state lock poisoned");
        state.evict_expired(now);

        let pinned_backend = state.pinned_backend;
        let sticky_sessions = state.sticky.len();
        let mut members = Vec::with_capacity(self.members.len());

        for (idx, member) in self.members.iter().enumerate() {
            let id = member.id;
            let cooldown_remaining_secs = state
                .cooldowns
                .get(&id)
                .and_then(|until| until.checked_duration_since(now))
                .map(ceil_duration_secs)
                .unwrap_or(0);
            let drained = state.drained.contains(&id);
            let quota_cfg = self.config.quotas.get(&id).copied().unwrap_or_default();
            let win = state.windows.entry(id).or_default();

            let (req_5h, tok_5h) = win.window_5h.totals(now_secs);
            let lim_5h = quota_cfg.window_5h.unwrap_or_default();
            let shed_5h = quota_cfg.window_5h.is_some_and(|l| {
                is_quota_shed(req_5h, l.limit_requests) || is_quota_shed(tok_5h, l.limit_tokens)
            });
            let util_5h = utilization_pct(req_5h, lim_5h.limit_requests)
                .max(utilization_pct(tok_5h, lim_5h.limit_tokens));

            let (req_7d, tok_7d) = win.window_7d.totals(now_secs);
            let lim_7d = quota_cfg.window_7d.unwrap_or_default();
            let shed_7d = quota_cfg.window_7d.is_some_and(|l| {
                is_quota_shed(req_7d, l.limit_requests) || is_quota_shed(tok_7d, l.limit_tokens)
            });
            let util_7d = utilization_pct(req_7d, lim_7d.limit_requests)
                .max(utilization_pct(tok_7d, lim_7d.limit_tokens));

            members.push(BackendPoolStatus {
                backend: id,
                primary: idx == 0,
                pinned: pinned_backend == Some(id),
                drained,
                cooldown_remaining_secs,
                shed: shed_5h || shed_7d,
                window_5h: PoolWindowSnapshot {
                    requests_used: req_5h,
                    requests_limit: lim_5h.limit_requests,
                    tokens_used: tok_5h,
                    tokens_limit: lim_5h.limit_tokens,
                    utilization_pct: util_5h,
                    shed: shed_5h,
                },
                window_7d: PoolWindowSnapshot {
                    requests_used: req_7d,
                    requests_limit: lim_7d.limit_requests,
                    tokens_used: tok_7d,
                    tokens_limit: lim_7d.limit_tokens,
                    utilization_pct: util_7d,
                    shed: shed_7d,
                },
            });
        }

        PoolSnapshot {
            is_pool: true,
            sticky_sessions,
            pinned_backend,
            members,
        }
    }

    /// Pins (or clears pin on) a backend member for subsequent requests.
    pub fn set_pinned_backend(&self, backend: Option<BackendId>) -> Result<PoolSnapshot, String> {
        if let Some(id) = backend
            && !self.members.iter().any(|m| m.id == id)
        {
            return Err(format!("backend '{id}' is not in the active pool"));
        }
        {
            let mut state = self.state.lock().expect("pool state lock poisoned");
            state.pinned_backend = backend;
        }
        Ok(self.snapshot())
    }

    /// Marks a backend member drained (excluded from routing) or active again.
    pub fn set_backend_drained(
        &self,
        backend: BackendId,
        drained: bool,
    ) -> Result<PoolSnapshot, String> {
        if !self.members.iter().any(|m| m.id == backend) {
            return Err(format!("backend '{backend}' is not in the active pool"));
        }
        {
            let mut state = self.state.lock().expect("pool state lock poisoned");
            if drained {
                state.drained.insert(backend);
                if state.pinned_backend == Some(backend) {
                    state.pinned_backend = None;
                }
            } else {
                state.drained.remove(&backend);
            }
        }
        Ok(self.snapshot())
    }

    /// Clears any active rate-limit or transient cooldown on a pool member.
    pub fn clear_backend_cooldown(&self, backend: BackendId) -> Result<PoolSnapshot, String> {
        if !self.members.iter().any(|m| m.id == backend) {
            return Err(format!("backend '{backend}' is not in the active pool"));
        }
        {
            let mut state = self.state.lock().expect("pool state lock poisoned");
            state.cooldowns.remove(&backend);
        }
        Ok(self.snapshot())
    }

    fn elapsed_secs(&self, now: Instant) -> u64 {
        now.saturating_duration_since(self.origin).as_secs()
    }

    fn candidate_indices(
        &self,
        preferred: Option<BackendId>,
        sticky_key: Option<[u8; 32]>,
        now: Instant,
        now_secs: u64,
    ) -> Vec<usize> {
        let mut state = self.state.lock().expect("pool state lock poisoned");
        state.evict_expired(now);

        let pinned_backend = state.pinned_backend;
        let sticky_backend =
            sticky_key.and_then(|key| state.sticky.get(&key).map(|e| e.backend_id));
        let mut indices = Vec::with_capacity(self.members.len());

        for candidate_id in [pinned_backend, preferred, sticky_backend]
            .into_iter()
            .flatten()
        {
            if let Some(idx) = self.members.iter().position(|m| m.id == candidate_id)
                && !indices.contains(&idx)
                && !state.drained.contains(&candidate_id)
                && !state.cooldowns.contains_key(&candidate_id)
                && !state.is_backend_shed(candidate_id, now_secs, &self.config.quotas)
            {
                indices.push(idx);
            }
        }

        for (idx, member) in self.members.iter().enumerate() {
            if !indices.contains(&idx)
                && !state.drained.contains(&member.id)
                && !state.cooldowns.contains_key(&member.id)
                && !state.is_backend_shed(member.id, now_secs, &self.config.quotas)
            {
                indices.push(idx);
            }
        }
        indices
    }

    fn record_failure(&self, backend_id: BackendId, err: Option<&BackendError>) {
        let cooldown = match err {
            Some(e) => classify_rate_limit(e, self.config.default_cooldown)
                .unwrap_or_else(|| self.transient_cooldown()),
            None => self.transient_cooldown(),
        };
        let now = self.clock.now();
        let mut state = self.state.lock().expect("pool state lock poisoned");
        state.record_cooldown(backend_id, now, cooldown);
    }

    fn transient_cooldown(&self) -> Duration {
        Duration::from_secs(TRANSIENT_FAILURE_COOLDOWN_SECS).min(self.config.default_cooldown)
    }

    fn next_retry_after_secs(&self) -> u64 {
        let now = self.clock.now();
        let now_secs = self.elapsed_secs(now);
        let ids: Vec<BackendId> = self.members.iter().map(|m| m.id).collect();
        let mut state = self.state.lock().expect("pool state lock poisoned");
        state.evict_expired(now);
        state.retry_after_secs(&ids, now, now_secs, &self.config.quotas)
    }
}

impl<B: Backend + 'static> Backend for PooledBackend<B> {
    fn model_aliases(&self) -> Option<&BTreeMap<String, ModelAliasTarget>> {
        Some(&self.config.aliases)
    }

    fn pool_snapshot(&self) -> Option<PoolSnapshot> {
        Some(self.snapshot())
    }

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
        let sticky_key = sticky_key_for_request(&effective_req);

        let now = self.clock.now();
        let now_secs = self.elapsed_secs(now);
        let candidates = self.candidate_indices(preferred_backend, sticky_key, now, now_secs);
        if candidates.is_empty() {
            return Err(BackendError::RateLimited {
                retry_after_secs: self.next_retry_after_secs(),
            });
        }

        let mut saw_rate_limit = false;
        let mut last_non_rl_err: Option<BackendError> = None;

        for idx in candidates {
            let member = &self.members[idx];
            debug!(
                backend = %member.id,
                model = %effective_req.model,
                "pool attempting backend"
            );
            let mut rx = match member.backend.complete(effective_req.clone()).await {
                Ok(rx) => rx,
                Err(err) => {
                    debug!(
                        backend = %member.id,
                        error = %err,
                        "pool backend failed pre-stream; failing over"
                    );
                    if classify_rate_limit(&err, self.config.default_cooldown).is_some() {
                        saw_rate_limit = true;
                    } else {
                        last_non_rl_err = Some(err);
                        self.record_failure(member.id, last_non_rl_err.as_ref());
                        continue;
                    }
                    self.record_failure(member.id, Some(&err));
                    continue;
                }
            };

            match rx.recv().await {
                Some(Ok(first_event)) => {
                    // Commit permanently on the first Ok event: never fail over once a stream starts.
                    let commit_now = self.clock.now();
                    let commit_secs = self.elapsed_secs(commit_now);
                    {
                        let mut state = self.state.lock().expect("pool state lock poisoned");
                        state.record_request(member.id, commit_secs);
                        if let Some(key) = sticky_key {
                            state.set_sticky(key, member.id, commit_now, self.config.sticky_ttl);
                        }
                        if let CanonicalEvent::Usage(usage) = first_event {
                            state.record_usage(member.id, commit_secs, usage);
                        }
                    }

                    let (out_tx, out_rx) = mpsc::channel(EVENT_CHANNEL_CAPACITY);
                    let state = Arc::clone(&self.state);
                    let clock = Arc::clone(&self.clock);
                    let origin = self.origin;
                    let backend_id = member.id;
                    let default_cooldown = self.config.default_cooldown;

                    tokio::spawn(async move {
                        let mut sent_selected = false;
                        if matches!(first_event, CanonicalEvent::Done { .. }) {
                            if out_tx
                                .send(Ok(CanonicalEvent::BackendSelected(
                                    backend_id.as_str().to_owned(),
                                )))
                                .await
                                .is_err()
                            {
                                return;
                            }
                            sent_selected = true;
                        }
                        if out_tx.send(Ok(first_event)).await.is_err() {
                            return;
                        }
                        while let Some(item) = rx.recv().await {
                            match &item {
                                Ok(CanonicalEvent::Usage(usage)) => {
                                    let ev_secs =
                                        clock.now().saturating_duration_since(origin).as_secs();
                                    let mut guard = state.lock().expect("pool state lock poisoned");
                                    guard.record_usage(backend_id, ev_secs, *usage);
                                }
                                Ok(CanonicalEvent::Done { .. }) if !sent_selected => {
                                    if out_tx
                                        .send(Ok(CanonicalEvent::BackendSelected(
                                            backend_id.as_str().to_owned(),
                                        )))
                                        .await
                                        .is_err()
                                    {
                                        return;
                                    }
                                    sent_selected = true;
                                }
                                Err(err) => {
                                    if let Some(cooldown) =
                                        classify_rate_limit(err, default_cooldown)
                                    {
                                        let err_now = clock.now();
                                        let mut guard =
                                            state.lock().expect("pool state lock poisoned");
                                        guard.record_cooldown(backend_id, err_now, cooldown);
                                    }
                                    sent_selected = true;
                                }
                                _ => {}
                            }
                            if out_tx.send(item).await.is_err() {
                                return;
                            }
                        }
                        if !sent_selected {
                            let _ = out_tx
                                .send(Ok(CanonicalEvent::BackendSelected(
                                    backend_id.as_str().to_owned(),
                                )))
                                .await;
                        }
                    });
                    return Ok(out_rx);
                }
                Some(Err(err)) => {
                    debug!(
                        backend = %member.id,
                        error = %err,
                        "pool backend failed pre-stream; failing over"
                    );
                    if classify_rate_limit(&err, self.config.default_cooldown).is_some() {
                        saw_rate_limit = true;
                        self.record_failure(member.id, Some(&err));
                    } else {
                        self.record_failure(member.id, Some(&err));
                        last_non_rl_err = Some(err);
                    }
                }
                None => {
                    debug!(
                        backend = %member.id,
                        "pool backend closed stream before first event; failing over"
                    );
                    self.record_failure(member.id, None);
                    last_non_rl_err = Some(BackendError::ChannelClosed);
                }
            }
        }

        if !saw_rate_limit && let Some(err) = last_non_rl_err {
            return Err(err);
        }

        Err(BackendError::RateLimited {
            retry_after_secs: self.next_retry_after_secs(),
        })
    }
}

fn sticky_key_for_request(req: &CanonicalRequest) -> Option<[u8; 32]> {
    let first = req.messages.first()?;
    let mut buf = Vec::new();
    let push_bytes = |out: &mut Vec<u8>, bytes: &[u8]| {
        out.extend_from_slice(&(bytes.len() as u64).to_be_bytes());
        out.extend_from_slice(bytes);
        out.push(b'\0');
    };

    push_bytes(&mut buf, req.model.as_bytes());
    match req.system.as_deref() {
        Some(sys) => push_bytes(&mut buf, sys.as_bytes()),
        None => push_bytes(&mut buf, b""),
    }
    buf.extend_from_slice(&(req.tools.len() as u64).to_be_bytes());
    for tool in &req.tools {
        push_bytes(&mut buf, tool.name.as_bytes());
    }
    match &req.output_format {
        crate::domain::OutputFormat::Text => push_bytes(&mut buf, b"text"),
        crate::domain::OutputFormat::JsonObject => push_bytes(&mut buf, b"json_object"),
        crate::domain::OutputFormat::JsonSchema { name, .. } => {
            push_bytes(&mut buf, b"json_schema");
            push_bytes(&mut buf, name.as_bytes());
        }
    }
    push_bytes(&mut buf, first.role.label().as_bytes());
    push_bytes(&mut buf, first.content.as_bytes());
    buf.extend_from_slice(&(first.images.len() as u64).to_be_bytes());
    for img in &first.images {
        push_bytes(&mut buf, img.media_type.as_bytes());
        push_bytes(&mut buf, img.data_base64.as_bytes());
    }
    Some(crate::hash::sha256(&buf))
}

fn ceil_duration_secs(dur: Duration) -> u64 {
    dur.as_secs()
        .saturating_add(u64::from(dur.subsec_nanos() > 0))
        .max(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::AnyBackend;
    use crate::config::SubrunConfig;
    use crate::domain::{CanonicalMessage, CanonicalRole, OutputFormat, StopReason, ToolChoice};
    use std::sync::atomic::{AtomicUsize, Ordering};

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
        let a = Arc::new(ScriptedBackend::new(vec![Err(
            BackendError::UpstreamStatus {
                status: 429,
                body: "slow down".to_owned(),
            },
        )]));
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

        let mut rx = pool
            .complete(sample_req("claude-sonnet-4-5"))
            .await
            .unwrap();
        assert_eq!(
            rx.recv().await.unwrap().unwrap(),
            CanonicalEvent::TextDelta("from-b".to_owned())
        );
        assert_eq!(a.call_count(), 1);
        assert_eq!(b.call_count(), 1);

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

        let mut rx2 = pool2
            .complete(sample_req("claude-sonnet-4-5"))
            .await
            .unwrap();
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
