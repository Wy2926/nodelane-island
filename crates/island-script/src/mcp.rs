//! 每个宿主独立的 MCP 登记和外部调用。只在锁内变更状态，唤醒和完成回调都在锁外。
mod json;
mod lua;
pub(crate) use lua::Mcp;

use crate::{GenerationState, McpDeclaration, PluginEvent, PluginSpec};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, Ordering},
    },
};
use thiserror::Error;
use tokio::sync::watch;

const CAPACITY: usize = 64;
const BATCH: usize = 8;

#[derive(Clone, Debug)]
pub struct Entry {
    pub plugin: Arc<str>,
    pub origin: Arc<str>,
    pub declaration: McpDeclaration,
    generation: u64,
    serial: u64,
    invalidation: watch::Receiver<()>,
}

impl Entry {
    /// 每次登记独占发送端。即使开始等待前已被撤销，也会立即结束。
    pub async fn invalidated(&self) {
        let _ = self.invalidation.clone().changed().await;
    }
}

#[derive(Debug, PartialEq)]
pub enum Output {
    Tool {
        text: String,
        structured: Option<Value>,
    },
    Resource(String),
    Prompt(Vec<(String, String)>),
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum Failure {
    #[error("plugin busy")]
    Busy,
    #[error("registration unavailable before execution")]
    Unavailable,
    #[error("execution outcome unknown")]
    Unknown,
    #[error("internal plugin failure")]
    Internal,
    #[error("tool rejected the request")]
    Rejected(String),
    #[error("resource not found")]
    NotFound,
    #[error("invalid arguments")]
    InvalidArguments,
}

type Outcome = Result<Output, Failure>;
type Done = Box<dyn FnOnce(Outcome) + Send>;

#[derive(Default)]
pub struct Hub(Mutex<BTreeMap<u64, Provider>>);

struct Provider {
    state: Weak<GenerationState>,
    plugin: Arc<str>,
    origin: Arc<str>,
    declared: Arc<[McpDeclaration]>,
    ready: bool,
    next: u64,
    entries: BTreeMap<Arc<str>, (Entry, watch::Sender<()>)>,
    calls: BTreeMap<u64, Pending>,
}

struct Pending {
    handler: u64,
    claimed: Arc<AtomicBool>,
    phase: Phase,
}

enum Phase {
    Queued(Value, Done),
    Handling(Done),
    Cancelled,
}

impl Phase {
    fn invalidate(self) {
        match self {
            Self::Queued(_, done) => done(Err(Failure::Unavailable)),
            Self::Handling(done) => done(Err(Failure::Unknown)),
            Self::Cancelled => (),
        }
    }
}

impl Provider {
    fn live(&self, entry: &Entry) -> bool {
        self.ready
            && self
                .entries
                .get(&entry.declaration.name)
                .is_some_and(|(e, _)| e.serial == entry.serial)
    }

    fn serial(&mut self) -> u64 {
        self.next = self.next.checked_add(1).expect("exhausted MCP handles");
        self.next
    }
}

fn wake(state: Weak<GenerationState>) {
    if let Some(state) = state.upgrade() {
        state.inbox.push(PluginEvent::Mcp);
    }
}

/// 由调用方持有至结算或取消。断连不等于取消，未完成调用仍须由会话持有。
#[must_use]
pub struct Call {
    hub: Arc<Hub>,
    generation: u64,
    id: u64,
    claimed: Arc<AtomicBool>,
}

impl Call {
    /// 撤销交付。返回插件是否曾领取该请求，即使请求已经结算。
    pub fn cancel(&self) -> bool {
        let mut providers = self.hub.0.lock().expect("MCP registry");
        if let Some(p) = providers.get_mut(&self.generation)
            && let Some(call) = p.calls.get_mut(&self.id)
        {
            let phase = std::mem::replace(&mut call.phase, Phase::Cancelled);
            if matches!(phase, Phase::Queued(..)) {
                p.calls.remove(&self.id);
            }
            let state = p.state.clone();
            drop(providers);
            if matches!(phase, Phase::Handling(_)) {
                wake(state);
            }
            // 回调可能持有会话或其他 Call，必须在锁外析构。
            drop(phase);
        }
        self.claimed.load(Ordering::Acquire)
    }
}

impl Drop for Call {
    fn drop(&mut self) {
        self.cancel();
    }
}

impl Hub {
    /// 仅包含成功初始化后仍在登记的能力。宿主按来源和声明筛选授权。
    pub fn entries(&self) -> Vec<Entry> {
        self.0
            .lock()
            .expect("MCP registry")
            .values()
            .filter(|p| p.ready)
            .flat_map(|p| p.entries.values().map(|(entry, _)| entry.clone()))
            .collect()
    }

