//! 真实 TCP → 两个隔离会话 → 同一宿主的 Lua 消息泵。只用临时开发目录。
#![forbid(unsafe_code)]

use island::mcp::{Server, grant_key};
use island_script::{PluginRouter, Supervisor, mcp::Hub};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs,
    io::{Read, Write},
    net::TcpStream,
    process::Command,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

const TOKEN: &str = "local-integration-test-credential-0001";
const JUNE: &str = "2025-06-18";
const NOV: &str = "2025-11-25";

#[derive(Clone)]
struct Client {
    port: u16,
    session: String,
    token: &'static str,
}

struct Http {
    status: u16,
    headers: String,
    body: Value,
}

fn receive(mut stream: TcpStream) -> Http {
    let mut data = String::new();
    stream.read_to_string(&mut data).unwrap();
    let (headers, body) = data.split_once("\r\n\r\n").expect("HTTP response");
    Http {
        status: headers.split_whitespace().nth(1).unwrap().parse().unwrap(),
        headers: headers.to_owned(),
        body: if body.is_empty() {
            Value::Null
        } else {
            serde_json::from_str(body).unwrap()
        },
    }
}

impl Client {
    fn new(port: u16) -> Self {
        Self {
            port,
            session: String::new(),
            token: TOKEN,
        }
    }

    fn send(&self, method: &str, msg: Value, extra: &str) -> TcpStream {
        let mut s = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(25))).unwrap();
        let msg = if msg.is_null() {
            String::new()
        } else {
            msg.to_string()
        };
        let session = if self.session.is_empty() {
            String::new()
        } else {
            format!("Mcp-Session-Id: {}\r\n", self.session)
        };
        write!(s,"{method} /mcp HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n{session}{extra}Authorization: Bearer {}\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nContent-Length: {}\r\n\r\n{msg}",self.port,self.token,msg.len()).unwrap();
        s
    }

    fn open(&self, version: &str) -> Self {
        let reply = receive(self.send("POST",json!({"jsonrpc":"2.0","id":0,"method":"initialize",
            "params":{"protocolVersion":version,"capabilities":{},"clientInfo":{"name":"test","version":"1"}}}),""));
        assert_eq!(reply.status, 200);
        assert_eq!(
            reply.body["result"]["protocolVersion"],
            if version == JUNE { JUNE } else { NOV }
        );
        assert_eq!(
            reply.body["result"]["capabilities"],
            json!({"tools":{},"resources":{},"prompts":{}})
        );
        let session = reply
            .headers
            .lines()
            .find_map(|l| l.strip_prefix("mcp-session-id: "))
            .unwrap()
            .to_owned();
        let client = Self {
            session,
            ..self.clone()
        };
        assert_eq!(
            client.rpc(1, "tools/list", json!({}))["error"]["code"],
            -32600
        );
        client.notice("notifications/initialized", json!({}));
        client
    }

    fn notice(&self, method: &str, params: Value) {
        let reply = receive(self.send(
            "POST",
            json!({"jsonrpc":"2.0","method":method,"params":params}),
            "",
        ));
        assert_eq!(reply.status, 202);
        assert!(reply.body.is_null());
    }

    fn start(&self, id: i32, method: &str, params: Value) -> TcpStream {
        self.send(
            "POST",
            json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}),
            "",
        )
    }

    fn rpc(&self, id: i32, method: &str, params: Value) -> Value {
        let reply = receive(self.start(id, method, params));
        assert_eq!(reply.status, 200, "{}", reply.headers);
        assert_eq!(reply.body["id"], id);
        reply.body
    }

    fn tool(&self, id: i32, name: &str, args: Value) -> Value {
        self.rpc(id, "tools/call", json!({"name":name,"arguments":args}))
    }
}

