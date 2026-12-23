//! Channel routing and fanout seam ([`Broker`]) plus the default lock-striped
//! [`InMemoryBroker`].
//!
//! All HTTP/SSE handlers talk exclusively to [`Broker`], so horizontal multi-replica fanout
//! (Redis/Valkey or NATS) can drop in without altering webhook validation, auth, or wire formats.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use bytes::Bytes;
use chrono::{DateTime, Utc};
use hallway_relay_protocol::ChannelId;
use subtle::ConstantTimeEq;
use tokio::sync::broadcast;

use crate::metrics::Metrics;

const SHARDS: usize = 64;

/// SSE event type carried in a channel's replay ring and live broadcast stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventKind {
    Notification,
    Poke,
}

impl EventKind {
    pub const fn sse_name(self) -> &'static str {
        match self {
            Self::Notification => "notification",
            Self::Poke => "poke",
        }
    }
}

/// Item broadcast from webhook ingest to connected SSE subscribers.
///
/// Event payloads stay exclusively inside each channel's byte-bounded [`RingState`] rather than
/// being duplicated in the `broadcast` ring buffer, keeping per-channel memory bounded by
/// `ring_max_bytes`.
#[derive(Clone, Debug)]
pub enum BrokerEvent {
    Notify { id: u64 },
    Resync { reason: String },
    Reconnect { reason: String },
}

/// Replay catch-up snapshot returned synchronously when an SSE client attaches.
#[derive(Debug)]
pub struct Subscription {
    pub replay: ReplayPlan,
    pub high_water: u64,
    pub receiver: broadcast::Receiver<BrokerEvent>,
    pub guard: StreamGuard,
}

