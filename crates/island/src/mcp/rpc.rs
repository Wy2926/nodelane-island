//! JSON-RPC 与 MCP 的协议映射。仅三个调用方法能进入插件。
use super::{
    Charge, JUNE, NOVEMBER, Packet, Reply, SESSION, Shared, empty,
    session::{Link, Ticket},
};
use hyper::{StatusCode as S, header::HeaderValue};
use island_script::{
    McpKind,
    mcp::{Entry, Failure, Output},
};
use serde_json::{Value, json};
use std::sync::Arc;

fn success(id: &Value, result: Value) -> Value {
    let mut reply = json!({"jsonrpc":"2.0","id":id});
    reply["result"] = result;
    reply
}

pub(super) fn error(id: &Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}

impl Shared {
    // 即使 ping 和错误也会回显任意长度的请求 ID，发送缓冲统一记账。
    pub(super) fn simple(&self, value: Value) -> Reply {
        Packet::encode(&value, Charge::new(&self.budget))
            .unwrap_or_else(|| empty(S::SERVICE_UNAVAILABLE))
    }

    fn invalid(&self, id: &Value) -> Reply {
        self.simple(error(id, -32602, "Invalid params"))
    }
}

fn initialize(shared: &Shared, id: &Value, params: &Value) -> Result<Reply, S> {
    let Some(requested) = params["protocolVersion"].as_str() else {
        return Ok(shared.invalid(id));
    };
    if !params["capabilities"].is_object()
        || !params["clientInfo"]["name"].is_string()
        || !params["clientInfo"]["version"].is_string()
    {
        return Ok(shared.invalid(id));
    }
    let version = if requested == JUNE { JUNE } else { NOVEMBER };
    let mut reply = shared.simple(success(
        id,
        json!({
            "protocolVersion":version,
            "capabilities":{"tools":{}, "resources":{}, "prompts":{}},
            "serverInfo":{"name":"island","version":env!("CARGO_PKG_VERSION")}
        }),
    ));
    // 握手也可能因发送预算不足失败。此时不占用名额，也不回收原有会话。
    if !reply.status().is_success() {
        return Ok(reply);
    }
    let session = shared.book.lock().expect("MCP sessions").create(version)?;
    reply.headers_mut().insert(
        SESSION,
        HeaderValue::from_str(&session).expect("hex session ID"),
    );
    Ok(reply)
}

fn list(shared: &Shared, method: &str, id: &Value, charge: Charge) -> Result<Reply, S> {
    let (kind, key) = match method {
        "tools/list" => (McpKind::Tool, "tools"),
        "prompts/list" => (McpKind::Prompt, "prompts"),
        "resources/list" => (McpKind::Resource, "resources"),
        "resources/templates/list" => {
            return Ok(shared.simple(success(id, json!({"resourceTemplates":[]}))));
        }
        _ => unreachable!("MCP list method"),
    };
    let mut entries = shared.hub.entries();
    {
        let book = shared.book.lock().expect("MCP sessions");
        entries.retain(|e| e.declaration.kind == kind && book.allowed(e));
    }
    let mut items: Vec<_> = entries
        .iter()
        .map(|e| e.declaration.descriptor(&e.plugin))
        .collect();
    items.sort_unstable_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    let mut result = json!({});
    result[key] = Value::Array(items);
    Packet::encode(&success(id, result), charge).ok_or(S::SERVICE_UNAVAILABLE)
}

fn matches_target(entry: &Entry, kind: McpKind, target: &str) -> bool {
    let d = &entry.declaration;
    d.kind == kind
        && if kind == McpKind::Resource {
            target == format!("island://plugins/{}/{}", entry.plugin, d.name)
        } else {
            target == format!("{}.{}", entry.plugin, d.name)
        }
}

