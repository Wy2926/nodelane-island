//! 请求只在调用方占一个槽，提供方保存索引。取消、退役、超时与答复在同一把目录锁下决出结果。
use super::{Instance, Job, Registry};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Instant,
};

const MAX_LINKS: usize = 64;
const MAX_PENDING: usize = 64;
pub(super) const MAX_BYTES: usize = 64 * 1024;
pub(super) type Outcome = Result<Vec<u8>, &'static str>;

#[derive(Default)]
pub(super) struct Calls {
    links: BTreeMap<u64, Link>,
    outgoing: BTreeMap<u64, Call>,
    incoming: BTreeSet<RequestId>,
}

struct Link {
    target: Instance,
    lost: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct RequestId {
    pub(super) caller: u64,
    pub(super) serial: u64,
}

struct Call {
    link: u64,
    target: Instance,
    deadline: Instant,
    phase: Phase,
}

enum Phase {
    Queued(String, Vec<u8>),
    Handling,
    Done(Outcome),
}

pub(super) struct Delivery {
    pub(super) handler: u64,
    pub(super) peer: String,
    pub(super) operation: String,
    pub(super) payload: Vec<u8>,
    pub(super) deadline: Instant,
}

#[derive(Clone, Copy)]
enum Stop {
    Cancel,
    Timeout,
    Unavailable,
}

impl Registry {
    fn wake(&mut self, generation: u64) {
        if let Some(peer) = self.peers.get(&generation) {
            self.wakes.insert(generation, peer.state.clone());
        }
    }

    pub(super) fn bind(
        &mut self,
        caller: u64,
        link: u64,
        target: Instance,
    ) -> Result<(), &'static str> {
        let available = self
            .peers
            .get(&target.owner)
            .is_some_and(|peer| peer.ready && peer.entries.values().any(|r| r.instance == target));
        if !available {
            return Err("unavailable");
        }
        let links = &mut self.peers.get_mut(&caller).ok_or("retired")?.calls.links;
        if links.len() >= MAX_LINKS {
            return Err("busy");
        }
        links.insert(
            link,
            Link {
                target,
                lost: false,
            },
        );
        Ok(())
    }