#[derive(Debug)]
pub enum ReplayPlan {
    Events(Vec<(u64, EventKind, Bytes)>),
    Resync { reason: &'static str },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrokerError {
    CapacityReached,
    QuotaExceeded,
    NotFound,
    Unauthorized,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PublishOutcome {
    Delivered { id: u64, subscribers: usize },
    NotFound,
    RateLimited { retry_after_secs: u64 },
}

/// Pluggable routing & fanout backend.
pub trait Broker: Send + Sync {
    fn register(
        &self,
        id: ChannelId,
        owner_hash: Option<[u8; 32]>,
        user_id: Option<String>,
        stream_token_hash: [u8; 32],
        expires_at: DateTime<Utc>,
    ) -> Result<(), BrokerError>;
    fn authorize(&self, id: ChannelId, stream_token_hash: &[u8; 32]) -> Result<(), BrokerError>;
    fn channel_user(&self, id: ChannelId, stream_token_hash: &[u8; 32]) -> Result<Option<String>, BrokerError>;
    fn renew(&self, id: ChannelId, stream_token_hash: &[u8; 32], new_expiry: DateTime<Utc>) -> Result<(), BrokerError>;
    fn remove(&self, id: ChannelId, stream_token_hash: &[u8; 32]) -> Result<(), BrokerError>;
    fn set_watched(&self, id: ChannelId, stream_token_hash: &[u8; 32], conversations: Vec<String>) -> Result<usize, BrokerError>;
    fn subscribe(&self, id: ChannelId, stream_token_hash: &[u8; 32], last_event_id: Option<u64>) -> Result<Subscription, BrokerError>;
    fn publish(&self, id: ChannelId, payload: Bytes) -> PublishOutcome;
    fn publish_poke(&self, conversation: &str, payload: Bytes) -> (usize, HashSet<ChannelId>);
    fn has_verified_users(&self) -> bool;
    fn channels_for_users(&self, user_ids: &HashSet<String>, exclude: &HashSet<ChannelId>) -> Vec<ChannelId>;
    fn publish_poke_to_channels(&self, channels: &[ChannelId], payload: Bytes) -> usize;
    fn sweep(&self, now: DateTime<Utc>, idle_evict: Duration) -> usize;
    fn broadcast_resync(&self, reason: &str);
    fn broadcast_reconnect(&self, reason: &str);
}

/// Configuration for [`InMemoryBroker`].
#[derive(Clone, Copy, Debug)]
pub struct InMemoryBrokerConfig {
    pub max_channels: usize,
    pub max_channels_per_token: usize,
    pub max_watched_per_channel: usize,
    pub ring_capacity: usize,
    pub ring_max_bytes: usize,
    pub hook_rate_per_min: u32,
    pub hook_burst: u32,
}

/// 64-shard in-memory broker with bounded per-channel replay rings and token-bucket rate limits.
pub struct InMemoryBroker {
    shards: Vec<RwLock<HashMap<ChannelId, Arc<ChannelSlot>>>>,
    watchers: RwLock<HashMap<String, HashSet<ChannelId>>>,
    by_user: RwLock<HashMap<String, HashSet<ChannelId>>>,
    owner_counts: Mutex<HashMap<[u8; 32], usize>>,
    total_channels: AtomicUsize,
    cfg: InMemoryBrokerConfig,
    metrics: Arc<Metrics>,
}

struct ChannelSlot {
    owner_hash: Option<[u8; 32]>,
    user_id: Option<String>,
    stream_token_hash: [u8; 32],
    expires_at: RwLock<DateTime<Utc>>,
    ring: Mutex<RingState>,
    watched: Mutex<HashSet<String>>,
    tx: broadcast::Sender<BrokerEvent>,
    rate: Mutex<TokenBucket>,
    metrics: Arc<Metrics>,
}

struct RingState {
    next_id: u64,
    oldest_evicted: bool,
    events: VecDeque<(u64, EventKind, Bytes)>,
    total_bytes: usize,
    subscribers: usize,
    last_detached: Option<DateTime<Utc>>,
}

struct TokenBucket {
    tokens: f64,
    capacity: f64,
    refill_per_sec: f64,
    last: DateTime<Utc>,
}

impl TokenBucket {
    fn new(rate_per_min: u32, burst: u32) -> Self {
        let cap = f64::from(burst.max(1));
        Self { tokens: cap, capacity: cap, refill_per_sec: f64::from(rate_per_min.max(1)) / 60.0, last: Utc::now() }
    }

    fn allow(&mut self) -> Result<(), u64> {
        let now = Utc::now();
        let elapsed_ms = (now - self.last).num_milliseconds().max(0);
        let elapsed = (elapsed_ms as f64) / 1000.0;
        self.last = now;
        self.tokens = (self.tokens + elapsed * self.refill_per_sec).min(self.capacity);
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            Ok(())
        } else {
            let needed = (1.0 - self.tokens) / self.refill_per_sec;
            Err(needed.ceil().max(1.0) as u64)
        }
    }
}

/// Decrements active subscriber count and records detach time when an SSE connection closes.
pub struct StreamGuard {
    slot: Arc<ChannelSlot>,
}

impl StreamGuard {
    /// Read any events newer than `last_id` from this channel's byte-bounded ring, returning
    /// `(plan, latest_assigned_id)`.
    pub fn read_since(&self, last_id: u64) -> (ReplayPlan, u64) {
        let Ok(ring) = self.slot.ring.lock() else {
            return (ReplayPlan::Events(Vec::new()), last_id);
        };
        let latest = ring.next_id.saturating_sub(1);
        (compute_replay(&ring, Some(last_id)), latest)
    }
}

impl std::fmt::Debug for StreamGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("StreamGuard")
    }
}

impl Drop for StreamGuard {
    fn drop(&mut self) {
        if let Ok(mut ring) = self.slot.ring.lock() {
            ring.subscribers = ring.subscribers.saturating_sub(1);
            if ring.subscribers == 0 {
                ring.last_detached = Some(Utc::now());
            }
        }
        self.slot.metrics.active_streams.fetch_sub(1, Ordering::Relaxed);
    }
}

impl InMemoryBroker {
    pub fn new(cfg: InMemoryBrokerConfig, metrics: Arc<Metrics>) -> Self {
        let shards = (0..SHARDS).map(|_| RwLock::new(HashMap::new())).collect();
        Self {
            shards,
            watchers: RwLock::new(HashMap::new()),
            by_user: RwLock::new(HashMap::new()),
            owner_counts: Mutex::new(HashMap::new()),
            total_channels: AtomicUsize::new(0),
            cfg,
            metrics,
        }
    }

    fn attach_user(&self, id: ChannelId, user_id: Option<&str>) {
        let Some(uid) = user_id else { return };
        if let Ok(mut idx) = self.by_user.write() {
            idx.entry(uid.to_ascii_lowercase()).or_default().insert(id);
        }
    }

    fn detach_user(&self, id: ChannelId, user_id: Option<&str>) {
        let Some(uid) = user_id else { return };
        if let Ok(mut idx) = self.by_user.write()
            && let Some(set) = idx.get_mut(&uid.to_ascii_lowercase())
        {
            set.remove(&id);
            if set.is_empty() {
                idx.remove(&uid.to_ascii_lowercase());
            }
        }
    }

