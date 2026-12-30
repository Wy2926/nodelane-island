use super::{Services, Token, text};
use crate::{
    ServiceDeclaration,
    mailbox::wait_ms,
    services::{
        Instance,
        calls::{Delivery, MAX_BYTES, Outcome, RequestId},
    },
};
use mlua::{Error, Function, Lua, Result, Table, Value};
use std::{
    cell::Cell,
    rc::Rc,
    time::{Duration, Instant},
};

pub(super) struct Link {
    handle: Table,
    lost: Option<Function>,
}

pub(super) struct Pending {
    link: u64,
    deadline: Instant,
    done: Function,
}

pub(super) struct Deferred {
    deadline: Instant,
    on_cancel: Option<Function>,
}

fn timeout(options: Table) -> Result<Duration> {
    let mut ms = 5000;
    for item in options.pairs::<Value, Value>() {
        let (key, value) = item?;
        if text(key, "call option")? != "timeout_ms" {
            return Err(Error::runtime("unknown service call option"));
        }
        match value {
            Value::Integer(n @ 1..=60000) => ms = n as u64,
            _ => return Err(Error::runtime("timeout_ms must be an integer in 1..60000")),
        }
    }
    Ok(Duration::from_millis(ms))
}

pub(super) fn label(value: Value, field: &str) -> Result<String> {
    let value = text(value, field)?;
    if !ServiceDeclaration::valid_protocol(&value) {
        return Err(Error::runtime(format!("invalid service {field}")));
    }
    Ok(value)
}

pub(super) fn bytes(value: Value) -> Result<Option<Vec<u8>>> {
    let Value::String(data) = value else {
        return Err(Error::runtime("expected a service payload string"));
    };
    let bytes = data.as_bytes();
    Ok((bytes.len() <= MAX_BYTES).then(|| bytes.to_vec()))
}

impl Services {
    fn request_id(&self, serial: u64) -> RequestId {
        RequestId {
            caller: self.generation,
            serial,
        }
    }

    pub(super) fn bind(
        self: &Rc<Self>,
        lua: &Lua,
        target: Instance,
        lost: Option<Function>,
    ) -> Result<(Option<Table>, Option<&'static str>)> {
        let id = self.serial()?;
        let handle = lua.create_table()?;
        handle.set("instance", Token(target))?;
        let local = self.clone();
        handle.set(
            "close",
            lua.create_function(move |_, ()| Ok(local.close(id).is_some()))?,
        )?;
        let local = self.clone();
        handle.set("call", lua.create_function(move |lua, (_, op, payload, options, done): (Table, Value, Value, Table, Function)| {
            local.call(lua, id, op, payload, options, done)
        })?)?;
        let local = self.clone();
        handle.set(
            "subscribe",
            lua.create_function(move |lua, (_, topic, callback): (Table, Value, Function)| {
                local.subscribe(lua, id, topic, callback)
            })?,
        )?;
        if let Err(err) = self.hub.update(|r| r.bind(self.generation, id, target)) {
            return Ok((None, Some(err)));
        }
        self.links.borrow_mut().insert(
            id,
            Link {
                handle: handle.clone(),
                lost,
            },
        );
        Ok((Some(handle), None))
    }

    fn close(&self, id: u64) -> Option<Link> {
        if !self.hub.update(|r| r.close(self.generation, id)) {
            return None;
        }
        self.pending.borrow_mut().retain(|_, call| call.link != id);
        self.listeners
            .borrow_mut()
            .retain(|_, listener| listener.link != id);
        self.links.borrow_mut().remove(&id)
    }

    pub(super) fn lost(&self, id: u64) -> Result<()> {
        if let Some(link) = self.close(id)
            && let Some(callback) = link.lost
        {
            callback.call::<()>((link.handle, "unavailable"))?;
        }
        Ok(())
    }

    fn call(
        self: &Rc<Self>,
        lua: &Lua,
        link: u64,
        operation: Value,
        payload: Value,
        options: Table,
        done: Function,
    ) -> Result<(Option<Table>, Option<&'static str>)> {
        let operation = label(operation, "operation")?;
        let duration = timeout(options)?;
        let Some(payload) = bytes(payload)? else {
            return Ok((None, Some("too_large")));
        };
        let id = self.request_id(self.serial()?);
        let handle = lua.create_table()?;
        let local = self.clone();
        handle.set(
            "cancel",
            lua.create_function(move |_, ()| {
                if local.hub.update(|r| r.cancel(id)) {
                    local.pending.borrow_mut().remove(&id.serial);
                    return Ok(true);
                }
                Ok(false)
            })?,
        )?;
        let deadline = Instant::now() + duration;
        if let Err(err) = self
            .hub
            .update(|r| r.request(id, link, operation, payload, deadline))
        {
            return Ok((None, Some(err)));
        }
        self.pending.borrow_mut().insert(
            id.serial,
            Pending {
                link,
                deadline,
                done,
            },
        );
        Ok((Some(handle), None))
    }

    fn deadline(&self) -> Option<Instant> {
        self.pending
            .borrow()
            .values()
            .map(|call| call.deadline)
            .chain(self.deferred.borrow().values().map(|reply| reply.deadline))
            .min()
    }