#[test]
fn http_admission_versions_and_shutdown() {
    let hub = Arc::new(Hub::default());
    let server = Server::start(hub.clone(), 0, TOKEN.into()).unwrap();
    let port = server.port();
    assert!(Server::start(hub.clone(), port, TOKEN.into()).is_err());
    let base = Client::new(port);
    let get = receive(base.send("GET", Value::Null, ""));
    assert_eq!(get.status, 405);
    assert!(get.headers.contains("allow: POST, DELETE"));
    let wrong = Client {
        token: "other",
        ..base.clone()
    };
    let denied = receive(wrong.send("GET", Value::Null, ""));
    assert_eq!(denied.status, 401);
    assert!(denied.headers.contains("www-authenticate: Bearer"));
    assert_eq!(
        receive(base.send("POST", json!({}), "Origin: http://localhost\r\n")).status,
        403
    );
    assert_eq!(
        receive(base.send("POST", json!({}), "MCP-Protocol-Version: newer\r\n")).status,
        400
    );
    assert_eq!(receive(base.start(1, "ping", json!({}))).status, 400);
    let one = base.open(JUNE);
    let two = base.open("future");
    assert_ne!(one.session, two.session);
    for (client, conflict) in [(&one, NOV), (&two, JUNE)] {
        let ping = json!({"id":2,"method":"ping","jsonrpc":"2.0"});
        assert_eq!(
            receive(client.send(
                "POST",
                ping,
                &format!("MCP-Protocol-Version: {conflict}\r\n")
            ))
            .status,
            400
        );
        assert_eq!(client.rpc(3, "ping", json!({}))["result"], json!({}));
        assert_eq!(
            client.rpc(4, "resources/templates/list", json!({}))["result"]["resourceTemplates"],
            json!([])
        );
        assert_eq!(
            client.rpc(5, "prompts/list", json!({"cursor":"bad"}))["error"]["code"],
            -32602
        );
    }
    assert_eq!(receive(one.send("DELETE", Value::Null, "")).status, 200);
    assert_eq!(receive(one.start(6, "ping", json!({}))).status, 404);
    assert_eq!(two.rpc(6, "ping", json!({}))["result"], json!({}));
    drop(server);
    let _restarted =
        Server::start(hub, port, b"replacement-token-for-isolated-tests".to_vec()).unwrap();
    assert_eq!(receive(two.start(7, "ping", json!({}))).status, 401);
    let rotated = Client {
        token: "replacement-token-for-isolated-tests",
        ..two
    };
    assert_eq!(receive(rotated.start(8, "ping", json!({}))).status, 404);
}

const FIRST: &str = r#"--[=[
==IslandPlugin==
@id one
@name One
@author Alice
@version 1.0.0
@api 1
==/IslandPlugin==
==MCP==
echo = { kind = "tool", description = "echo", inputSchema = '{"type":"object","properties":{"n":{"type":"integer","minimum":0}}}', outputSchema = '{"type":"object","required":["n"]}' }
status = { kind = "resource", description = "status", mimeType = "text/plain" }
ask = { kind = "prompt", description = "ask", arguments = [{name="text", description="text", required=true}] }
wait = { kind = "tool", description = "wait", inputSchema = '{"type":"object"}' }
relay = { kind = "tool", description = "relay", inputSchema = '{"type":"object"}' }
==/MCP==
]=]
local s = require "island.services"
local m = island.mcp
local started, stopped = 0, 0
local held = {}
m.register("echo", function(req)
    local a = req.arguments
    if a.n == 7 then error("private") end
    if a.n == 8 then return {kind="rejected",text="public"} end
    return {kind="tool",text="ok",structured=a}
end)
m.register("status",function() return {kind="resource",text=started.."/"..stopped} end)
m.register("ask",function(req)
    return {kind="prompt",messages={{role="user",text=req.arguments.text}}}
end)
m.register("wait",function(req)
    started = started + 1
    local a = req.arguments
    local reply = req:defer(function()
        stopped = stopped + 1
        held[a.key] = nil
    end)
    if a.large then
        reply:send({kind="tool", text=string.rep("z", 8*1024*1024)})
    elseif a.payload then
        island.after(10000,function()
            assert(reply:send({kind="tool",text=a.payload}))
            assert(not reply:send({kind="tool",text="twice"}))
            error("after successful submission")
        end)
    elseif a.ms then
        island.after(a.ms,function() reply:send({kind="tool",text=a.key}) end)
    else
        held[a.key] = reply
    end
end)
m.register("relay",function(req)
    local target = s.snapshot({id="two",entry="peer"}).plugins[1].registered[1]
    local link = assert(s.bind(target.instance))
    local reply = req:defer()
    assert(link:call("read", "", {}, function(data,err)
        assert(not err)
        reply:send({kind="tool",text=data})
    end))
end)
"#;