    fn release_owner(&self, owner: Option<[u8; 32]>) {
        let Some(owner) = owner else { return };
        if let Ok(mut counts) = self.owner_counts.lock()
            && let Some(c) = counts.get_mut(&owner)
        {
            *c = c.saturating_sub(1);
            if *c == 0 {
                counts.remove(&owner);
            }
        }
    }

    fn shard(&self, id: &ChannelId) -> &RwLock<HashMap<ChannelId, Arc<ChannelSlot>>> {
        &self.shards[id.shard(SHARDS)]
    }

    fn get_authorized(&self, id: &ChannelId, token_hash: &[u8; 32]) -> Result<Arc<ChannelSlot>, BrokerError> {
        let guard = self.shard(id).read().map_err(|_| BrokerError::NotFound)?;
        let slot = guard.get(id).cloned().ok_or(BrokerError::NotFound)?;
        if !bool::from(slot.stream_token_hash.ct_eq(token_hash)) {
            return Err(BrokerError::Unauthorized);
        }
        Ok(slot)
    }

    fn detach_watched(&self, id: ChannelId, slot: &ChannelSlot) {
        let old: Vec<String> = slot.watched.lock().map(|mut w| w.drain().collect()).unwrap_or_default();
        if old.is_empty() {
            return;
        }
        if let Ok(mut idx) = self.watchers.write() {
            for conv in old {
                if let Some(set) = idx.get_mut(&conv) {
                    set.remove(&id);
                    if set.is_empty() {
                        idx.remove(&conv);
                    }
                }
            }
        }
    }

    fn deliver_to_slot(&self, slot: &ChannelSlot, kind: EventKind, payload: Bytes) -> Option<(u64, usize)> {
        let event_id = {
            let mut ring = slot.ring.lock().ok()?;
            let assigned = ring.next_id;
            ring.next_id = ring.next_id.saturating_add(1);
            let len = payload.len();
            ring.events.push_back((assigned, kind, payload.clone()));
            ring.total_bytes = ring.total_bytes.saturating_add(len);
            while ring.events.len() > self.cfg.ring_capacity || (ring.events.len() > 1 && ring.total_bytes > self.cfg.ring_max_bytes) {
                if let Some((_, _, dropped)) = ring.events.pop_front() {
                    ring.total_bytes = ring.total_bytes.saturating_sub(dropped.len());
                    ring.oldest_evicted = true;
                }
            }
            assigned
        };
        let subscribers = slot.tx.send(BrokerEvent::Notify { id: event_id }).unwrap_or(0);
        Some((event_id, subscribers))
    }
}

impl Broker for InMemoryBroker {
    fn register(
        &self,
        id: ChannelId,
        owner_hash: Option<[u8; 32]>,
        user_id: Option<String>,
        stream_token_hash: [u8; 32],
        expires_at: DateTime<Utc>,
    ) -> Result<(), BrokerError> {
        if let Some(owner) = owner_hash {
            let mut counts = self.owner_counts.lock().map_err(|_| BrokerError::CapacityReached)?;
            let count = counts.entry(owner).or_insert(0);
            if *count >= self.cfg.max_channels_per_token {
                return Err(BrokerError::QuotaExceeded);
            }
            *count += 1;
        }
        let prev = self.total_channels.fetch_add(1, Ordering::Relaxed);
        if prev >= self.cfg.max_channels {
            self.total_channels.fetch_sub(1, Ordering::Relaxed);
            self.release_owner(owner_hash);
            return Err(BrokerError::CapacityReached);
        }
        let (tx, _rx) = broadcast::channel(self.cfg.ring_capacity.clamp(16, 128));
        let user_for_index = user_id.clone();
        let slot = Arc::new(ChannelSlot {
            owner_hash,
            user_id,
            stream_token_hash,
            expires_at: RwLock::new(expires_at),
            ring: Mutex::new(RingState {
                next_id: 1,
                oldest_evicted: false,
                events: VecDeque::with_capacity(self.cfg.ring_capacity.min(64)),
                total_bytes: 0,
                subscribers: 0,
                last_detached: Some(Utc::now()),
            }),
            watched: Mutex::new(HashSet::new()),
            tx,
            rate: Mutex::new(TokenBucket::new(self.cfg.hook_rate_per_min, self.cfg.hook_burst)),
            metrics: Arc::clone(&self.metrics),
        });
        let inserted_new = match self.shard(&id).write() {
            Ok(mut map) => map.insert(id, slot).is_none(),
            Err(_) => {
                self.total_channels.fetch_sub(1, Ordering::Relaxed);
                self.release_owner(owner_hash);
                return Err(BrokerError::CapacityReached);
            }
        };
        if !inserted_new {
            self.total_channels.fetch_sub(1, Ordering::Relaxed);
            self.release_owner(owner_hash);
        } else {
            self.attach_user(id, user_for_index.as_deref());
            self.metrics.active_channels.fetch_add(1, Ordering::Relaxed);
            self.metrics.channels_created.fetch_add(1, Ordering::Relaxed);
        }
        Ok(())
    }

