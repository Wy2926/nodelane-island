//! 会话锁只保护授权、请求归属和交付状态。插件完成回调只发一次性消息。
use super::{Reply, Shared, grant_key};
use hyper::StatusCode;
use island_script::mcp::{Call, Entry, Failure, Output};
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::Value;
use std::{
    collections::{BTreeSet, HashMap},
    sync::{Arc, OnceLock, Weak},
};
use tokio::sync::{Notify, oneshot};

const SESSIONS: usize = 128;
const IN_FLIGHT: usize = 192;

#[derive(Default)]
pub(super) struct Book {
    closed: bool,
    grants: BTreeSet<String>,
    sessions: HashMap<String, Session>,
}

struct Session {
    version: &'static str,
    ready: bool,
    pending: HashMap<Value, Pending>,
}

struct Pending {
    key: String,
    call: Option<Call>,
    revoked: bool,
    link: Weak<Link>,
    committed: bool,
    abort: Arc<Notify>,
    cancelled: Arc<Notify>,
}

impl Pending {
    fn cancel(&mut self, silent: bool) {
        self.revoked = true;
        if let Some(call) = &self.call {
            call.cancel();
        }
        if self.committed {
            self.abort.notify_one();
        } else if silent {
            self.cancelled.notify_one();
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        for item in self.pending.values_mut() {
            item.cancel(true);
        }
    }
}

impl Book {
    pub fn shutdown(&mut self) {
        self.closed = true;
        self.sessions.clear();
    }

    pub fn set_grants(&mut self, grants: BTreeSet<String>) {
        for session in self.sessions.values_mut() {
            for item in session.pending.values_mut() {
                if !grants.contains(&item.key) {
                    item.cancel(false);
                }
            }
        }
        self.grants = grants;
    }

    pub fn allowed(&self, entry: &Entry) -> bool {
        self.grants
            .contains(&grant_key(&entry.plugin, &entry.origin, &entry.declaration))
    }

    pub fn check(&self, id: &str, version: Option<&str>) -> Result<(), StatusCode> {
        let session = self.sessions.get(id).ok_or(StatusCode::NOT_FOUND)?;
        if version.is_some_and(|v| v != session.version) {
            return Err(StatusCode::BAD_REQUEST);
        }
        Ok(())
    }

