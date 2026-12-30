//! 只在当前插件的消息泵线程持有 Lua 值。入口、观察者与后续请求都使用本代不复用的序号。
mod calls;
mod notices;
use super::{Filter, Hub, Instance, Job, Snapshot, calls::RequestId};
use crate::{PluginSpec, ServiceDeclaration, mailbox::Sender};
use mlua::{
    AnyUserData, Error, Function, Lua, MetaMethod, Result, Table, UserData, UserDataMethods, Value,
};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    rc::Rc,
    sync::Arc,
};

pub(crate) struct Services {
    hub: Arc<Hub>,
    generation: u64,
    identity: String,
    declared: Arc<[ServiceDeclaration]>,
    next: Cell<u64>,
    watches: RefCell<BTreeMap<u64, Watch>>,
    handlers: RefCell<BTreeMap<u64, Function>>,
    links: RefCell<BTreeMap<u64, calls::Link>>,
    pending: RefCell<BTreeMap<u64, calls::Pending>>,
    deferred: RefCell<BTreeMap<RequestId, calls::Deferred>>,
    listeners: RefCell<BTreeMap<u64, notices::Listener>>,
}

struct Watch {
    filter: Filter,
    callback: Function,
    last: Option<Snapshot>,
}

// 对外只能比较同类标识。原生 ABI 的代次句柄不作为 Lua 数字公开。
struct Token<T>(T);

impl<T: PartialEq + 'static> UserData for Token<T> {
    fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
        methods.add_meta_method(MetaMethod::Eq, |_, this, other: AnyUserData| {
            Ok(other.borrow::<Self>().is_ok_and(|v| this.0 == v.0))
        });
    }
}

fn text(value: Value, field: &str) -> Result<String> {
    let Value::String(s) = value else {
        return Err(Error::runtime(format!("expected a string for {field}")));
    };
    Ok(s.to_str()?.to_owned())
}

impl Filter {
    fn parse(options: Table, registration: bool) -> Result<Self> {
        let mut filter = Self::default();
        for item in options.pairs::<Value, Value>() {
            let (key, value) = item?;
            let key = text(key, "service option")?;
            let value = text(value, &key)?;
            match key.as_str() {
                "id" if !registration && !value.is_empty() => filter.id = Some(value),
                "identity" if !registration && !value.is_empty() => filter.identity = Some(value),
                "entry" if ServiceDeclaration::valid_entry(&value) => filter.entry = Some(value),
                "protocol" if ServiceDeclaration::valid_protocol(&value) => {
                    filter.protocol = Some(value)
                }
                _ => return Err(Error::runtime(format!("invalid service option: {key}"))),
            }
        }
        Ok(filter)
    }
}

fn entry(lua: &Lua, service: &ServiceDeclaration) -> Result<Table> {
    let t = lua.create_table()?;
    t.set("entry", service.entry.as_ref())?;
    t.set("protocol", service.protocol.as_deref())?;
    Ok(t)
}

impl Snapshot {
    fn table(&self, lua: &Lua) -> Result<Table> {
        let snapshot = lua.create_table()?;
        snapshot.set("scanning", self.scanning)?;
        let plugins = lua.create_table_with_capacity(self.plugins.len(), 0)?;
        for row in &self.plugins {
            let p = &row.plugin;
            let plugin = lua.create_table()?;
            plugin.set("id", p.id.as_str())?;
            plugin.set("identity", p.identity.as_str())?;
            plugin.set("name", p.name.as_str())?;
            plugin.set("version", p.version.as_str())?;
            plugin.set("enabled", p.enabled)?;
            plugin.set("runtime", p.runtime)?;
            plugin.set("generation", p.generation.map(Token))?;
            let declared = lua.create_table_with_capacity(p.declared.len(), 0)?;
            for d in p.declared.iter() {
                declared.raw_push(entry(lua, d)?)?;
            }
            let registered = lua.create_table_with_capacity(row.registered.len(), 0)?;
            for r in &row.registered {
                let t = entry(lua, &r.service)?;
                t.set("instance", Token(r.instance))?;
                registered.raw_push(t)?;
            }
            plugin.set("declared", declared)?;
            plugin.set("registered", registered)?;
            plugins.raw_push(plugin)?;
        }
        snapshot.set("plugins", plugins)?;
        Ok(snapshot)
    }
}

