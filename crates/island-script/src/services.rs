//! 每个 PluginHost 维护自己的服务目录。锁内只有 Rust 数据，唤醒与 Lua 回调都在锁外。
mod calls;
mod lua;
mod notices;
use calls::{Calls, RequestId};
pub(crate) use lua::Services;

use crate::{GenerationState, PluginEvent, PluginSpec, ServiceDeclaration};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, Weak},
};

#[derive(Default)]
pub(crate) struct Hub(Mutex<Registry>);

#[derive(Default)]
struct Registry {
    scanning: bool,
    plugins: BTreeMap<String, Arc<Plugin>>,
    peers: BTreeMap<u64, Peer>,
    wakes: BTreeMap<u64, Weak<GenerationState>>,
}

#[derive(PartialEq, Eq, Clone)]
struct Plugin {
    id: String,
    identity: String,
    name: String,
    version: String,
    enabled: bool,
    declared: Arc<[ServiceDeclaration]>,
    runtime: &'static str,
    generation: Option<u64>,
}

impl Plugin {
    fn new(spec: &PluginSpec, runtime: &'static str, generation: Option<u64>) -> Self {
        Self {
            id: spec.id.clone(),
            identity: spec.notification_key(),
            name: spec.name.clone(),
            version: spec.version.clone(),
            enabled: spec.policy.enabled,
            declared: spec.services.clone(),
            runtime,
            generation,
        }
    }
}

struct Peer {
    state: Weak<GenerationState>,
    plugin: String,
    ready: bool,
    watching: bool,
    dirty: bool,
    entries: BTreeMap<Arc<str>, Registration>,
    calls: Calls,
    notices: notices::Notices,
}

pub(crate) enum Job {
    Watch(u64),
    Request(RequestId),
    Cancelled(RequestId),
    Done(u64),
    Lost(u64),
    Notice,
}

#[derive(Clone, PartialEq, Eq)]
struct Registration {
    service: ServiceDeclaration,
    instance: Instance,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Instance {
    owner: u64,
    serial: u64,
}

#[derive(Default)]
struct Filter {
    id: Option<String>,
    identity: Option<String>,
    protocol: Option<String>,
    entry: Option<String>,
}

impl Filter {
    fn matches(&self, spec: &ServiceDeclaration) -> bool {
        self.entry.as_ref().is_none_or(|s| s == &*spec.entry)
            && self
                .protocol
                .as_ref()
                .is_none_or(|s| Some(s.as_str()) == spec.protocol.as_deref())
    }
}

#[derive(PartialEq, Eq)]
struct Row {
    plugin: Arc<Plugin>,
    registered: Vec<Registration>,
}

#[derive(PartialEq, Eq)]
struct Snapshot {
    scanning: bool,
    plugins: Vec<Row>,
}

impl Registry {
    fn available(&self, target: Instance) -> bool {
        self.peers
            .get(&target.owner)
            .is_some_and(|peer| peer.ready && peer.entries.values().any(|r| r.instance == target))
    }

    fn snapshot(&self, generation: u64, filter: &Filter) -> Option<Snapshot> {
        self.peers.get(&generation)?;
        let mut plugins = Vec::new();
        for plugin in self.plugins.values() {
            if filter.id.as_ref().is_some_and(|s| s != &plugin.id)
                || filter
                    .identity
                    .as_ref()
                    .is_some_and(|s| s != &plugin.identity)
            {
                continue;
            }
            let registered: Vec<_> = plugin
                .generation
                .and_then(|g| self.peers.get(&g))
                .filter(|peer| peer.ready)
                .into_iter()
                .flat_map(|peer| peer.entries.values())
                .filter(|r| filter.matches(&r.service))
                .cloned()
                .collect();
            // 只把可见字段放入快照，未匹配的声明变化不会引起重复回调。
            let mut visible = plugin.clone();
            if filter.entry.is_some() || filter.protocol.is_some() {
                let declared: Arc<[_]> = plugin
                    .declared
                    .iter()
                    .filter(|d| filter.matches(d))
                    .cloned()
                    .collect();
                if declared.is_empty() && registered.is_empty() {
                    continue;
                }
                if declared.len() != plugin.declared.len() {
                    Arc::make_mut(&mut visible).declared = declared;
                }
            }
            plugins.push(Row {
                plugin: visible,
                registered,
            });
        }
        Some(Snapshot {
            scanning: self.scanning,
            plugins,
        })
    }

