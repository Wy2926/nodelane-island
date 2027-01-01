//! 只在本代消息泵持有 Lua 函数和延迟答复句柄。
use super::{
    Failure, Hub, Job, Outcome, Output,
    json::{JsonTables, array_len, text},
};
use crate::{McpKind, mailbox::Sender, pump::native_exception};
use mlua::{Error, Function, Lua, MultiValue, Result, Table, UserData, UserDataMethods, Value};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    rc::{Rc, Weak},
    sync::Arc,
};

pub(crate) struct Mcp {
    generation: u64,
    hub: Arc<Hub>,
    json: JsonTables,
    handlers: RefCell<BTreeMap<u64, (McpKind, Function)>>,
    cancellations: RefCell<BTreeMap<u64, Function>>,
}

struct Reply {
    owner: Weak<Mcp>,
    id: u64,
    kind: McpKind,
}

impl Drop for Reply {
    fn drop(&mut self) {
        // 最后一个 Lua 引用被回收，未提交的调用不能永久留在队列中。
        if let Some(owner) = self.owner.upgrade() {
            owner.answer(self.id, Err(Failure::Internal));
        }
    }
}

impl UserData for Reply {
    fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
        methods.add_method("send", |_, this, value: Value| {
            let closed = (false, Some("closed"));
            let Some(owner) = this.owner.upgrade() else {
                return Ok(closed);
            };
            if !owner.hub.handling(owner.generation, this.id) {
                return Ok(closed);
            }
            match owner.result(this.kind, value) {
                Ok(result) => Ok(if owner.answer(this.id, result) {
                    (true, None)
                } else {
                    closed
                }),
                Err(e) if native_exception(&e) => Err(e),
                Err(_) if owner.answer(this.id, Err(Failure::Internal)) => {
                    Err(Error::runtime("MCP 答复格式无效"))
                }
                Err(_) => Ok(closed),
            }
        });
    }
}

impl Mcp {
    pub(crate) fn install(lua: &Lua, island: &Table, out: &Sender) -> Result<Rc<Self>> {
        let module = lua.create_table()?;
        let mcp = Rc::new(Self {
            generation: out.state.handle,
            hub: out.mcp.clone(),
            json: JsonTables::install(lua, &module)?,
            handlers: RefCell::default(),
            cancellations: RefCell::default(),
        });
        let local = mcp.clone();
        module.set(
            "register",
            lua.create_function(move |lua, (name, handler): (Value, Function)| {
                local.register(lua, text(name)?, handler)
            })?,
        )?;
        island.set("mcp", module)?;
        Ok(mcp)
    }

    fn register(self: &Rc<Self>, lua: &Lua, name: String, handler: Function) -> Result<Table> {
        let handle = lua.create_table()?;
        let entry = self
            .hub
            .register(self.generation, &name)
            .map_err(Error::runtime)?;
        let local = self.clone();
        let registration = entry.clone();
        let cancel = lua.create_function(move |_, ()| {
            if !local.hub.unregister(&registration) {
                return Ok(false);
            }
            local.handlers.borrow_mut().remove(&registration.serial);
            Ok(true)
        });
        if let Err(error) = cancel.and_then(|f| handle.set("cancel", f)) {
            self.hub.unregister(&entry);
            return Err(error);
        }
        self.handlers
            .borrow_mut()
            .insert(entry.serial, (entry.declaration.kind, handler));
        Ok(handle)
    }

    pub(crate) fn pending(&self) -> Vec<u64> {
        self.hub.pending(self.generation)
    }

    pub(crate) fn dispatch(self: &Rc<Self>, lua: &Lua, id: u64) -> Result<()> {
        let result = match self.hub.claim(self.generation, id) {
            None => return Ok(()),
            Some(Job::Cleanup) => {
                let cancel = self.cancellations.borrow_mut().remove(&id);
                let result = cancel.map_or(Ok(()), |f| f.call::<()>(()));
                self.hub.cleaned(self.generation, id);
                result
            }
            Some(Job::Invoke(handler, args)) => self.invoke(lua, id, handler, args),
        };
        match result {
            // 普通异常只记固定诊断，不能覆盖已提交的结果。原生异常交给消息泵停代。
            Err(e) if !native_exception(&e) => {
                self.answer(id, Err(Failure::Internal));
                Err(Error::runtime("MCP 回调失败"))
            }
            result => result,
        }
    }