impl Services {
    pub(crate) fn install(
        lua: &Lua,
        preload: &Table,
        out: &Sender,
        spec: &PluginSpec,
    ) -> Result<Rc<Self>> {
        let services = Rc::new(Self {
            hub: out.services.clone(),
            generation: out.state.handle,
            identity: spec.notification_key(),
            declared: spec.services.clone(),
            next: Cell::new(0),
            watches: RefCell::default(),
            handlers: RefCell::default(),
            links: RefCell::default(),
            pending: RefCell::default(),
            deferred: RefCell::default(),
            listeners: RefCell::default(),
        });
        let loader = services.clone();
        preload.set(
            "island.services",
            lua.create_function(move |lua, ()| loader.module(lua))?,
        )?;
        Ok(services)
    }

    fn serial(&self) -> Result<u64> {
        let next = self
            .next
            .get()
            .checked_add(1)
            .ok_or_else(|| Error::runtime("service handles exhausted"))?;
        self.next.set(next);
        Ok(next)
    }

    fn module(self: &Rc<Self>, lua: &Lua) -> Result<Table> {
        let module = lua.create_table()?;
        module.set("identity", self.identity.as_str())?;
        let services = self.clone();
        module.set(
            "bind",
            lua.create_function(
                move |lua, (target, lost): (AnyUserData, Option<Function>)| {
                    let instance = target.borrow::<Token<Instance>>()?.0;
                    services.bind(lua, instance, lost)
                },
            )?,
        )?;
        let services = self.clone();
        module.set(
            "snapshot",
            lua.create_function(move |lua, options: Option<Table>| {
                let filter = options
                    .map(|t| Filter::parse(t, false))
                    .transpose()?
                    .unwrap_or_default();
                services
                    .hub
                    .update(|r| r.snapshot(services.generation, &filter))
                    .ok_or_else(|| Error::runtime("retired"))?
                    .table(lua)
            })?,
        )?;
        let services = self.clone();
        module.set(
            "register",
            lua.create_function(move |lua, (options, handler): (Table, Function)| {
                services.register(lua, options, handler)
            })?,
        )?;
        let services = self.clone();
        module.set(
            "watch",
            lua.create_function(move |lua, (options, callback): (Table, Function)| {
                services.watch(lua, Filter::parse(options, false)?, callback)
            })?,
        )?;
        Ok(module)
    }

    fn register(self: &Rc<Self>, lua: &Lua, options: Table, handler: Function) -> Result<Table> {
        let filter = Filter::parse(options, true)?;
        let name = filter
            .entry
            .ok_or_else(|| Error::runtime("missing service entry"))?;
        let declared = self
            .declared
            .iter()
            .find(|s| *s.entry == name)
            .and_then(|s| s.protocol.clone());
        let protocol = filter.protocol.map(Arc::<str>::from);
        if declared.is_some() && protocol.is_some() && declared != protocol {
            return Err(Error::runtime("service protocol differs from Header"));
        }
        let service = ServiceDeclaration {
            entry: name.clone().into(),
            protocol: protocol.or(declared),
        };
        let instance = Instance {
            owner: self.generation,
            serial: self.serial()?,
        };
        let handle = lua.create_table()?;
        let local = self.clone();
        handle.set(
            "notify",
            lua.create_function(move |lua, (_, topic, data): (Table, Value, Value)| {
                local.notify(lua, instance, topic, data)
            })?,
        )?;
        let local = self.clone();
        handle.set(
            "cancel",
            lua.create_function(move |_, ()| {
                if local
                    .handlers
                    .borrow_mut()
                    .remove(&instance.serial)
                    .is_none()
                {
                    return Ok(false);
                }
                Ok(local.hub.update(|r| r.unregister(instance, &name)))
            })?,
        )?;
        self.hub
            .update(|r| r.register(instance, service))
            .map_err(Error::runtime)?;
        self.handlers.borrow_mut().insert(instance.serial, handler);
        Ok(handle)
    }