pub(super) async fn process(
    shared: &Arc<Shared>,
    link: &Arc<Link>,
    session: Option<&str>,
    mut message: Value,
    charge: Charge,
) -> Result<Reply, S> {
    let id = message.get_mut("id").map(Value::take);
    let Some(method) = message.get_mut("method").map(Value::take) else {
        return Ok(shared.simple(error(&Value::Null, -32600, "Invalid Request")));
    };
    let mut params = message
        .get_mut("params")
        .map(Value::take)
        .unwrap_or_else(|| json!({}));
    if message["jsonrpc"] != "2.0"
        || !method.is_string()
        || id
            .as_ref()
            .is_some_and(|id| !id.is_string() && !id.is_i64() && !id.is_u64())
    {
        return Ok(shared.simple(error(&Value::Null, -32600, "Invalid Request")));
    }
    let method = method.as_str().expect("string method");
    let Some(id) = id else {
        if !params.is_object() || !method.starts_with("notifications/") {
            return Err(S::BAD_REQUEST);
        }
        shared.book.lock().expect("MCP sessions").notify(
            session.ok_or(S::BAD_REQUEST)?,
            method,
            &params,
        )?;
        return Err(S::ACCEPTED);
    };
    if method == "initialize" && session.is_none() {
        return initialize(shared, &id, &params);
    }
    let session = session.ok_or(S::BAD_REQUEST)?;
    let (version, ready) = shared.book.lock().expect("MCP sessions").state(session)?;
    if !params.is_object() {
        return Ok(shared.invalid(&id));
    }
    if method == "ping" {
        return Ok(shared.simple(success(&id, json!({}))));
    }
    if !ready || method == "initialize" {
        return Ok(shared.simple(error(&id, -32600, "Invalid session state")));
    }
    if !charge.available() {
        return Err(S::SERVICE_UNAVAILABLE);
    }
    let kind = match method {
        "tools/list" | "resources/list" | "resources/templates/list" | "prompts/list" => {
            if params.get("cursor").is_some() {
                return Ok(shared.invalid(&id));
            }
            return list(shared, method, &id, charge);
        }
        "tools/call" => McpKind::Tool,
        "resources/read" => McpKind::Resource,
        "prompts/get" => McpKind::Prompt,
        _ => return Ok(shared.simple(error(&id, -32601, "Method not found"))),
    };
    let resource = kind == McpKind::Resource;
    if params.get("task").is_some() || (resource && params.get("arguments").is_some()) {
        return Ok(shared.invalid(&id));
    }
    let args = params
        .get_mut("arguments")
        .map(Value::take)
        .unwrap_or_else(|| json!({}));
    let Some(target) = params[if resource { "uri" } else { "name" }].as_str() else {
        return Ok(shared.invalid(&id));
    };
    if !args.is_object() {
        return Ok(shared.invalid(&id));
    }
    let missing = || {
        if resource {
            shared.simple(error(&id, -32002, "Resource not found"))
        } else {
            shared.invalid(&id)
        }
    };
    let Some(entry) = shared
        .hub
        .entries()
        .into_iter()
        .find(|e| matches_target(e, kind, target))
    else {
        return Ok(missing());
    };
    let ticket = match Ticket::reserve(shared, link, session, &id, entry) {
        Ok(ticket) => ticket,
        Err(S::FORBIDDEN) => return Ok(missing()),
        Err(S::CONFLICT) => return Ok(shared.simple(error(&id, -32600, "Duplicate request ID"))),
        Err(S::SERVICE_UNAVAILABLE) => return Ok(shared.simple(failure(&id, kind, Failure::Busy))),
        Err(status) => return Err(status),
    };
    // 连接断开会丢弃 JoinHandle，已受理任务继续由会话管理，直到完成或显式失效。
    let task = tokio::spawn(dispatch(ticket, version, args, charge));
    tokio::select! {
        biased;
        // 显式取消后不再生成 JSON-RPC 答复。HTTP 仍可正常结束，避免客户端丢弃整个会话。
        () = link.cancelled.notified() => Err(S::ACCEPTED),
        result = task => result.map_err(|_| S::INTERNAL_SERVER_ERROR),
    }
}