    fn answer(&self, id: u64, result: Outcome) -> bool {
        if !self.hub.answer(self.generation, id, result) {
            return false;
        }
        self.cancellations.borrow_mut().remove(&id);
        true
    }

    fn invoke(
        self: &Rc<Self>,
        lua: &Lua,
        id: u64,
        serial: u64,
        args: serde_json::Value,
    ) -> Result<()> {
        let (kind, handler) = self
            .handlers
            .borrow()
            .get(&serial)
            .cloned()
            .ok_or_else(|| Error::runtime("missing MCP handler"))?;
        let request = lua.create_table()?;
        request.set("arguments", self.json.decode(lua, args)?)?;
        #[derive(Clone, Copy, PartialEq)]
        enum Scope {
            Open,
            Deferred,
            Returned,
        }
        let scope = Rc::new(Cell::new(Scope::Open));
        let active = scope.clone();
        let local = self.clone();
        request.set(
            "defer",
            lua.create_function(move |lua, (_, cancel): (Table, Option<Function>)| {
                if active.get() != Scope::Open {
                    return Err(Error::runtime(
                        "defer is only valid once inside an MCP handler",
                    ));
                }
                active.set(Scope::Deferred);
                let reply = lua.create_userdata(Reply {
                    owner: Rc::downgrade(&local),
                    id,
                    kind,
                })?;
                if let Some(cancel) = cancel {
                    local.cancellations.borrow_mut().insert(id, cancel);
                }
                Ok(reply)
            })?,
        )?;
        let response = handler.call::<MultiValue>(request);
        let deferred = scope.replace(Scope::Returned) == Scope::Deferred;
        let mut values = response?;
        if deferred && values.is_empty() {
            return Ok(());
        }
        if deferred || values.len() != 1 {
            return Err(Error::runtime("expected exactly one MCP response"));
        }
        let result = self.result(kind, values.pop_front().expect("one MCP response"))?;
        self.answer(id, result);
        Ok(())
    }

    fn result(&self, kind: McpKind, value: Value) -> Result<Outcome> {
        let Value::Table(t) = value else {
            return Err(Error::runtime("expected MCP response table"));
        };
        Ok(match (kind, text(t.raw_get("kind")?)?.as_str()) {
            (McpKind::Tool, "tool") => Ok(Output::Tool {
                text: text(t.raw_get("text")?)?,
                structured: self.json.structured(t.raw_get("structured")?)?,
            }),
            (McpKind::Resource, "resource") => Ok(Output::Resource(text(t.raw_get("text")?)?)),
            (McpKind::Prompt, "prompt") => {
                let messages: Table = t.raw_get("messages")?;
                let len = array_len(&messages)?;
                let mut out = Vec::with_capacity(len);
                for i in 1..=len {
                    let message: Table = messages.raw_get(i)?;
                    let role = text(message.raw_get("role")?)?;
                    if !matches!(role.as_str(), "user" | "assistant") {
                        return Err(Error::runtime("invalid MCP message role"));
                    }
                    out.push((role, text(message.raw_get("text")?)?));
                }
                Ok(Output::Prompt(out))
            }
            (McpKind::Tool, "rejected") => Err(Failure::Rejected(text(t.raw_get("text")?)?)),
            (McpKind::Resource, "not_found") => Err(Failure::NotFound),
            (McpKind::Prompt, "invalid_arguments") => Err(Failure::InvalidArguments),
            (_, "internal") => Err(Failure::Internal),
            _ => return Err(Error::runtime("unexpected MCP response kind")),
        })
    }
}