    // 共用原有消息泵等待。任一端卡住时，另一端仍能按截止时间释放请求。
    pub(crate) fn wait_ms(&self, other: u32) -> u32 {
        self.deadline().map_or(other, |at| {
            other.min(wait_ms(at.saturating_duration_since(Instant::now())))
        })
    }

    pub(crate) fn expire(&self) {
        let Some(at) = self.deadline() else { return };
        let now = Instant::now();
        if at > now {
            return;
        }
        let live = self.hub.update(|r| {
            if !r.peers.contains_key(&self.generation) {
                return false;
            }
            for (&serial, call) in self.pending.borrow().iter() {
                if call.deadline <= now {
                    r.expire(self.request_id(serial));
                }
            }
            for (&id, reply) in self.deferred.borrow().iter() {
                if reply.deadline <= now {
                    r.expire(id);
                }
            }
            true
        });
        if !live {
            // 服务退役可能先于收件箱关闭。没有回调再清理截止时间，不能反复零等待。
            self.pending.borrow_mut().clear();
            self.deferred.borrow_mut().clear();
        }
    }

    pub(super) fn done(&self, lua: &Lua, serial: u64) -> Result<()> {
        let Some(outcome) = self.hub.update(|r| r.take_done(self.request_id(serial))) else {
            return Ok(());
        };
        let Some(call) = self.pending.borrow_mut().remove(&serial) else {
            return Ok(());
        };
        match outcome {
            Ok(data) => call.done.call((lua.create_string(&data)?, Value::Nil)),
            Err(error) => call.done.call((Value::Nil, error)),
        }
    }

    pub(super) fn cancelled(&self, id: RequestId) -> Result<()> {
        if self.hub.update(|r| r.release_incoming(self.generation, id)) {
            let reply = self.deferred.borrow_mut().remove(&id);
            if let Some(callback) = reply.and_then(|r| r.on_cancel) {
                callback.call::<()>(())?;
            }
        }
        Ok(())
    }

    fn answer(&self, id: RequestId, result: Outcome) -> bool {
        if !self.hub.update(|r| r.answer(self.generation, id, result)) {
            return false;
        }
        self.deferred.borrow_mut().remove(&id);
        true
    }

    pub(super) fn request(self: &Rc<Self>, lua: &Lua, id: RequestId) -> Result<()> {
        let Some(delivery) = self.hub.update(|r| r.claim(self.generation, id)) else {
            return Ok(());
        };
        match self.handle(lua, id, delivery) {
            Ok(Some(result)) => {
                self.answer(id, result);
            }
            Ok(None) => (),
            Err(error) => {
                // 错误详情由本插件的诊断路径处理，不把堆栈传给另一代 Lua。
                self.answer(id, Err("handler_error"));
                return Err(error);
            }
        }
        Ok(())
    }

    fn handle(
        self: &Rc<Self>,
        lua: &Lua,
        id: RequestId,
        delivery: Delivery,
    ) -> Result<Option<Outcome>> {
        let req = lua.create_table()?;
        req.set("peer", delivery.peer)?;
        req.set("operation", delivery.operation)?;
        req.set("payload", lua.create_string(&delivery.payload)?)?;
        req.set(
            "remaining_ms",
            lua.create_function(move |_, ()| {
                Ok(wait_ms(
                    delivery.deadline.saturating_duration_since(Instant::now()),
                ))
            })?,
        )?;

        #[derive(Clone, Copy, PartialEq)]
        enum Scope {
            Open,
            Deferred,
            Returned,
        }
        let scope = Rc::new(Cell::new(Scope::Open));
        let active = scope.clone();
        let local = self.clone();
        req.set(
            "defer",
            lua.create_function(move |lua, (_, cancel): (Table, Option<Function>)| {
                if active.replace(Scope::Deferred) != Scope::Open {
                    return Err(Error::runtime(
                        "defer is only valid once inside a service handler",
                    ));
                }
                let reply = lua.create_table()?;
                let sender = local.clone();
                reply.set(
                    "send",
                    lua.create_function(move |_, (_, payload): (Table, Value)| {
                        let Some(data) = bytes(payload)? else {
                            return Ok((false, Some("too_large")));
                        };
                        if sender.answer(id, Ok(data)) {
                            Ok((true, None))
                        } else {
                            Ok((false, Some("closed")))
                        }
                    })?,
                )?;
                local.deferred.borrow_mut().insert(
                    id,
                    Deferred {
                        deadline: delivery.deadline,
                        on_cancel: cancel,
                    },
                );
                Ok(reply)
            })?,
        )?;
        let Some(handler) = self.handlers.borrow().get(&delivery.handler).cloned() else {
            return Ok(Some(Err("unavailable")));
        };
        let result = handler.call::<mlua::MultiValue>(req);
        let deferred = scope.replace(Scope::Returned) == Scope::Deferred;
        let mut values = result?;
        if deferred {
            if !values.is_empty() {
                return Err(Error::runtime("cannot return values after defer"));
            }
            return Ok(None);
        }
        if values.len() != 1 {
            return Err(Error::runtime("expected exactly one service response"));
        }
        let value = values.pop_front().expect("one service response");
        Ok(Some(bytes(value)?.ok_or("response_too_large")))
    }
}