    fn watch(self: &Rc<Self>, lua: &Lua, filter: Filter, callback: Function) -> Result<Table> {
        let id = self.serial()?;
        let handle = lua.create_table()?;
        let local = self.clone();
        handle.set(
            "cancel",
            lua.create_function(move |_, ()| {
                let mut watches = local.watches.borrow_mut();
                let removed = watches.remove(&id).is_some();
                if removed && watches.is_empty() {
                    local.hub.update(|r| {
                        if let Some(peer) = r.peers.get_mut(&local.generation) {
                            peer.watching = false;
                            peer.dirty = false;
                        }
                    });
                }
                Ok(removed)
            })?,
        )?;
        if self.watches.borrow().len() >= 64 {
            return Err(Error::runtime("too many service watches"));
        }
        self.hub.update(|r| -> Result<()> {
            let peer = r
                .peers
                .get_mut(&self.generation)
                .ok_or_else(|| Error::runtime("retired"))?;
            peer.watching = true;
            if !r.scanning && peer.ready && !peer.dirty {
                peer.dirty = true;
                r.wakes.insert(self.generation, peer.state.clone());
            }
            Ok(())
        })?;
        self.watches.borrow_mut().insert(
            id,
            Watch {
                filter,
                callback,
                last: None,
            },
        );
        Ok(handle)
    }

    pub(crate) fn pending(&self) -> Vec<Job> {
        let (mut jobs, dirty) = self.hub.update(|r| {
            let dirty = r
                .peers
                .get_mut(&self.generation)
                .is_some_and(|p| std::mem::take(&mut p.dirty));
            let mut jobs = r.call_jobs(self.generation);
            if let Some(peer) = r.peers.get(&self.generation) {
                jobs.extend((0..peer.notices.len()).map(|_| Job::Notice));
            }
            (jobs, dirty)
        });
        if dirty {
            jobs.extend(self.watches.borrow().keys().copied().map(Job::Watch));
        }
        jobs
    }

    pub(crate) fn dispatch(self: &Rc<Self>, lua: &Lua, job: Job) -> Result<()> {
        // Lua 可以用收到的原文抛错。日志和横幅只暴露失败位置，原生异常仍由消息泵停代。
        let failure = match job {
            Job::Watch(_) => "服务目录回调失败",
            Job::Request(_) => "服务请求处理失败",
            Job::Cancelled(_) => "服务取消回调失败",
            Job::Done(_) => "服务答复回调失败",
            Job::Lost(_) => "服务失效回调失败",
            Job::Notice => "服务通知回调失败",
        };
        match self.run(lua, job) {
            Err(e) if !crate::pump::native_exception(&e) => Err(Error::runtime(failure)),
            result => result,
        }
    }

    fn run(self: &Rc<Self>, lua: &Lua, job: Job) -> Result<()> {
        match job {
            Job::Request(id) => self.request(lua, id),
            Job::Cancelled(id) => self.cancelled(id),
            Job::Done(id) => self.done(lua, id),
            Job::Lost(id) => self.lost(id),
            Job::Notice => self.notice(lua),
            Job::Watch(id) => {
                let mut watches = self.watches.borrow_mut();
                let Some(watch) = watches.get_mut(&id) else {
                    return Ok(());
                };
                let Some(snapshot) = self
                    .hub
                    .update(|r| r.snapshot(self.generation, &watch.filter))
                else {
                    return Ok(());
                };
                if snapshot.scanning || watch.last.as_ref() == Some(&snapshot) {
                    return Ok(());
                }
                let callback = watch.callback.clone();
                drop(watches);
                let table = snapshot.table(lua)?;
                let mut watches = self.watches.borrow_mut();
                let Some(watch) = watches.get_mut(&id) else {
                    return Ok(());
                };
                watch.last = Some(snapshot);
                drop(watches);
                callback.call(table)
            }
        }
    }
}
