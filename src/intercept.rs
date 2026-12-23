use std::collections::VecDeque;
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc,
};

use anyhow::{anyhow, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio::sync::{oneshot, Mutex, RwLock};
use uuid::Uuid;

use crate::{
    model::{EditableRequest, EditableResponse},
    proxy::request_for_the_log,
};

pub(crate) const MAX_INTERCEPT_QUEUE_ENTRIES: usize = 512;

// ── Intercept Rules ──

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InterceptScope {
    #[default]
    Request,
    Response,
    Both,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InterceptRule {
    pub id: Uuid,
    pub enabled: bool,
    #[serde(default)]
    pub scope: InterceptScope,
    #[serde(default)]
    pub host_pattern: String,
    #[serde(default)]
    pub path_pattern: String,
    #[serde(default)]
    pub method_filter: Vec<String>,
}

impl InterceptRule {
    pub fn matches(&self, request: &EditableRequest) -> bool {
        if !self.enabled {
            return false;
        }

        // Scope's matcher, as everywhere else: this copy knew only `*.x` and
        // exact hosts, so a rule for `*` or `api-*.example.com` held nothing.
        if !self.host_pattern.is_empty()
            && !crate::scope::host_matches_pattern(&request.host, &self.host_pattern)
        {
            return false;
        }

        if !self.path_pattern.is_empty() && !request.path.contains(&self.path_pattern) {
            return false;
        }

        if !self.method_filter.is_empty() {
            let method_upper = request.method.to_ascii_uppercase();
            if !self
                .method_filter
                .iter()
                .any(|m| m.to_ascii_uppercase() == method_upper)
            {
                return false;
            }
        }

        true
    }
}

pub struct InterceptRuleStore {
    rules: RwLock<Vec<InterceptRule>>,
}

impl InterceptRuleStore {
    pub fn new() -> Self {
        Self {
            rules: RwLock::new(Vec::new()),
        }
    }

    pub fn from_rules(rules: Vec<InterceptRule>) -> Self {
        Self {
            rules: RwLock::new(rules),
        }
    }

    pub async fn list(&self) -> Vec<InterceptRule> {
        self.rules.read().await.clone()
    }

    pub async fn upsert(&self, rule: InterceptRule) {
        let mut rules = self.rules.write().await;
        if let Some(existing) = rules.iter_mut().find(|r| r.id == rule.id) {
            *existing = rule;
        } else {
            rules.push(rule);
        }
    }

    pub async fn delete(&self, id: Uuid) -> bool {
        let mut rules = self.rules.write().await;
        let len_before = rules.len();
        rules.retain(|r| r.id != id);
        rules.len() < len_before
    }

    pub async fn matches_any(&self, request: &EditableRequest) -> bool {
        self.holds(request, InterceptScope::Request).await
    }

    pub async fn matches_any_response(&self, request: &EditableRequest) -> bool {
        self.holds(request, InterceptScope::Response).await
    }

    /// With no rule on, Intercept holds both directions. That covers an empty
    /// list and one whose rules are all off: with the switch on and the queue
    /// empty, nothing on screen said what was missing.
    async fn holds(&self, request: &EditableRequest, side: InterceptScope) -> bool {
        let rules = self.rules.read().await;
        let mut on = rules.iter().filter(|rule| rule.enabled).peekable();
        on.peek().is_none()
            || on.any(|rule| {
                (rule.scope == side || rule.scope == InterceptScope::Both) && rule.matches(request)
            })
    }

    pub async fn snapshot(&self) -> Vec<InterceptRule> {
        self.rules.read().await.clone()
    }

    pub async fn replace_all(&self, rules: Vec<InterceptRule>) {
        *self.rules.write().await = rules;
    }
}

impl Default for InterceptRuleStore {
    fn default() -> Self {
        Self::new()
    }
}

// ── Intercept Queue ──

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InterceptRecord {
    pub id: Uuid,
    pub started_at: DateTime<Utc>,
    pub peer_addr: String,
    pub request: EditableRequest,
    pub is_websocket: bool,
}

impl InterceptRecord {
    /// As the event log names it.
    pub(crate) fn named(&self) -> String {
        let request = &self.request;
        request_for_the_log(&request.method, &request.host, &request.path)
    }

    pub fn summary(&self) -> InterceptSummary {
        InterceptSummary {
            id: self.id,
            started_at: self.started_at,
            peer_addr: self.peer_addr.clone(),
            scheme: self.request.scheme.clone(),
            host: self.request.host.clone(),
            method: self.request.method.clone(),
            path: self.request.path.clone(),
            is_websocket: self.is_websocket,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InterceptSummary {
    pub id: Uuid,
    pub started_at: DateTime<Utc>,
    pub peer_addr: String,
    pub scheme: String,
    pub host: String,
    pub method: String,
    pub path: String,
    pub is_websocket: bool,
}

#[derive(Clone, Debug)]
pub enum InterceptResolution {
    /// `edited` is what the operator actually did, reported by the client. The
    /// server cannot tell from the request alone: the editor renders the held
    /// request to text and parses it back, and that round trip can rewrite
    /// Content-Length or trim header whitespace on its own.
    Forward {
        request: EditableRequest,
        edited: bool,
        /// Whether the edit is the agent's: what one may hide in it is refused.
        by_agent: bool,
    },
    Drop(EditableRequest),
}

/// The held items a full queue let go, for the event log to say it once for
/// each time the queue is full, and not once an item.
#[derive(Default)]
pub(crate) struct LetGo {
    count: AtomicUsize,
    told: AtomicBool,
}

impl LetGo {
    /// `had_room` is whether the item that came last found the queue not full.
    fn add(&self, evicted: usize, had_room: bool) {
        if had_room {
            self.told.store(false, Ordering::Relaxed);
        }
        self.count.fetch_add(evicted, Ordering::Relaxed);
    }

    /// Whether the caller has to say it: the first one since there was room.
    pub(crate) fn untold(&self) -> bool {
        self.count.load(Ordering::Relaxed) > 0 && !self.told.swap(true, Ordering::Relaxed)
    }

    /// How many went since this was last taken.
    pub(crate) fn take(&self) -> usize {
        self.count.swap(0, Ordering::Relaxed)
    }
}

struct PendingIntercept {
    record: InterceptRecord,
    responder: oneshot::Sender<InterceptResolution>,
}

pub struct InterceptQueue {
    queue: Mutex<VecDeque<PendingIntercept>>,
    pub(crate) let_go: Arc<LetGo>,
}

impl InterceptQueue {
    pub fn new() -> Self {
        Self {
            queue: Mutex::new(VecDeque::new()),
            let_go: Arc::default(),
        }
    }

    pub async fn enqueue(&self, record: InterceptRecord) -> InterceptResolution {
        let (sender, receiver) = oneshot::channel();
        {
            let mut queue = self.queue.lock().await;
            // Prune disconnected clients before enforcing the queue cap so
            // cancelled callers cannot evict live requests.
            queue.retain(|entry| !entry.responder.is_closed());
            let had_room = queue.len() < MAX_INTERCEPT_QUEUE_ENTRIES;
            queue.push_back(PendingIntercept {
                record: record.clone(),
                responder: sender,
            });
            let evicted = trim_pending_request_intercepts(&mut queue, MAX_INTERCEPT_QUEUE_ENTRIES);
            self.let_go.add(evicted, had_room);
        }

        receiver
            .await
            .unwrap_or(InterceptResolution::Drop(record.request))
    }

    /// Remove only entries whose consumer has already been cancelled. Unlike
    /// drop_all, this cannot release a live request or response during preflight.
    pub(crate) async fn discard_cancelled(&self) {
        self.queue
            .lock()
            .await
            .retain(|entry| !entry.responder.is_closed());
    }

    pub async fn list(&self) -> Vec<InterceptSummary> {
        let mut queue = self.queue.lock().await;
        queue.retain(|entry| !entry.responder.is_closed());
        queue.iter().map(|entry| entry.record.summary()).collect()
    }

    /// How many requests `list` shows.
    pub async fn held(&self) -> usize {
        let mut queue = self.queue.lock().await;
        queue.retain(|entry| !entry.responder.is_closed());
        queue.len()
    }

    /// Whether a request that is held `is` it.
    pub(crate) async fn any_held(&self, is: impl Fn(&EditableRequest) -> bool) -> bool {
        let mut queue = self.queue.lock().await;
        queue.retain(|entry| !entry.responder.is_closed());
        queue.iter().any(|entry| is(&entry.record.request))
    }

    pub async fn get(&self, id: Uuid) -> Option<InterceptRecord> {
        let mut queue = self.queue.lock().await;
        queue.retain(|entry| !entry.responder.is_closed());
        queue
            .iter()
            .find(|entry| entry.record.id == id)
            .map(|entry| entry.record.clone())
    }

    pub async fn forward(&self, id: Uuid, request: EditableRequest, edited: bool) -> Result<()> {
        self.forward_from(id, request, edited, false).await
    }

    pub async fn forward_from(
        &self,
        id: Uuid,
        request: EditableRequest,
        edited: bool,
        by_agent: bool,
    ) -> Result<()> {
        let mut queue = self.queue.lock().await;
        let index = queue
            .iter()
            .position(|entry| entry.record.id == id)
            .ok_or_else(|| anyhow!("intercept item {id} was not found"))?;
        let pending = queue
            .remove(index)
            .ok_or_else(|| anyhow!("failed to remove intercept item {id}"))?;
        pending
            .responder
            .send(InterceptResolution::Forward {
                request,
                edited,
                by_agent,
            })
            .map_err(|_| anyhow!("intercept consumer dropped before forward"))?;
        Ok(())
    }

    pub async fn forward_all(&self) -> usize {
        let mut queue = self.queue.lock().await;
        queue.retain(|entry| !entry.responder.is_closed());
        let count = queue.len();
        while let Some(pending) = queue.pop_front() {
            let _ = pending.responder.send(InterceptResolution::Forward {
                request: pending.record.request,
                edited: false,
                by_agent: false,
            });
        }
        count
    }

    pub async fn drop_all(&self) -> usize {
        let mut queue = self.queue.lock().await;
        queue.retain(|entry| !entry.responder.is_closed());
        let count = queue.len();
        while let Some(pending) = queue.pop_front() {
            let _ = pending
                .responder
                .send(InterceptResolution::Drop(pending.record.request));
        }
        count
    }

    pub async fn drop_request(&self, id: Uuid) -> Result<()> {
        let mut queue = self.queue.lock().await;
        let index = queue
            .iter()
            .position(|entry| entry.record.id == id)
            .ok_or_else(|| anyhow!("intercept item {id} was not found"))?;
        let pending = queue
            .remove(index)
            .ok_or_else(|| anyhow!("failed to remove intercept item {id}"))?;
        pending
            .responder
            .send(InterceptResolution::Drop(pending.record.request))
            .map_err(|_| anyhow!("intercept consumer dropped before drop"))?;
        Ok(())
    }
}

impl Default for InterceptQueue {
    fn default() -> Self {
        Self::new()
    }
}

fn trim_pending_request_intercepts(
    queue: &mut VecDeque<PendingIntercept>,
    max_entries: usize,
) -> usize {
    let mut evicted = 0;
    while queue.len() > max_entries {
        let Some(pending) = queue.pop_front() else {
            break;
        };
        let _ = pending.responder.send(InterceptResolution::Forward {
            request: pending.record.request,
            edited: false,
            by_agent: false,
        });
        evicted += 1;
    }
    evicted
}

// ── Response Intercept Queue ──

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ResponseInterceptRecord {
    pub id: Uuid,
    pub started_at: DateTime<Utc>,
    pub scheme: String,
    pub host: String,
    pub method: String,
    pub path: String,
    pub status: u16,
    pub response: EditableResponse,
}

impl ResponseInterceptRecord {
    /// As the event log names it.
    pub(crate) fn named(&self) -> String {
        let Self {
            method,
            host,
            path,
            response,
            ..
        } = self;
        let answered = request_for_the_log(method, host, path);
        format!("{answered} answered {}", response.status)
    }

    pub fn summary(&self) -> ResponseInterceptSummary {
        ResponseInterceptSummary {
            id: self.id,
            started_at: self.started_at,
            scheme: self.scheme.clone(),
            host: self.host.clone(),
            method: self.method.clone(),
            path: self.path.clone(),
            status: self.status,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ResponseInterceptSummary {
    pub id: Uuid,
    pub started_at: DateTime<Utc>,
    pub scheme: String,
    pub host: String,
    pub method: String,
    pub path: String,
    pub status: u16,
}

#[derive(Clone, Debug)]
pub enum ResponseInterceptResolution {
    PassThrough,
    Forward {
        response: EditableResponse,
        edited: bool,
    },
    Drop,
}

struct PendingResponseIntercept {
    record: ResponseInterceptRecord,
    responder: oneshot::Sender<ResponseInterceptResolution>,
}

pub struct ResponseInterceptQueue {
    queue: Mutex<VecDeque<PendingResponseIntercept>>,
    pub(crate) let_go: Arc<LetGo>,
}

impl ResponseInterceptQueue {
    pub fn new() -> Self {
        Self {
            queue: Mutex::new(VecDeque::new()),
            let_go: Arc::default(),
        }
    }

    pub async fn enqueue(&self, record: ResponseInterceptRecord) -> ResponseInterceptResolution {
        let (sender, receiver) = oneshot::channel();
        {
            let mut queue = self.queue.lock().await;
            queue.retain(|entry| !entry.responder.is_closed());
            let had_room = queue.len() < MAX_INTERCEPT_QUEUE_ENTRIES;
            queue.push_back(PendingResponseIntercept {
                record,
                responder: sender,
            });
            let evicted = trim_pending_response_intercepts(&mut queue, MAX_INTERCEPT_QUEUE_ENTRIES);
            self.let_go.add(evicted, had_room);
        }

        receiver.await.unwrap_or(ResponseInterceptResolution::Drop)
    }

    /// Remove only entries whose consumer has already been cancelled. Unlike
    /// drop_all, this cannot release a live request or response during preflight.
    pub(crate) async fn discard_cancelled(&self) {
        self.queue
            .lock()
            .await
            .retain(|entry| !entry.responder.is_closed());
    }

    pub async fn list(&self) -> Vec<ResponseInterceptSummary> {
        let mut queue = self.queue.lock().await;
        queue.retain(|entry| !entry.responder.is_closed());
        queue.iter().map(|entry| entry.record.summary()).collect()
    }

    /// How many responses `list` shows.
    pub async fn held(&self) -> usize {
        let mut queue = self.queue.lock().await;
        queue.retain(|entry| !entry.responder.is_closed());
        queue.len()
    }

    pub async fn get(&self, id: Uuid) -> Option<ResponseInterceptRecord> {
        let mut queue = self.queue.lock().await;
        queue.retain(|entry| !entry.responder.is_closed());
        queue
            .iter()
            .find(|entry| entry.record.id == id)
            .map(|entry| entry.record.clone())
    }

    pub async fn forward(&self, id: Uuid, response: EditableResponse, edited: bool) -> Result<()> {
        let mut queue = self.queue.lock().await;
        let index = queue
            .iter()
            .position(|entry| entry.record.id == id)
            .ok_or_else(|| anyhow!("response intercept item {id} was not found"))?;
        let pending = queue
            .remove(index)
            .ok_or_else(|| anyhow!("failed to remove response intercept item {id}"))?;
        pending
            .responder
            .send(ResponseInterceptResolution::Forward { response, edited })
            .map_err(|_| anyhow!("response intercept consumer dropped before forward"))?;
        Ok(())
    }

    pub async fn forward_all(&self) -> usize {
        let mut queue = self.queue.lock().await;
        queue.retain(|entry| !entry.responder.is_closed());
        let count = queue.len();
        while let Some(pending) = queue.pop_front() {
            let _ = pending
                .responder
                .send(ResponseInterceptResolution::Forward {
                    response: pending.record.response,
                    edited: false,
                });
        }
        count
    }

    pub async fn drop_all(&self) -> usize {
        let mut queue = self.queue.lock().await;
        queue.retain(|entry| !entry.responder.is_closed());
        let count = queue.len();
        while let Some(pending) = queue.pop_front() {
            let _ = pending.responder.send(ResponseInterceptResolution::Drop);
        }
        count
    }

    pub async fn drop_response(&self, id: Uuid) -> Result<()> {
        let mut queue = self.queue.lock().await;
        let index = queue
            .iter()
            .position(|entry| entry.record.id == id)
            .ok_or_else(|| anyhow!("response intercept item {id} was not found"))?;
        let pending = queue
            .remove(index)
            .ok_or_else(|| anyhow!("failed to remove response intercept item {id}"))?;
        pending
            .responder
            .send(ResponseInterceptResolution::Drop)
            .map_err(|_| anyhow!("response intercept consumer dropped before drop"))?;
        Ok(())
    }
}

impl Default for ResponseInterceptQueue {
    fn default() -> Self {
        Self::new()
    }
}

fn trim_pending_response_intercepts(
    queue: &mut VecDeque<PendingResponseIntercept>,
    max_entries: usize,
) -> usize {
    let mut evicted = 0;
    while queue.len() > max_entries {
        let Some(pending) = queue.pop_front() else {
            break;
        };
        let _ = pending
            .responder
            .send(ResponseInterceptResolution::Forward {
                response: pending.record.response,
                edited: false,
            });
        evicted += 1;
    }
    evicted
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use crate::model::BodyEncoding;

    use super::*;

    fn request() -> EditableRequest {
        EditableRequest {
            scheme: "https".to_string(),
            host: "example.com".to_string(),
            method: "GET".to_string(),
            path: "/".to_string(),
            headers: Vec::new(),
            body: String::new(),
            body_encoding: BodyEncoding::Utf8,
            preview_truncated: false,
        }
    }

    fn response() -> EditableResponse {
        EditableResponse {
            status: 200,
            headers: Vec::new(),
            body: String::new(),
            body_encoding: BodyEncoding::Utf8,
        }
    }

    // An empty rule list has to answer the same for both directions. It used to
    // hold every request and no response, which reads as "response intercept is
    // broken" — the Response Queue simply never fills and nothing explains why.
    #[tokio::test]
    async fn discard_cancelled_request_intercepts_keeps_live_consumers_held() {
        let queue = InterceptQueue::new();
        let mut live = None;
        let mut live_id = None;
        for cancelled in [true, false] {
            let (sender, receiver) = oneshot::channel();
            let id = Uuid::new_v4();
            queue.queue.lock().await.push_back(PendingIntercept {
                record: InterceptRecord {
                    id,
                    started_at: Utc::now(),
                    peer_addr: "127.0.0.1:1".into(),
                    request: request(),
                    is_websocket: false,
                },
                responder: sender,
            });
            if cancelled {
                drop(receiver);
            } else {
                live = Some(receiver);
                live_id = Some(id);
            }
        }
        queue.discard_cancelled().await;
        let remaining = queue.list().await;
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].id, live_id.unwrap());
        let mut live = live.unwrap();
        assert!(matches!(
            live.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        queue.drop_all().await;
        assert!(matches!(live.await.unwrap(), InterceptResolution::Drop(_)));
    }

    #[tokio::test]
    async fn discard_cancelled_response_intercepts_keeps_live_consumers_held() {
        let queue = ResponseInterceptQueue::new();
        let mut live = None;
        let mut live_id = None;
        for cancelled in [true, false] {
            let (sender, receiver) = oneshot::channel();
            let id = Uuid::new_v4();
            queue
                .queue
                .lock()
                .await
                .push_back(PendingResponseIntercept {
                    record: ResponseInterceptRecord {
                        id,
                        started_at: Utc::now(),
                        scheme: "http".into(),
                        host: "example.com".into(),
                        method: "GET".into(),
                        path: "/".into(),
                        status: 200,
                        response: response(),
                    },
                    responder: sender,
                });
            if cancelled {
                drop(receiver);
            } else {
                live = Some(receiver);
                live_id = Some(id);
            }
        }
        queue.discard_cancelled().await;
        let remaining = queue.list().await;
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].id, live_id.unwrap());
        let mut live = live.unwrap();
        assert!(matches!(
            live.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        queue.drop_all().await;
        assert!(matches!(
            live.await.unwrap(),
            ResponseInterceptResolution::Drop
        ));
    }

    #[tokio::test]
    async fn an_empty_rule_list_intercepts_responses_like_requests() {
        let store = InterceptRuleStore::new();
        let request = request();

        assert!(store.matches_any(&request).await);
        assert!(store.matches_any_response(&request).await);

        // With a rule present both sides narrow again, and each direction only
        // answers for the scope it was given.
        store
            .replace_all(vec![InterceptRule {
                id: Uuid::new_v4(),
                enabled: true,
                scope: InterceptScope::Request,
                host_pattern: String::new(),
                path_pattern: String::new(),
                method_filter: Vec::new(),
            }])
            .await;
        assert!(store.matches_any(&request).await);
        assert!(!store.matches_any_response(&request).await);

        store
            .replace_all(vec![InterceptRule {
                id: Uuid::new_v4(),
                enabled: true,
                scope: InterceptScope::Both,
                host_pattern: String::new(),
                path_pattern: String::new(),
                method_filter: Vec::new(),
            }])
            .await;
        assert!(store.matches_any(&request).await);
        assert!(store.matches_any_response(&request).await);
    }

    #[tokio::test]
    async fn a_rule_that_is_off_counts_as_no_rule() {
        let rule = |enabled, host: &str| InterceptRule {
            id: Uuid::new_v4(),
            enabled,
            scope: InterceptScope::Both,
            host_pattern: host.to_string(),
            path_pattern: String::new(),
            method_filter: Vec::new(),
        };
        let request = request();

        // All off: held as with an empty list, not let through without a word.
        let store = InterceptRuleStore::from_rules(vec![rule(false, "other.example.com")]);
        assert!(store.matches_any(&request).await);
        assert!(store.matches_any_response(&request).await);

        // One on: that one decides, and the ones that are off add nothing.
        let store =
            InterceptRuleStore::from_rules(vec![rule(false, ""), rule(true, "other.example.com")]);
        assert!(!store.matches_any(&request).await);
        assert!(!store.matches_any_response(&request).await);
    }

    #[test]
    fn intercept_rule_matches_trailing_dot_exact_hosts() {
        let mut request = request();
        request.host = "Example.COM.:443".to_string();
        let rule = InterceptRule {
            id: Uuid::new_v4(),
            enabled: true,
            scope: InterceptScope::Request,
            host_pattern: "example.com".to_string(),
            path_pattern: String::new(),
            method_filter: Vec::new(),
        };

        assert!(rule.matches(&request));
    }

    #[test]
    fn intercept_rule_matches_trailing_dot_wildcard_hosts() {
        let mut request = request();
        request.host = "api.Example.COM.".to_string();
        let rule = InterceptRule {
            id: Uuid::new_v4(),
            enabled: true,
            scope: InterceptScope::Request,
            host_pattern: "*.example.com".to_string(),
            path_pattern: String::new(),
            method_filter: Vec::new(),
        };

        assert!(rule.matches(&request));

        request.host = "example.com.".to_string();
        assert!(rule.matches(&request));
    }

    #[test]
    fn intercept_rule_host_patterns_match_as_scope_patterns_do() {
        let matches = |pattern: &str, host: &str| {
            let mut request = request();
            request.host = host.to_string();
            InterceptRule {
                id: Uuid::new_v4(),
                enabled: true,
                scope: InterceptScope::Request,
                host_pattern: pattern.to_string(),
                path_pattern: String::new(),
                method_filter: Vec::new(),
            }
            .matches(&request)
        };

        assert!(matches("*", "anything.example.com"));
        assert!(matches("api-*.example.com", "api-v2.example.com:8443"));
        assert!(!matches("api-*.example.com", "web.example.com"));
        assert!(matches("example.com", "EXAMPLE.com:443"));
        assert!(!matches("example.com", "api.example.com"));
    }

    #[tokio::test]
    async fn pending_request_intercepts_forward_oldest_when_queue_is_full() {
        let mut queue = VecDeque::new();
        let old = request();
        let old_id = Uuid::new_v4();
        let new_id = Uuid::new_v4();
        let (old_sender, old_receiver) = oneshot::channel();
        let (new_sender, _new_receiver) = oneshot::channel();
        queue.push_back(PendingIntercept {
            record: InterceptRecord {
                id: old_id,
                started_at: Utc::now(),
                peer_addr: "127.0.0.1:11111".to_string(),
                request: old.clone(),
                is_websocket: false,
            },
            responder: old_sender,
        });
        queue.push_back(PendingIntercept {
            record: InterceptRecord {
                id: new_id,
                started_at: Utc::now(),
                peer_addr: "127.0.0.1:22222".to_string(),
                request: request(),
                is_websocket: false,
            },
            responder: new_sender,
        });

        let evicted = trim_pending_request_intercepts(&mut queue, 1);

        assert_eq!(evicted, 1);
        assert_eq!(queue.len(), 1);
        assert_eq!(queue.front().map(|pending| pending.record.id), Some(new_id));
        match old_receiver.await.unwrap() {
            InterceptResolution::Forward { request, .. } => assert_eq!(request.host, old.host),
            InterceptResolution::Drop(_) => panic!("old request should be forwarded"),
        }
    }

    #[tokio::test]
    async fn pending_response_intercepts_forward_oldest_when_queue_is_full() {
        let mut queue = VecDeque::new();
        let old = response();
        let old_id = Uuid::new_v4();
        let new_id = Uuid::new_v4();
        let (old_sender, old_receiver) = oneshot::channel();
        let (new_sender, _new_receiver) = oneshot::channel();
        queue.push_back(PendingResponseIntercept {
            record: ResponseInterceptRecord {
                id: old_id,
                started_at: Utc::now(),
                scheme: "https".to_string(),
                host: "example.com".to_string(),
                method: "GET".to_string(),
                path: "/old".to_string(),
                status: old.status,
                response: old.clone(),
            },
            responder: old_sender,
        });
        queue.push_back(PendingResponseIntercept {
            record: ResponseInterceptRecord {
                id: new_id,
                started_at: Utc::now(),
                scheme: "https".to_string(),
                host: "example.com".to_string(),
                method: "GET".to_string(),
                path: "/new".to_string(),
                status: 201,
                response: response(),
            },
            responder: new_sender,
        });

        let evicted = trim_pending_response_intercepts(&mut queue, 1);

        assert_eq!(evicted, 1);
        assert_eq!(queue.len(), 1);
        assert_eq!(queue.front().map(|pending| pending.record.id), Some(new_id));
        match old_receiver.await.unwrap() {
            ResponseInterceptResolution::Forward { response, .. } => {
                assert_eq!(response.status, old.status)
            }
            ResponseInterceptResolution::PassThrough | ResponseInterceptResolution::Drop => {
                panic!("old response should be forwarded")
            }
        }
    }

    #[tokio::test]
    async fn drop_all_releases_pending_request_intercepts() {
        let queue = Arc::new(InterceptQueue::new());
        let original = request();
        let record = InterceptRecord {
            id: Uuid::new_v4(),
            started_at: Utc::now(),
            peer_addr: "127.0.0.1:12345".to_string(),
            request: original.clone(),
            is_websocket: false,
        };
        let pending = tokio::spawn({
            let queue = Arc::clone(&queue);
            async move { queue.enqueue(record).await }
        });

        for _ in 0..10 {
            if !queue.list().await.is_empty() {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert_eq!(queue.list().await.len(), 1);
        assert_eq!(queue.drop_all().await, 1);

        match pending.await.unwrap() {
            InterceptResolution::Drop(request) => assert_eq!(request.host, original.host),
            InterceptResolution::Forward { .. } => {
                panic!("expected pending intercept to be dropped")
            }
        }
    }

    #[tokio::test]
    async fn drop_all_releases_pending_response_intercepts() {
        let queue = Arc::new(ResponseInterceptQueue::new());
        let record = ResponseInterceptRecord {
            id: Uuid::new_v4(),
            started_at: Utc::now(),
            scheme: "https".to_string(),
            host: "example.com".to_string(),
            method: "GET".to_string(),
            path: "/".to_string(),
            status: 200,
            response: response(),
        };
        let pending = tokio::spawn({
            let queue = Arc::clone(&queue);
            async move { queue.enqueue(record).await }
        });

        for _ in 0..10 {
            if !queue.list().await.is_empty() {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert_eq!(queue.list().await.len(), 1);
        assert_eq!(queue.drop_all().await, 1);

        match pending.await.unwrap() {
            ResponseInterceptResolution::Drop => {}
            ResponseInterceptResolution::PassThrough
            | ResponseInterceptResolution::Forward { .. } => {
                panic!("expected pending response intercept to be dropped")
            }
        }
    }

    #[tokio::test]
    async fn cancelled_intercept_entries_are_pruned_on_read_and_enqueue() {
        let req_queue = Arc::new(InterceptQueue::new());
        let req_record = InterceptRecord {
            id: Uuid::new_v4(),
            started_at: Utc::now(),
            peer_addr: "127.0.0.1:1".into(),
            request: request(),
            is_websocket: false,
        };
        let cancelled = tokio::spawn({
            let queue = Arc::clone(&req_queue);
            async move { queue.enqueue(req_record).await }
        });
        for _ in 0..10 {
            if req_queue.held().await == 1 {
                break;
            }
            tokio::task::yield_now().await;
        }
        cancelled.abort();
        let _ = cancelled.await;
        assert_eq!(req_queue.held().await, 0);
        assert!(req_queue.list().await.is_empty());

        let res_queue = Arc::new(ResponseInterceptQueue::new());
        let res_record = ResponseInterceptRecord {
            id: Uuid::new_v4(),
            started_at: Utc::now(),
            scheme: "https".to_string(),
            host: "example.com".to_string(),
            method: "GET".to_string(),
            path: "/".to_string(),
            status: 200,
            response: response(),
        };
        let cancelled_res = tokio::spawn({
            let queue = Arc::clone(&res_queue);
            async move { queue.enqueue(res_record).await }
        });
        for _ in 0..10 {
            if res_queue.held().await == 1 {
                break;
            }
            tokio::task::yield_now().await;
        }
        cancelled_res.abort();
        let _ = cancelled_res.await;
        assert_eq!(res_queue.held().await, 0);
        assert!(res_queue.list().await.is_empty());
    }
}