    fn authorize(&self, id: ChannelId, stream_token_hash: &[u8; 32]) -> Result<(), BrokerError> {
        self.get_authorized(&id, stream_token_hash).map(|_| ())
    }

    fn channel_user(&self, id: ChannelId, stream_token_hash: &[u8; 32]) -> Result<Option<String>, BrokerError> {
        self.get_authorized(&id, stream_token_hash).map(|slot| slot.user_id.clone())
    }

    fn renew(&self, id: ChannelId, stream_token_hash: &[u8; 32], new_expiry: DateTime<Utc>) -> Result<(), BrokerError> {
        let slot = self.get_authorized(&id, stream_token_hash)?;
        if let Ok(mut exp) = slot.expires_at.write() {
            *exp = new_expiry;
        }
        Ok(())
    }

    fn remove(&self, id: ChannelId, stream_token_hash: &[u8; 32]) -> Result<(), BrokerError> {
        let removed = {
            let mut guard = self.shard(&id).write().map_err(|_| BrokerError::NotFound)?;
            let Some(slot) = guard.get(&id) else {
                return Err(BrokerError::NotFound);
            };
            if !bool::from(slot.stream_token_hash.ct_eq(stream_token_hash)) {
                return Err(BrokerError::Unauthorized);
            }
            guard.remove(&id)
        };
        if let Some(slot) = removed {
            self.detach_watched(id, &slot);
            self.detach_user(id, slot.user_id.as_deref());
            self.release_owner(slot.owner_hash);
            let _ = slot.tx.send(BrokerEvent::Reconnect { reason: "channel_removed".to_string() });
            self.total_channels.fetch_sub(1, Ordering::Relaxed);
            self.metrics.active_channels.fetch_sub(1, Ordering::Relaxed);
        }
        Ok(())
    }

    fn set_watched(&self, id: ChannelId, stream_token_hash: &[u8; 32], conversations: Vec<String>) -> Result<usize, BrokerError> {
        let slot = self.get_authorized(&id, stream_token_hash)?;
        let mut next: HashSet<String> = HashSet::new();
        for c in conversations {
            let trimmed = c.trim();
            if !trimmed.is_empty() && trimmed.len() <= 256 {
                next.insert(trimmed.to_string());
                if next.len() >= self.cfg.max_watched_per_channel {
                    break;
                }
            }
        }
        let (added, removed): (Vec<String>, Vec<String>) = {
            let mut prev = slot.watched.lock().map_err(|_| BrokerError::NotFound)?;
            let added = next.difference(&prev).cloned().collect();
            let removed = prev.difference(&next).cloned().collect();
            *prev = next;
            (added, removed)
        };
        if (!added.is_empty() || !removed.is_empty())
            && let Ok(mut idx) = self.watchers.write()
        {
            for conv in removed {
                if let Some(set) = idx.get_mut(&conv) {
                    set.remove(&id);
                    if set.is_empty() {
                        idx.remove(&conv);
                    }
                }
            }
            for conv in added {
                idx.entry(conv).or_default().insert(id);
            }
        }
        let count = slot.watched.lock().map(|w| w.len()).unwrap_or(0);
        Ok(count)
    }

    fn subscribe(&self, id: ChannelId, stream_token_hash: &[u8; 32], last_event_id: Option<u64>) -> Result<Subscription, BrokerError> {
        let slot = self.get_authorized(&id, stream_token_hash)?;
        let receiver = slot.tx.subscribe();
        let (replay, high_water) = {
            let mut ring = slot.ring.lock().map_err(|_| BrokerError::NotFound)?;
            ring.subscribers = ring.subscribers.saturating_add(1);
            ring.last_detached = None;
            let latest = ring.next_id.saturating_sub(1);
            (compute_replay(&ring, last_event_id), latest)
        };
        self.metrics.active_streams.fetch_add(1, Ordering::Relaxed);
        Ok(Subscription { replay, high_water, receiver, guard: StreamGuard { slot } })
    }