    pub fn create(&mut self, version: &'static str) -> Result<String, StatusCode> {
        if self.closed {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        if self.sessions.len() >= SESSIONS {
            let Some(id) = self
                .sessions
                .iter()
                .filter(|(_, s)| s.pending.values().all(|p| p.link.strong_count() == 0))
                .min_by_key(|(_, s)| s.pending.len())
                .map(|(id, _)| id.clone())
            else {
                return Err(StatusCode::SERVICE_UNAVAILABLE);
            };
            self.end(&id);
        }
        let mut bytes = [0u8; 24];
        SystemRandom::new()
            .fill(&mut bytes)
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        let id = bytes
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        self.sessions.insert(
            id.clone(),
            Session {
                version,
                ready: false,
                pending: HashMap::new(),
            },
        );
        Ok(id)
    }

    pub fn end(&mut self, id: &str) {
        self.sessions.remove(id);
    }

    pub fn state(&self, id: &str) -> Result<(&'static str, bool), StatusCode> {
        let session = self.sessions.get(id).ok_or(StatusCode::NOT_FOUND)?;
        Ok((session.version, session.ready))
    }

    pub fn notify(
        &mut self,
        session: &str,
        method: &str,
        params: &Value,
    ) -> Result<(), StatusCode> {
        let s = self
            .sessions
            .get_mut(session)
            .ok_or(StatusCode::NOT_FOUND)?;
        match method {
            "notifications/initialized" => s.ready = true,
            "notifications/cancelled" => {
                if let Some(item) = params.get("requestId").and_then(|id| s.pending.get_mut(id)) {
                    item.cancel(true);
                }
            }
            _ => (),
        }
        Ok(())
    }

    // 断连本身不是取消。只在容量紧张时结束已完全失去接收方的会话。
    fn reclaim(&mut self, current: &str) {
        let count: usize = self.sessions.values().map(|s| s.pending.len()).sum();
        if count >= 64 {
            self.sessions.retain(|id, s| {
                id == current
                    || s.pending.is_empty()
                    || s.pending.values().any(|p| p.link.strong_count() != 0)
            });
        }
    }
}

/// 每个 POST 一个连接。提交前由后台任务持有 Ticket，提交后由连接持有至写完或中止。
#[derive(Default)]
pub(super) struct Link {
    abort: Arc<Notify>,
    pub cancelled: Arc<Notify>,
    started: Notify,
    delivery: OnceLock<Ticket>,
}

impl Link {
    pub async fn interrupted(&self) {
        tokio::select! {
            () = self.abort.notified() => (),
            () = async {
                self.started.notified().await;
                self.delivery.get().expect("started MCP delivery").entry.invalidated().await;
            } => (),
        }
    }
}

pub(super) struct Ticket {
    pub shared: Arc<Shared>,
    session: String,
    link: Weak<Link>,
    pub id: Value,
    pub entry: Entry,
}

impl Ticket {
    pub fn reserve(
        shared: &Arc<Shared>,
        link: &Arc<Link>,
        session: &str,
        id: &Value,
        entry: Entry,
    ) -> Result<Self, StatusCode> {
        let mut book = shared.book.lock().expect("MCP sessions");
        let key = grant_key(&entry.plugin, &entry.origin, &entry.declaration);
        // 隐藏项与不存在项对外一致，即使此时名额已满也不能借此区分。
        if !book.grants.contains(&key) || !shared.hub.is_live(&entry) {
            return Err(StatusCode::FORBIDDEN);
        }
        book.reclaim(session);
        if book
            .sessions
            .values()
            .map(|s| s.pending.len())
            .sum::<usize>()
            >= IN_FLIGHT
        {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        let s = book
            .sessions
            .get_mut(session)
            .ok_or(StatusCode::NOT_FOUND)?;
        if s.pending.contains_key(id) {
            return Err(StatusCode::CONFLICT);
        }
        let abort = link.abort.clone();
        let cancelled = link.cancelled.clone();
        let link = Arc::downgrade(link);
        s.pending.insert(
            id.clone(),
            Pending {
                key,
                call: None,
                revoked: false,
                link: link.clone(),
                committed: false,
                abort,
                cancelled,
            },
        );
        Ok(Self {
            shared: shared.clone(),
            session: session.to_owned(),
            link,
            id: id.clone(),
            entry,
        })
    }

    pub async fn invoke(&self, args: Value) -> Result<Output, Failure> {
        let (tx, rx) = oneshot::channel();
        {
            let mut book = self.shared.book.lock().expect("MCP sessions");
            let pending = book
                .sessions
                .get_mut(&self.session)
                .and_then(|s| s.pending.get_mut(&self.id))
                .filter(|p| !p.revoked)
                .ok_or(Failure::Unavailable)?;
            pending.call = Some(self.shared.hub.call(&self.entry, args, move |output| {
                let _ = tx.send(output);
            })?);
        }
        rx.await.unwrap_or(Err(Failure::Unavailable))
    }

    pub fn commit(self, response: Option<Reply>) -> Result<Reply, Failure> {
        let shared = self.shared.clone();
        let mut book = shared.book.lock().expect("MCP sessions");
        let item = book
            .sessions
            .get_mut(&self.session)
            .and_then(|s| s.pending.get_mut(&self.id))
            .ok_or(Failure::Unavailable)?;
        if let Some(reply) = response
            && !item.revoked
            && shared.hub.is_live(&self.entry)
            && let Some(link) = self.link.upgrade()
        {
            item.committed = true;
            let stored = link.delivery.set(self);
            link.started.notify_one();
            drop(book);
            assert!(stored.is_ok(), "only one MCP response per connection");
            return Ok(reply);
        }
        if item.call.as_ref().is_some_and(Call::cancel) {
            Err(Failure::Unknown)
        } else {
            Err(Failure::Unavailable)
        }
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        if let Some(session) = self
            .shared
            .book
            .lock()
            .expect("MCP sessions")
            .sessions
            .get_mut(&self.session)
        {
            session.pending.remove(&self.id);
        }
    }
}
