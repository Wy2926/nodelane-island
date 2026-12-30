//! 普通通知只投递给当前订阅。单独限额，不能挤掉请求或目录观察的唤醒。
use super::{Instance, Registry};
use std::{
    collections::{BTreeMap, VecDeque},
    sync::Arc,
};

pub(super) const MAX_LISTENERS: usize = 64;
const MAX_QUEUED: usize = 64;

#[derive(Default)]
pub(super) struct Notices {
    listeners: BTreeMap<u64, Subscription>,
    queue: VecDeque<(u64, Arc<Vec<u8>>)>,
}

struct Subscription {
    link: u64,
    target: Instance,
    topic: String,
}

impl Notices {
    pub(super) fn len(&self) -> usize {
        self.queue.len()
    }

    pub(super) fn pop(&mut self) -> Option<(u64, Arc<Vec<u8>>)> {
        self.queue.pop_front()
    }

    pub(super) fn cancel(&mut self, id: u64) -> bool {
        if self.listeners.remove(&id).is_none() {
            return false;
        }
        self.queue.retain(|(listener, _)| *listener != id);
        true
    }

    pub(super) fn close(&mut self, link: u64) {
        self.listeners.retain(|_, s| s.link != link);
        self.queue.retain(|(id, _)| self.listeners.contains_key(id));
    }
}

impl Registry {
    pub(super) fn subscribe(
        &mut self,
        generation: u64,
        link: u64,
        id: u64,
        topic: String,
    ) -> Result<(), &'static str> {
        let target = self.target(generation, link)?;
        let listeners = &mut self
            .peers
            .get_mut(&generation)
            .expect("live link")
            .notices
            .listeners;
        if listeners.len() >= MAX_LISTENERS {
            return Err("busy");
        }
        listeners.insert(
            id,
            Subscription {
                link,
                target,
                topic,
            },
        );
        Ok(())
    }

    pub(super) fn notify(
        &mut self,
        instance: Instance,
        topic: &str,
        payload: Arc<Vec<u8>>,
    ) -> Result<(usize, usize), &'static str> {
        if !self.available(instance) {
            return Err("unavailable");
        }
        let mut accepted = 0;
        let mut dropped = 0;
        for (&generation, peer) in &mut self.peers {
            let notices = &mut peer.notices;
            let before = notices.queue.len();
            for (&id, sub) in &notices.listeners {
                if sub.target != instance || sub.topic != topic {
                    continue;
                }
                if notices.queue.len() >= MAX_QUEUED {
                    dropped += 1;
                    continue;
                }
                notices.queue.push_back((id, payload.clone()));
                accepted += 1;
            }
            // 非空队列也可能正在消费本批预算。下一次唤醒由邮箱合并。
            if notices.queue.len() != before {
                self.wakes.insert(generation, peer.state.clone());
            }
        }
        Ok((accepted, dropped))
    }
}