    fn publish(&self, id: ChannelId, payload: Bytes) -> PublishOutcome {
        let slot = {
            let Ok(guard) = self.shard(&id).read() else {
                return PublishOutcome::NotFound;
            };
            let Some(slot) = guard.get(&id) else {
                return PublishOutcome::NotFound;
            };
            Arc::clone(slot)
        };

        if let Ok(mut bucket) = slot.rate.lock()
            && let Err(retry_after_secs) = bucket.allow()
        {
            return PublishOutcome::RateLimited { retry_after_secs };
        }

        match self.deliver_to_slot(&slot, EventKind::Notification, payload) {
            Some((id, subscribers)) => PublishOutcome::Delivered { id, subscribers },
            None => PublishOutcome::NotFound,
        }
    }

    fn publish_poke(&self, conversation: &str, payload: Bytes) -> (usize, HashSet<ChannelId>) {
        let channel_ids: Vec<ChannelId> = match self.watchers.read() {
            Ok(idx) => idx.get(conversation).map(|set| set.iter().copied().collect()).unwrap_or_default(),
            Err(_) => return (0, HashSet::new()),
        };
        let mut delivered = 0usize;
        let mut reached = HashSet::with_capacity(channel_ids.len());
        for cid in channel_ids {
            let slot = self.shard(&cid).read().ok().and_then(|g| g.get(&cid).cloned());
            if let Some(slot) = slot
                && self.deliver_to_slot(&slot, EventKind::Poke, payload.clone()).is_some()
            {
                delivered += 1;
                reached.insert(cid);
            }
        }
        if delivered > 0 {
            self.metrics.pokes_sent.fetch_add(delivered as u64, Ordering::Relaxed);
        }
        (delivered, reached)
    }

    fn has_verified_users(&self) -> bool {
        self.by_user.read().is_ok_and(|idx| !idx.is_empty())
    }

    fn channels_for_users(&self, user_ids: &HashSet<String>, exclude: &HashSet<ChannelId>) -> Vec<ChannelId> {
        let Ok(idx) = self.by_user.read() else { return Vec::new() };
        let mut out = Vec::new();
        for uid in user_ids {
            if let Some(channels) = idx.get(uid) {
                for &cid in channels {
                    if !exclude.contains(&cid) {
                        out.push(cid);
                    }
                }
            }
        }
        out
    }

    fn publish_poke_to_channels(&self, channels: &[ChannelId], payload: Bytes) -> usize {
        let mut delivered = 0usize;
        for &cid in channels {
            let slot = self.shard(&cid).read().ok().and_then(|g| g.get(&cid).cloned());
            if let Some(slot) = slot
                && self.deliver_to_slot(&slot, EventKind::Poke, payload.clone()).is_some()
            {
                delivered += 1;
            }
        }
        if delivered > 0 {
            self.metrics.pokes_sent.fetch_add(delivered as u64, Ordering::Relaxed);
        }
        delivered
    }

    fn sweep(&self, now: DateTime<Utc>, idle_evict: Duration) -> usize {
        let idle_limit = chrono::Duration::seconds(idle_evict.as_secs() as i64);
        let mut evicted: Vec<(ChannelId, Arc<ChannelSlot>)> = Vec::new();
        for shard in &self.shards {
            let Ok(mut map) = shard.write() else { continue };
            let dead: Vec<ChannelId> = map
                .iter()
                .filter_map(|(id, slot)| {
                    let expired = slot.expires_at.read().is_ok_and(|exp| *exp <= now);
                    let idle = slot.ring.lock().is_ok_and(|ring| ring.subscribers == 0 && ring.last_detached.is_some_and(|t| now - t >= idle_limit));
                    (expired || idle).then_some(*id)
                })
                .collect();
            for id in dead {
                if let Some(slot) = map.remove(&id) {
                    evicted.push((id, slot));
                }
            }
        }
        let removed = evicted.len();
        for (id, slot) in evicted {
            self.detach_watched(id, &slot);
            self.detach_user(id, slot.user_id.as_deref());
            self.release_owner(slot.owner_hash);
            // Tell any attached SSE stream to close so StreamGuard drops `Arc<ChannelSlot>`
            // instead of keeping a dead channel open with keepalives.
            let _ = slot.tx.send(BrokerEvent::Reconnect { reason: "channel_expired".to_string() });
        }
        if removed > 0 {
            self.total_channels.fetch_sub(removed, Ordering::Relaxed);
            self.metrics.active_channels.fetch_sub(removed as i64, Ordering::Relaxed);
            self.metrics.channels_evicted.fetch_add(removed as u64, Ordering::Relaxed);
        }
        removed
    }