    /// 旧快照在同名重新登记或重载后仍然失效。
    pub fn is_live(&self, entry: &Entry) -> bool {
        self.0
            .lock()
            .expect("MCP registry")
            .get(&entry.generation)
            .is_some_and(|p| p.live(entry))
    }

    /// 调用方先检查授权及 Schema。完成回调只应唤醒后台处理，不能阻塞插件线程。
    pub fn call(
        self: &Arc<Self>,
        entry: &Entry,
        args: Value,
        done: impl FnOnce(Outcome) + Send + 'static,
    ) -> Result<Call, Failure> {
        if !args.is_object() || !json::representable(&args) {
            return Err(Failure::InvalidArguments);
        }
        let mut providers = self.0.lock().expect("MCP registry");
        let p = providers
            .get_mut(&entry.generation)
            .filter(|p| p.live(entry))
            .ok_or(Failure::Unavailable)?;
        if p.calls.len() >= CAPACITY {
            return Err(Failure::Busy);
        }
        let call = Call {
            hub: self.clone(),
            generation: entry.generation,
            id: p.serial(),
            claimed: Arc::default(),
        };
        p.calls.insert(
            call.id,
            Pending {
                handler: entry.serial,
                claimed: call.claimed.clone(),
                phase: Phase::Queued(args, Box::new(done)),
            },
        );
        let state = p.state.clone();
        drop(providers);
        wake(state);
        Ok(call)
    }

    pub(crate) fn start(&self, spec: &PluginSpec, state: &Arc<GenerationState>) {
        if !spec.mcp.is_empty() {
            self.0.lock().expect("MCP registry").insert(
                state.handle,
                Provider {
                    state: Arc::downgrade(state),
                    plugin: spec.id.as_str().into(),
                    origin: spec.origin.clone(),
                    declared: spec.mcp.clone(),
                    ready: false,
                    next: 0,
                    entries: BTreeMap::new(),
                    calls: BTreeMap::new(),
                },
            );
        }
    }

    pub(crate) fn ready(&self, generation: u64) {
        if let Some(p) = self.0.lock().expect("MCP registry").get_mut(&generation) {
            p.ready = true;
        }
    }

    pub(crate) fn retire(&self, generation: u64) {
        let provider = self.0.lock().expect("MCP registry").remove(&generation);
        if let Some(p) = provider {
            drop(p.entries);
            for call in p.calls.into_values() {
                call.phase.invalidate();
            }
        }
    }

    fn register(&self, generation: u64, name: &str) -> Result<Entry, &'static str> {
        let mut providers = self.0.lock().expect("MCP registry");
        let p = providers
            .get_mut(&generation)
            .ok_or("no active MCP declarations")?;
        let declaration = p
            .declared
            .iter()
            .find(|d| &*d.name == name)
            .ok_or("undeclared MCP entry")?
            .clone();
        if p.entries.contains_key(name) {
            return Err("MCP entry already registered");
        }
        let (lifetime, invalidation) = watch::channel(());
        let entry = Entry {
            plugin: p.plugin.clone(),
            origin: p.origin.clone(),
            declaration,
            generation,
            serial: p.serial(),
            invalidation,
        };
        p.entries
            .insert(entry.declaration.name.clone(), (entry.clone(), lifetime));
        Ok(entry)
    }