    pub(super) fn target(&self, generation: u64, link: u64) -> Result<Instance, &'static str> {
        let peer = self.peers.get(&generation).ok_or("retired")?;
        let link = peer.calls.links.get(&link).ok_or("closed")?;
        if link.lost {
            return Err("unavailable");
        }
        Ok(link.target)
    }

    pub(super) fn request(
        &mut self,
        id: RequestId,
        link: u64,
        operation: String,
        payload: Vec<u8>,
        deadline: Instant,
    ) -> Result<(), &'static str> {
        let target = self.target(id.caller, link)?;
        if self.peers[&id.caller].calls.outgoing.len() >= MAX_PENDING {
            return Err("busy");
        }
        let receiver = self.peers.get_mut(&target.owner).ok_or("unavailable")?;
        if receiver.calls.incoming.len() >= MAX_PENDING {
            return Err("busy");
        }
        receiver.calls.incoming.insert(id);
        self.peers
            .get_mut(&id.caller)
            .expect("live link")
            .calls
            .outgoing
            .insert(
                id.serial,
                Call {
                    link,
                    target,
                    deadline,
                    phase: Phase::Queued(operation, payload),
                },
            );
        self.wake(target.owner);
        Ok(())
    }

    fn call(&self, id: RequestId) -> Option<&Call> {
        self.peers.get(&id.caller)?.calls.outgoing.get(&id.serial)
    }

    pub(super) fn jobs(&self, generation: u64) -> Vec<Job> {
        let Some(peer) = self.peers.get(&generation) else {
            return Vec::new();
        };
        let mut jobs = Vec::new();
        // 先结算本批已完成的请求，再通知失效。此后目录观察者可自行选择新的实例。
        for (&serial, call) in &peer.calls.outgoing {
            if matches!(call.phase, Phase::Done(_)) {
                jobs.push(Job::Done(serial));
            }
        }
        for (&serial, link) in &peer.calls.links {
            if link.lost {
                jobs.push(Job::Lost(serial));
            }
        }
        for &id in &peer.calls.incoming {
            match self.call(id).map(|c| &c.phase) {
                Some(Phase::Queued(..)) => jobs.push(Job::Request(id)),
                Some(Phase::Handling) => (),
                Some(Phase::Done(_)) | None => jobs.push(Job::Cancelled(id)),
            }
        }
        jobs
    }

    pub(super) fn claim(&mut self, generation: u64, id: RequestId) -> Option<Delivery> {
        let caller = self.peers.get_mut(&id.caller)?;
        let call = caller.calls.outgoing.get_mut(&id.serial)?;
        if call.target.owner != generation || !matches!(call.phase, Phase::Queued(..)) {
            return None;
        }
        if Instant::now() >= call.deadline {
            self.stop_request(id, Stop::Timeout);
            return None;
        }
        let Phase::Queued(operation, payload) = std::mem::replace(&mut call.phase, Phase::Handling)
        else {
            unreachable!("checked queued request")
        };
        Some(Delivery {
            handler: call.target.serial,
            peer: self.plugins[&caller.plugin].identity.clone(),
            operation,
            payload,
            deadline: call.deadline,
        })
    }

    pub(super) fn answer(&mut self, generation: u64, id: RequestId, outcome: Outcome) -> bool {
        let Some(call) = self
            .peers
            .get_mut(&id.caller)
            .and_then(|p| p.calls.outgoing.get_mut(&id.serial))
        else {
            return false;
        };
        if call.target.owner != generation || !matches!(call.phase, Phase::Handling) {
            return false;
        }
        if Instant::now() >= call.deadline {
            self.stop_request(id, Stop::Timeout);
            return false;
        }
        call.phase = Phase::Done(outcome);
        self.release_incoming(generation, id);
        self.wake(id.caller);
        true
    }

    pub(super) fn release_incoming(&mut self, generation: u64, id: RequestId) -> bool {
        self.peers
            .get_mut(&generation)
            .is_some_and(|p| p.calls.incoming.remove(&id))
    }

    pub(super) fn take_done(&mut self, id: RequestId) -> Option<Outcome> {
        let calls = &mut self.peers.get_mut(&id.caller)?.calls.outgoing;
        if !matches!(calls.get(&id.serial)?.phase, Phase::Done(_)) {
            return None;
        }
        let Phase::Done(outcome) = calls.remove(&id.serial)?.phase else {
            unreachable!("checked completed request")
        };
        Some(outcome)
    }

    fn stop_request(&mut self, id: RequestId, reason: Stop) -> bool {
        let Some(peer) = self.peers.get_mut(&id.caller) else {
            return false;
        };
        let Some(call) = peer.calls.outgoing.get_mut(&id.serial) else {
            return false;
        };
        let target = call.target.owner;
        let handling = matches!(call.phase, Phase::Handling);
        let done = matches!(call.phase, Phase::Done(_));
        if matches!(reason, Stop::Cancel) {
            // 主动取消也可丢弃已到达但尚未回调的结果。
            peer.calls.outgoing.remove(&id.serial);
        } else if done {
            return false;
        } else {
            let error = match (reason, handling) {
                (Stop::Timeout, false) => "timeout",
                (Stop::Timeout, true) => "timeout_unknown",
                (Stop::Unavailable, false) => "unavailable",
                (Stop::Unavailable, true) => "unavailable_unknown",
                (Stop::Cancel, _) => unreachable!("explicit cancellation"),
            };
            call.phase = Phase::Done(Err(error));
            self.wake(id.caller);
        }
        if handling {
            // 暂留索引直到提供方处理取消，限制慢插件积压的延迟答复回调数量。
            self.wake(target);
        } else if !done {
            self.release_incoming(target, id);
        }
        true
    }

    pub(super) fn cancel(&mut self, id: RequestId) -> bool {
        self.stop_request(id, Stop::Cancel)
    }

    pub(super) fn expire(&mut self, id: RequestId) {
        if self
            .call(id)
            .is_some_and(|call| Instant::now() >= call.deadline)
        {
            self.stop_request(id, Stop::Timeout);
        }
    }

    pub(super) fn close(&mut self, caller: u64, link: u64) -> bool {
        let Some(peer) = self.peers.get_mut(&caller) else {
            return false;
        };
        if peer.calls.links.remove(&link).is_none() {
            return false;
        }
        let calls: Vec<_> = peer
            .calls
            .outgoing
            .iter()
            .filter_map(|(&id, call)| (call.link == link).then_some(id))
            .collect();
        for serial in calls {
            self.cancel(RequestId { caller, serial });
        }
        true
    }

    pub(super) fn invalidate(&mut self, owner: u64, serial: Option<u64>) {
        let matches =
            |target: Instance| target.owner == owner && serial.is_none_or(|s| target.serial == s);
        let mut interrupted = Vec::new();
        for (&caller, peer) in &mut self.peers {
            let mut lost = false;
            for link in peer.calls.links.values_mut() {
                if !link.lost && matches(link.target) {
                    link.lost = true;
                    lost = true;
                }
            }
            if lost {
                self.wakes.insert(caller, peer.state.clone());
                for (&serial, call) in &peer.calls.outgoing {
                    if matches(call.target) {
                        interrupted.push(RequestId { caller, serial });
                    }
                }
            }
        }
        for id in interrupted {
            self.stop_request(id, Stop::Unavailable);
        }
    }

    pub(super) fn disconnect(&mut self, caller: u64) -> bool {
        let Some(peer) = self.peers.get(&caller) else {
            return false;
        };
        let pending: Vec<_> = peer.calls.outgoing.keys().copied().collect();
        for serial in pending {
            self.cancel(RequestId { caller, serial });
        }
        self.invalidate(caller, None);
        self.peers.remove(&caller);
        self.wakes.remove(&caller);
        true
    }
}