    fn broadcast_resync(&self, reason: &str) {
        for shard in &self.shards {
            let Ok(map) = shard.read() else { continue };
            for slot in map.values() {
                let _ = slot.tx.send(BrokerEvent::Resync { reason: reason.to_string() });
            }
        }
    }

    fn broadcast_reconnect(&self, reason: &str) {
        for shard in &self.shards {
            let Ok(map) = shard.read() else { continue };
            for slot in map.values() {
                let _ = slot.tx.send(BrokerEvent::Reconnect { reason: reason.to_string() });
            }
        }
    }
}

fn compute_replay(ring: &RingState, last_event_id: Option<u64>) -> ReplayPlan {
    let Some(last) = last_event_id else {
        // Deliver any events buffered between channel registration and initial SSE attach so
        // nothing arriving during startup is silently dropped.
        if ring.oldest_evicted {
            return ReplayPlan::Resync { reason: "replay_gap" };
        }
        return ReplayPlan::Events(ring.events.iter().cloned().collect());
    };
    let latest_assigned = ring.next_id.saturating_sub(1);
    if last >= latest_assigned {
        return ReplayPlan::Events(Vec::new());
    }
    if let Some(&(first_kept, _, _)) = ring.events.front()
        && last.saturating_add(1) < first_kept
        && ring.oldest_evicted
    {
        return ReplayPlan::Resync { reason: "replay_gap" };
    }
    let missed: Vec<(u64, EventKind, Bytes)> = ring.events.iter().filter(|(id, _, _)| *id > last).cloned().collect();
    ReplayPlan::Events(missed)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use chrono::{Duration as ChronoDuration, Utc};
    use hallway_relay_protocol::ChannelId;

    use super::{Broker, BrokerEvent, InMemoryBroker, InMemoryBrokerConfig};
    use crate::metrics::Metrics;

    #[test]
    fn sweep_and_remove_signal_active_subscribers_to_reconnect() {
        let broker = InMemoryBroker::new(
            InMemoryBrokerConfig {
                max_channels: 16,
                max_channels_per_token: 4,
                ring_capacity: 8,
                ring_max_bytes: 64 * 1024,
                hook_rate_per_min: 60,
                hook_burst: 10,
                max_watched_per_channel: 32,
            },
            Arc::new(Metrics::default()),
        );
        let now = Utc::now();
        let tok = [0x11; 32];
        let id1 = ChannelId::from_bytes([1; 16]);
        broker.register(id1, Some([0xaa; 32]), None, tok, now + ChronoDuration::seconds(10)).unwrap();
        let mut sub1 = broker.subscribe(id1, &tok, None).unwrap();

        // Sweeping past expiry evicts the channel AND tells the live SSE subscriber to reconnect.
        let evicted = broker.sweep(now + ChronoDuration::seconds(20), Duration::from_secs(60));
        assert_eq!(evicted, 1);
        assert!(matches!(sub1.receiver.try_recv(), Ok(BrokerEvent::Reconnect { reason }) if reason == "channel_expired"));

        // Explicit removal also tells the live SSE subscriber to reconnect.
        let id2 = ChannelId::from_bytes([2; 16]);
        broker.register(id2, Some([0xaa; 32]), None, tok, now + ChronoDuration::hours(1)).unwrap();
        let mut sub2 = broker.subscribe(id2, &tok, None).unwrap();
        broker.remove(id2, &tok).unwrap();
        assert!(matches!(sub2.receiver.try_recv(), Ok(BrokerEvent::Reconnect { reason }) if reason == "channel_removed"));

        // Events published between channel registration and initial SSE attach (`last_event_id: None`)
        // are replayed instead of dropped.
        let id3 = ChannelId::from_bytes([3; 16]);
        broker.register(id3, Some([0xaa; 32]), Some("User-A".into()), tok, now + ChronoDuration::hours(1)).unwrap();
        let _ = broker.publish(id3, bytes::Bytes::from_static(b"{\"early\":true}"));
        let sub3 = broker.subscribe(id3, &tok, None).unwrap();
        assert!(matches!(sub3.replay, super::ReplayPlan::Events(ref evs) if evs.len() == 1 && evs[0].0 == 1));
    }
}