const SECOND: &str = r#"--[=[
==IslandPlugin==
@id two
@name Two
@author Bob
@version 1.0.0
@api 1
==/IslandPlugin==
==MCP==
echo = { kind = "tool", description = "echo", inputSchema = '{"type":"object","properties":{"n":{"type":"integer","maximum":0}}}' }
==/MCP==
]=]
require("island.services").register({entry="peer"},function(req) return req.peer end)
island.mcp.register("echo",function(req) return {kind="tool",text="two"} end)
"#;

fn eventually(mut f: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(12);
    while !f() {
        assert!(Instant::now() < until, "MCP condition timed out");
        thread::sleep(Duration::from_millis(20));
    }
}

fn closed(mut stream: TcpStream) {
    // 关闭整个监听器时可能先关闭套接字，也可能先完成空体 HTTP 回执。
    let mut data = String::new();
    if let Err(e) = stream.read_to_string(&mut data) {
        assert!(matches!(
            e.kind(),
            std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted
        ));
    }
    assert!(data.is_empty() || (data.starts_with("HTTP/1.1 202") && data.ends_with("\r\n\r\n")));
}

#[test]
fn plugins_through_loopback() {
    // 子进程分别使用独立的 APPDATA 和 LOCALAPPDATA，不触及桌面安装和崩溃记录。
    if std::env::var_os("ISLAND_MCP_TEST_ROOT").is_none() {
        let root = std::env::temp_dir().join(format!("island-mcp-loopback-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let result = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "plugins_through_loopback", "--nocapture"])
            .env("ISLAND_MCP_TEST_ROOT", &root)
            .env("APPDATA", root.join("config"))
            .env("LOCALAPPDATA", root.join("state"))
            .status()
            .unwrap();
        fs::remove_dir_all(root).unwrap();
        assert!(result.success());
        return;
    }
    let root = std::path::PathBuf::from(std::env::var_os("ISLAND_MCP_TEST_ROOT").unwrap());
    let dir = root.join("plugins");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("one.lua"), FIRST).unwrap();
    fs::write(dir.join("two.lua"), SECOND).unwrap();
    let supervisor = Supervisor::development(PluginRouter::default(), dir, |_| true).unwrap();
    let hub = supervisor.mcp();
    eventually(|| hub.entries().len() == 6);
    let server = Server::start(hub.clone(), 0, TOKEN.into()).unwrap();
    let base = Client::new(server.port());
    let a = base.open(JUNE);
    let b = base.open(NOV);
    assert_eq!(
        a.rpc(2, "tools/list", json!({}))["result"]["tools"],
        json!([])
    );
    let grants: BTreeSet<_> = hub
        .entries()
        .iter()
        .map(|e| grant_key(&e.plugin, &e.origin, &e.declaration))
        .collect();
    server.set_grants(
        grants
            .iter()
            .filter(|k| k.starts_with("one@"))
            .cloned()
            .collect(),
    );
    assert_eq!(
        a.tool(3, "two.echo", json!({}))["error"],
        a.tool(4, "missing", json!({}))["error"]
    );
    let peer = a.tool(5, "one.relay", json!({}));
    assert!(
        peer["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .starts_with("one@"),
        "{peer}"
    );
    server.set_grants(grants.clone());
    assert_eq!(
        a.rpc(6, "tools/list", json!({}))["result"]["tools"][3]["name"],
        "two.echo"
    );
    assert_eq!(
        a.tool(7, "one.echo", json!({"n":-1}))["error"]["code"],
        -32602
    );
    assert_eq!(
        b.tool(2, "one.echo", json!({"n":-1}))["result"]["isError"],
        true
    );
    assert_eq!(
        b.tool(3, "two.echo", json!({"n":-1}))["result"]["content"][0]["text"],
        "two"
    );
    let shape = json!({"n":1,"values":[{},[],null]});
    let echoed = b.tool(4, "one.echo", shape.clone());
    assert_eq!(echoed["result"]["structuredContent"], shape);
    assert_eq!(
        serde_json::from_str::<Value>(echoed["result"]["content"][1]["text"].as_str().unwrap())
            .unwrap(),
        shape
    );
    for (i, args, text) in [
        (5, json!({"n":7}), "执行结果未知"),
        (6, json!({"n":8}), "public"),
        (7, json!({}), "执行结果未知"),
    ] {
        assert_eq!(
            b.tool(i, "one.echo", args)["result"]["content"][0]["text"],
            text
        );
    }
    assert_eq!(
        a.rpc(8, "prompts/get", json!({"name":"one.ask"}))["error"]["code"],
        -32602
    );
    assert_eq!(
        a.rpc(
            9,
            "prompts/get",
            json!({"name":"one.ask","arguments":{"text":"hello"}})
        )["result"]["messages"][0]["content"]["text"],
        "hello"
    );
    let mut seq = 100;
    let mut state = |expected: &str| {
        eventually(|| {
            seq += 1;
            a.rpc(
                seq,
                "resources/read",
                json!({"uri":"island://plugins/one/status"}),
            )["result"]["contents"][0]["text"]
                == expected
        });
    };
    let call = |c: &Client, id, args| {
        c.start(
            id,
            "tools/call",
            json!({"name":"one.wait","arguments":args}),
        )
    };
    let pending = call(&a, 10, json!({"key":"a"}));
    let other = call(&b, 10, json!({"key":"b","ms":350}));
    state("2/0");
    a.notice("notifications/cancelled", json!({"requestId":10}));
    let cancelled = receive(pending);
    assert_eq!(cancelled.status, 202);
    assert!(cancelled.body.is_null());
    assert_eq!(receive(other).body["result"]["content"][0]["text"], "b");
    state("2/1");
    let pending = call(&a, 11, json!({"key":"c"}));
    state("3/1");
    server.set_grants(
        grants
            .iter()
            .filter(|k| !k.contains("/wait/"))
            .cloned()
            .collect(),
    );
    server.set_grants(grants.clone());
    assert_eq!(
        receive(pending).body["result"]["content"][0]["text"],
        "执行结果未知"
    );
    state("3/2");
    let pending = call(&b, 11, json!({"key":"d"}));
    state("4/2");
    assert_eq!(receive(b.send("DELETE", Value::Null, "")).status, 200);
    assert_eq!(receive(pending).status, 202);
    state("4/3");

    let payload = "x".repeat(256 * 1024);
    let before = Instant::now();
    let long = call(&a, 12, json!({"payload":payload}));
    state("5/3");
    assert_eq!(a.rpc(13, "ping", json!({}))["result"], json!({}));
    assert_eq!(receive(long).body["result"]["content"][0]["text"], payload);
    assert!(before.elapsed() >= Duration::from_millis(9900));
    let old = call(&a, 14, json!({"key":"e"}));
    state("6/3");
    supervisor.reload_plugin("one");
    assert_eq!(
        receive(old).body["result"]["content"][0]["text"],
        "执行结果未知"
    );
    state("0/0");
    // 消息泵已结算，但 HTTP 发送仍在继续。撤销后不能把剩余部分或第二份响应发给客户端。
    let mut slow = call(&a, 15, json!({"large":true}));
    socket2::SockRef::from(&slow)
        .set_recv_buffer_size(32768)
        .unwrap();
    let mut prefix = [0; 1024];
    slow.read_exact(&mut prefix).unwrap();
    assert!(prefix.starts_with(b"HTTP/1.1 200"));
    server.set_grants(BTreeSet::new());
    let mut tail = Vec::new();
    if let Err(e) = slow.read_to_end(&mut tail) {
        assert!(matches!(
            e.kind(),
            std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted
        ));
    }
    assert!(tail.len() + prefix.len() < 8 * 1024 * 1024);
    assert!(tail.iter().all(|&b| b == b'z'));
    server.set_grants(grants);
    state("1/0");

    // 断连不取消。直到容量紧张才回收完全失去接收方的会话。
    let abandoned = base.open(NOV);
    let mut sockets: Vec<_> = (2..65)
        .map(|i| call(&abandoned, i, json!({"key":i})))
        .collect();
    state("64/0");
    sockets.push(call(&abandoned, 65, json!({"key":65})));
    let mut probe = 1_000_000;
    eventually(|| {
        probe += 1;
        a.tool(probe, "one.echo", json!({"n":0}))["result"]["isError"] == true
    });
    assert_eq!(abandoned.rpc(66, "ping", json!({}))["result"], json!({}));
    drop(sockets);
    state("65/64");
    assert_eq!(receive(abandoned.start(67, "ping", json!({}))).status, 404);
    assert_eq!(
        a.tool(16, "one.echo", json!({"n":0}))["result"]["content"][0]["text"],
        "ok"
    );
    let shutdown = call(&a, 17, json!({"key":"stop"}));
    state("66/64");
    drop(server);
    closed(shutdown);
    supervisor.shutdown().unwrap();
}