async fn dispatch(ticket: Ticket, version: &str, args: Value, mut charge: Charge) -> Reply {
    let shared = ticket.shared.clone();
    let id = ticket.id.clone();
    let kind = ticket.entry.declaration.kind;
    let declaration = ticket.entry.declaration.clone();
    let checked =
        tokio::task::spawn_blocking(move || declaration.validate_input(&args).map(|()| args)).await;
    let result = match checked {
        Ok(Ok(args)) => match ticket.invoke(args).await {
            Err(Failure::InvalidArguments) if kind == McpKind::Tool => {
                Err("整数超出 Lua 可精确表示的范围".to_owned())
            }
            result => Ok(result),
        },
        Ok(Err(message)) => Err(message),
        Err(_) => Ok(Err(Failure::Unavailable)),
    };
    // 先计入答复，再进入序列化队列。等待工作线程也要占用入口预算。
    if let Ok(output) = &result
        && !charge.output(output)
    {
        return ticket
            .commit(None)
            .unwrap_or_else(|f| shared.simple(failure(&id, kind, f)));
    }
    let entry = ticket.entry.clone();
    let request = id.clone();
    let november = version == NOVEMBER;
    let encoded = tokio::task::spawn_blocking(move || {
        let value = match result {
            Ok(result) => match result {
                Ok(output) => encode(&entry, &request, output),
                Err(f) => failure(&request, kind, f),
            },
            Err(msg) if november && kind == McpKind::Tool => tool_error(&request, &msg),
            Err(msg) => error(&request, -32602, &msg),
        };
        Packet::encode(&value, charge)
    })
    .await
    .unwrap_or_default();
    ticket
        .commit(encoded)
        .unwrap_or_else(|f| shared.simple(failure(&id, kind, f)))
}

fn tool_error(id: &Value, message: &str) -> Value {
    success(
        id,
        json!({"isError":true,"content":[{"type":"text","text":message}]}),
    )
}

fn failure(id: &Value, kind: McpKind, failure: Failure) -> Value {
    let message = match failure {
        Failure::Rejected(msg) if kind == McpKind::Tool => return tool_error(id, &msg),
        Failure::NotFound if kind == McpKind::Resource => {
            return error(id, -32002, "Resource not found");
        }
        Failure::InvalidArguments if kind == McpKind::Prompt => {
            return error(id, -32602, "Invalid arguments");
        }
        Failure::Busy | Failure::Unavailable => "调用未执行",
        _ => "执行结果未知",
    };
    if kind == McpKind::Tool {
        tool_error(id, message)
    } else {
        error(id, -32603, message)
    }
}

fn encode(entry: &Entry, id: &Value, output: Output) -> Value {
    let d = &entry.declaration;
    let result = match (d.kind, output) {
        (McpKind::Tool, Output::Tool { text, structured })
            if d.validate_output(structured.as_ref()) =>
        {
            let mut content = vec![json!({"type":"text","text":text})];
            let mut result = json!({});
            if let Some(object) = structured {
                content.push(json!({"type":"text","text":object.to_string()}));
                result["structuredContent"] = object;
            }
            result["content"] = Value::Array(content);
            result
        }
        (McpKind::Resource, Output::Resource(text)) => {
            let descriptor = d.descriptor(&entry.plugin);
            json!({"contents":[{"uri":descriptor["uri"],"mimeType":descriptor["mimeType"],"text":text}]})
        }
        (McpKind::Prompt, Output::Prompt(messages)) => {
            let mut result = json!({});
            result["messages"] = Value::Array(
                messages
                    .into_iter()
                    .map(|(role, text)| json!({"role":role,"content":{"type":"text","text":text}}))
                    .collect(),
            );
            result
        }
        _ => return failure(id, d.kind, Failure::Internal),
    };
    success(id, result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::Server;

    #[test]
    fn unsuccessful_handshake_does_not_issue_a_session() {
        let server = Server::start(Arc::default(), 0, vec![b'x'; 32]).unwrap();
        let mut running = Charge::new(&server.shared.budget);
        assert!(running.receive(120 * 1024 * 1024));
        let id = Value::String("a".repeat(128 * 1024));
        let params = json!({"protocolVersion":NOVEMBER,"capabilities":{},"clientInfo":{"name":"test","version":"1"}});
        let failed = initialize(&server.shared, &id, &params).unwrap();
        assert_eq!(failed.status(), S::SERVICE_UNAVAILABLE);
        assert!(!failed.headers().contains_key(SESSION));
        drop(running);
        let accepted = initialize(&server.shared, &id, &params).unwrap();
        assert_eq!(accepted.status(), S::OK);
        assert!(accepted.headers().contains_key(SESSION));
    }
}
