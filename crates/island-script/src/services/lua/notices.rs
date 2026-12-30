use super::{
    Services,
    calls::{bytes, label},
};
use crate::services::{Instance, notices::MAX_LISTENERS};
use mlua::{Function, IntoLua, Lua, Result, Table, Value};
use std::{rc::Rc, sync::Arc};

pub(super) struct Listener {
    pub(super) link: u64,
    callback: Function,
}

impl Services {
    pub(super) fn subscribe(
        self: &Rc<Self>,
        lua: &Lua,
        link: u64,
        topic: Value,
        callback: Function,
    ) -> Result<(Option<Table>, Option<&'static str>)> {
        let topic = label(topic, "topic")?;
        let id = self.serial()?;
        let handle = lua.create_table()?;
        let local = self.clone();
        handle.set(
            "cancel",
            lua.create_function(move |_, ()| {
                local.listeners.borrow_mut().remove(&id);
                Ok(local.hub.update(|r| {
                    r.peers
                        .get_mut(&local.generation)
                        .is_some_and(|p| p.notices.cancel(id))
                }))
            })?,
        )?;
        // 远端失效立即撤销路由，本地回调要到 Lost 分发时才释放，也计入限额。
        if self.listeners.borrow().len() >= MAX_LISTENERS {
            return Ok((None, Some("busy")));
        }
        if let Err(error) = self
            .hub
            .update(|r| r.subscribe(self.generation, link, id, topic))
        {
            return Ok((None, Some(error)));
        }
        self.listeners
            .borrow_mut()
            .insert(id, Listener { link, callback });
        Ok((Some(handle), None))
    }

    pub(super) fn notify(
        &self,
        lua: &Lua,
        instance: Instance,
        topic: Value,
        payload: Value,
    ) -> Result<(Option<usize>, Value)> {
        let topic = label(topic, "topic")?;
        let Some(data) = bytes(payload)? else {
            return Ok((None, "too_large".into_lua(lua)?));
        };
        let payload = Arc::new(data);
        match self.hub.update(|r| r.notify(instance, &topic, payload)) {
            Ok((accepted, dropped)) => Ok((Some(accepted), dropped.into_lua(lua)?)),
            Err(error) => Ok((None, error.into_lua(lua)?)),
        }
    }

    pub(super) fn notice(&self, lua: &Lua) -> Result<()> {
        // 仅在即将分发时出队，上一回调可取消本批剩余通知。
        let Some((id, data)) = self
            .hub
            .update(|r| r.peers.get_mut(&self.generation)?.notices.pop())
        else {
            return Ok(());
        };
        let payload = lua.create_string(data.as_slice())?;
        let callback = self
            .listeners
            .borrow()
            .get(&id)
            .map(|sub| sub.callback.clone());
        if let Some(callback) = callback {
            callback.call::<()>(payload)?;
        }
        Ok(())
    }
}
