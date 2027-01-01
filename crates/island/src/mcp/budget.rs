//! 按入口合计请求、在途 JSON 和待发送缓冲。给控制消息保留余量，不按调用设字节数或期限。
use super::{CONNECTIONS, Reply, response};
use hyper::body::Bytes;
use island_script::mcp::{Failure, Output};
use serde_json::Value;
use std::{
    io::{self, Write},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

const TOTAL: usize = 256 * 1024 * 1024;
const WORK: usize = TOTAL - 16 * 1024 * 1024;

#[derive(Default)]
pub(super) struct Budget(AtomicUsize);

pub(super) struct Charge {
    budget: Arc<Budget>,
    size: usize,
}

fn weight(value: &Value) -> usize {
    size_of::<Value>()
        + match value {
            Value::String(s) => s.capacity(),
            Value::Array(a) => a.iter().map(weight).sum(),
            Value::Object(o) => o
                .iter()
                .map(|(k, v)| size_of::<String>() + k.capacity() + weight(v))
                .sum(),
            _ => 0,
        }
}

impl Charge {
    pub fn new(budget: &Arc<Budget>) -> Self {
        Self {
            budget: budget.clone(),
            size: 0,
        }
    }

    fn grow(&mut self, n: usize, limit: usize) -> bool {
        if self
            .budget
            .0
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |v| {
                v.checked_add(n).filter(|sum| *sum <= limit)
            })
            .is_err()
        {
            return false;
        }
        self.size += n;
        true
    }

    pub fn receive(&mut self, n: usize) -> bool {
        // 接收期间还需要一份解析空间。
        self.ingress(n.saturating_mul(2))
    }

    fn ingress(&mut self, n: usize) -> bool {
        // 读完前还不知道是否为控制消息。每连接只可临时借一份余量，大消息走普通总预算。
        let small = self.size.saturating_add(n) <= (TOTAL - WORK) / CONNECTIONS;
        self.grow(n, if small { TOTAL } else { WORK })
    }

    pub fn prepare(&mut self, data: &[u8]) -> bool {
        // 密集数组、对象展开后可能远大于正文。预估时跳过字符串中的标点，
        // 实际语法与嵌套检查仍由 serde_json 完成，解析后按真实值调整。
        let mut quoted = false;
        let mut bytes = data.iter();
        let mut extra = 0;
        while let Some(&b) = bytes.next() {
            match b {
                b'\\' if quoted => {
                    bytes.next();
                }
                b'"' => quoted = !quoted,
                b'[' | b'{' | b',' | b':' if !quoted => extra += 2 * size_of::<Value>(),
                _ => (),
            }
        }
        self.ingress(extra)
    }

    pub fn parsed(&mut self, value: &Value) -> bool {
        let size = weight(value);
        if size > self.size {
            return self.ingress(size - self.size);
        }
        self.budget.0.fetch_sub(self.size - size, Ordering::Relaxed);
        self.size = size;
        true
    }

    pub fn available(&self) -> bool {
        self.budget.0.load(Ordering::Relaxed) <= WORK
    }

    pub fn output(&mut self, result: &Result<Output, Failure>) -> bool {
        let n = match result {
            Ok(Output::Tool { text, structured }) => {
                text.capacity() + structured.as_ref().map_or(0, weight) * 2
            }
            Ok(Output::Resource(text)) | Err(Failure::Rejected(text)) => text.capacity(),
            Ok(Output::Prompt(messages)) => messages
                .iter()
                .map(|(r, s)| r.capacity() + s.capacity() + size_of::<(String, String)>())
                .sum(),
            Err(_) => 0,
        };
        self.grow(n, WORK)
    }
}

impl Drop for Charge {
    fn drop(&mut self) {
        self.budget.0.fetch_sub(self.size, Ordering::Relaxed);
    }
}

pub(super) struct Packet {
    data: Vec<u8>,
    charge: Charge,
}

impl Packet {
    pub fn encode(value: &Value, charge: Charge) -> Option<Reply> {
        let mut packet = Self {
            data: vec![],
            charge,
        };
        serde_json::to_writer(&mut packet, value).ok()?;
        Some(response(Bytes::from_owner(packet)))
    }
}

impl AsRef<[u8]> for Packet {
    fn as_ref(&self) -> &[u8] {
        &self.data
    }
}

impl Write for Packet {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.data.len() + buf.len() > self.data.capacity() {
            let add = self.data.capacity().max(256).max(buf.len());
            if !self.charge.ingress(add) {
                return Err(io::ErrorKind::OutOfMemory.into());
            }
            self.data
                .try_reserve_exact(add)
                .map_err(|_| io::ErrorKind::OutOfMemory)?;
        }
        self.data.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinary_work_leaves_room_to_parse_cancellation() {
        let budget = Arc::new(Budget::default());
        let mut work = Charge::new(&budget);
        assert!(work.grow(WORK, WORK));
        let mut receipt = Charge::new(&budget);
        assert!(!receipt.receive(256 * 1024));
        let cancel =
            br#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":9}}"#;
        assert!(receipt.receive(cancel.len()));
        assert!(receipt.prepare(cancel));
        assert!(receipt.parsed(&serde_json::from_slice(cancel).unwrap()));
        assert!(!receipt.available());
        assert!(!work.output(&Ok(Output::Resource("text".into()))));
        drop(work);
        assert!(receipt.available());
        drop(receipt);
        assert_eq!(budget.0.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn account_for_expansion_before_allocating_json_and_release_after_sending() {
        let budget = Arc::new(Budget::default());
        let mut other = Charge::new(&budget);
        assert!(other.grow(WORK - 100_000, WORK));
        let mut message = Charge::new(&budget);
        let data = "[0,1,2,3,4,5,6,7,8,9]".repeat(200);
        assert!(message.receive(data.len()));
        assert!(!message.prepare(data.as_bytes()));
        drop(other);
        let reply = Packet::encode(&Value::String("x".repeat(256 * 1024)), message).unwrap();
        assert!(budget.0.load(Ordering::Relaxed) >= 256 * 1024);
        drop(reply);
        assert_eq!(budget.0.load(Ordering::Relaxed), 0);
    }
}