    fn unregister(&self, entry: &Entry) -> bool {
        let mut providers = self.0.lock().expect("MCP registry");
        let Some(p) = providers.get_mut(&entry.generation) else {
            return false;
        };
        let name = &entry.declaration.name;
        if p.entries
            .get(name)
            .is_none_or(|(e, _)| e.serial != entry.serial)
        {
            return false;
        }
        let registration = p.entries.remove(name);
        let mut stopped = Vec::new();
        let mut cleanup = false;
        p.calls.retain(|_, call| {
            if call.handler != entry.serial || matches!(call.phase, Phase::Cancelled) {
                return true;
            }
            let claimed = matches!(call.phase, Phase::Handling(_));
            cleanup |= claimed;
            stopped.push(std::mem::replace(&mut call.phase, Phase::Cancelled));
            claimed
        });
        let state = p.state.clone();
        drop(providers);
        drop(registration);
        if cleanup {
            wake(state);
        }
        for phase in stopped {
            phase.invalidate();
        }
        true
    }

    fn pending(&self, generation: u64) -> Vec<u64> {
        let providers = self.0.lock().expect("MCP registry");
        let Some(p) = providers.get(&generation) else {
            return Vec::new();
        };
        let mut jobs = p
            .calls
            .iter()
            .filter_map(|(&id, c)| (!matches!(c.phase, Phase::Handling(_))).then_some(id));
        let batch = jobs.by_ref().take(BATCH).collect();
        if jobs.next().is_some() {
            let state = p.state.clone();
            drop(providers);
            wake(state);
        }
        batch
    }

    fn claim(&self, generation: u64, id: u64) -> Option<Job> {
        let mut providers = self.0.lock().expect("MCP registry");
        let p = providers.get_mut(&generation)?;
        let call = p.calls.get_mut(&id)?;
        // 撤销登记、取消和退役在同一把锁下移除未领取项，已取消项只进清理路径。
        match &mut call.phase {
            Phase::Cancelled => Some(Job::Cleanup),
            Phase::Handling(_) => None,
            phase @ Phase::Queued(..) => {
                let Phase::Queued(args, done) = std::mem::replace(phase, Phase::Cancelled) else {
                    unreachable!("checked queued call")
                };
                *phase = Phase::Handling(done);
                call.claimed.store(true, Ordering::Release);
                Some(Job::Invoke(call.handler, args))
            }
        }
    }

    fn cleaned(&self, generation: u64, id: u64) {
        // 取消回调也可能阻塞，必须等它返回后才能再次使用此名额。
        if let Some(p) = self.0.lock().expect("MCP registry").get_mut(&generation) {
            p.calls.remove(&id);
        }
    }

    fn handling(&self, generation: u64, id: u64) -> bool {
        self.0
            .lock()
            .expect("MCP registry")
            .get(&generation)
            .and_then(|p| p.calls.get(&id))
            .is_some_and(|c| matches!(c.phase, Phase::Handling(_)))
    }

    fn answer(&self, generation: u64, id: u64, result: Outcome) -> bool {
        let mut providers = self.0.lock().expect("MCP registry");
        let Some(p) = providers.get_mut(&generation) else {
            return false;
        };
        if !p
            .calls
            .get(&id)
            .is_some_and(|c| matches!(c.phase, Phase::Handling(_)))
        {
            return false;
        }
        let call = p.calls.remove(&id).expect("checked pending call");
        let Phase::Handling(done) = call.phase else {
            unreachable!("checked claimed call")
        };
        drop(providers);
        done(result);
        true
    }
}

enum Job {
    Invoke(u64, Value),
    Cleanup,
}