    fn changed(&mut self) {
        if self.scanning {
            return;
        }
        for (&generation, peer) in &mut self.peers {
            if peer.watching && peer.ready && !peer.dirty {
                peer.dirty = true;
                self.wakes.insert(generation, peer.state.clone());
            }
        }
    }

    fn register(
        &mut self,
        instance: Instance,
        service: ServiceDeclaration,
    ) -> Result<(), &'static str> {
        let peer = self.peers.get_mut(&instance.owner).ok_or("retired")?;
        if peer.entries.contains_key(&service.entry) {
            return Err("service entry already registered");
        }
        if peer.entries.len() >= ServiceDeclaration::LIMIT {
            return Err("too many registered services");
        }
        peer.entries
            .insert(service.entry.clone(), Registration { service, instance });
        if peer.ready {
            self.changed();
        }
        Ok(())
    }

    fn unregister(&mut self, instance: Instance, entry: &str) -> bool {
        let Some(peer) = self.peers.get_mut(&instance.owner) else {
            return false;
        };
        if !peer
            .entries
            .get(entry)
            .is_some_and(|r| r.instance == instance)
        {
            return false;
        }
        peer.entries.remove(entry);
        if peer.ready {
            self.invalidate(instance.owner, Some(instance.serial));
            self.changed();
        }
        true
    }
}

impl Hub {
    fn update<T>(&self, f: impl FnOnce(&mut Registry) -> T) -> T {
        let mut registry = self.0.lock().expect("service registry");
        let result = f(&mut registry);
        let wakes = std::mem::take(&mut registry.wakes);
        drop(registry);
        for state in wakes.into_values().filter_map(|weak| weak.upgrade()) {
            state.inbox.push(PluginEvent::Services);
        }
        result
    }

    pub(crate) fn scanning(&self, scanning: bool) {
        self.update(|r| {
            r.scanning = scanning;
            r.changed();
        });
    }

    pub(crate) fn offline(&self, spec: &PluginSpec, safe_mode: bool) {
        let plugin = Plugin::new(spec, if safe_mode { "safe_mode" } else { "stopped" }, None);
        self.update(|r| {
            r.plugins.insert(spec.id.clone(), Arc::new(plugin));
            r.changed();
        });
    }

    pub(crate) fn forget(&self, id: &str) {
        self.update(|r| {
            if r.plugins.remove(id).is_some() {
                r.changed();
            }
        });
    }

    pub(crate) fn start(&self, spec: &PluginSpec, state: &Arc<GenerationState>) {
        let plugin = Plugin::new(spec, "starting", Some(state.handle));
        self.update(|r| {
            r.plugins.insert(spec.id.clone(), Arc::new(plugin));
            r.peers.insert(
                state.handle,
                Peer {
                    state: Arc::downgrade(state),
                    plugin: spec.id.clone(),
                    ready: false,
                    watching: false,
                    dirty: false,
                    entries: BTreeMap::new(),
                    calls: Calls::default(),
                    notices: notices::Notices::default(),
                },
            );
            r.changed();
        });
    }

    pub(crate) fn ready(&self, generation: u64) {
        self.update(|r| {
            if let Some(peer) = r.peers.get_mut(&generation)
                && let Some(plugin) = r.plugins.get_mut(&peer.plugin)
                && plugin.generation == Some(generation)
            {
                peer.ready = true;
                Arc::make_mut(plugin).runtime = "running";
                r.changed();
            }
        });
    }

    pub(crate) fn launch_failed(&self, id: &str) {
        self.update(|r| {
            if let Some(plugin) = r.plugins.get_mut(id)
                && plugin.generation.is_none()
                && plugin.enabled
                && plugin.runtime != "safe_mode"
            {
                Arc::make_mut(plugin).runtime = "failed";
                r.changed();
            }
        });
    }

    pub(crate) fn retire(&self, state: &GenerationState) {
        self.update(|r| {
            if r.disconnect(state.handle)
                && let Some(plugin) = r.plugins.get_mut(&state.plugin)
                && plugin.generation == Some(state.handle)
            {
                let plugin = Arc::make_mut(plugin);
                plugin.generation = None;
                plugin.runtime = if state.observations.fatal.get().is_some() {
                    "failed"
                } else {
                    "stopped"
                };
                r.changed();
            }
        });
    }
}
