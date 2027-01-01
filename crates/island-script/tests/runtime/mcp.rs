use super::support::{Fixture, Gate, next, send_event};
use island_core::{activity::HostCommand, prefs::PluginHealth};
use island_script::{
    PluginHost, UnloadResult,
    mcp::{Call, Entry, Failure, Hub, Output},
};
use serde_json::{Value, json};
use std::{
    pin::pin,
    sync::{Arc, mpsc},
    task::{Context, Waker},
    time::Duration,
};

const HEADER: &str = r#"==MCP==
run = {kind="tool", description="调用", inputSchema='{"type":"object"}'}
read = {kind="resource", description="读取", mimeType="text/plain"}
compose = {kind="prompt", description="提示词", arguments=[{name="arg", description="参数", required=false}]}
==/MCP==
"#;

fn plugin(f: &Fixture, id: &str, body: &str) {
    f.plugin_with_header(
        id,
        HEADER,
        &format!(
            r#"
        local m = island.mcp
        local function report(id) island.activity {{id=id}} end
        {body}
        island.after(1, function() report("ready") end)
    "#
        ),
    );
}

#[track_caller]
fn activity(host: &PluginHost, id: &str) {
    let event = next(host);
    assert!(
        matches!(&event, HostCommand::Upsert(a) if &*a.id.id == id),
        "{event:?}"
    );
}

#[track_caller]
fn entry(hub: &Hub, name: &str) -> Entry {
    hub.entries()
        .into_iter()
        .find(|entry| &*entry.declaration.name == name)
        .unwrap()
}

type Outcome = Result<Output, Failure>;

#[track_caller]
fn queue(hub: &Arc<Hub>, entry: &Entry, args: Value) -> (Call, mpsc::Receiver<Outcome>) {
    let (tx, rx) = mpsc::channel();
    let call = hub
        .call(entry, args, move |output| tx.send(output).unwrap())
        .unwrap();
    (call, rx)
}

#[track_caller]
fn invoke(hub: &Arc<Hub>, entry: &Entry, args: Value) -> Outcome {
    let (_call, rx) = queue(hub, entry, args);
    rx.recv_timeout(Duration::from_secs(5)).unwrap()
}

fn text(s: &str) -> Outcome {
    Ok(Output::Tool {
        text: s.into(),
        structured: None,
    })
}

#[test]
fn initialization_withdrawal_and_replacement_preserve_registration_identity() {
    let f = Fixture::new();
    let (started, release) = (Gate::new(), Gate::new());
    plugin(
        &f,
        "source",
        &format!(
            r#"
        local ffi = require 'ffi'
        ffi.cdef [[ int SetEvent(void*); unsigned long WaitForSingleObject(void*, unsigned long); ]]
        local function echo() return {{kind='tool', text='replacement'}} end
        assert(not pcall(m.register, 'missing', echo))
        assert(not pcall(m.register, 'source.run', echo))
        local saved
        local old = m.register('run', function(req)
            saved = req:defer(function() report('cancelled') end)
            report('claimed')
        end)
        assert(not pcall(m.register, 'run', echo))
        island.on('replace', function()
            assert(old:cancel() and not old:cancel())
            m.register('run', echo)
            local ok, why = saved:send({{kind='tool', text='late'}})
            assert(not old:cancel() and not ok and why == 'closed')
        end)
        assert(ffi.C.SetEvent(ffi.cast('void*', {})) ~= 0)
        assert(ffi.C.WaitForSingleObject(ffi.cast('void*', {}), 10000) == 0)
    "#,
            started.raw(),
            release.raw()
        ),
    );
    f.plugin(
        "other",
        r#"
        require('island.services').register({entry="run"}, function() return "private" end)
        assert(not pcall(island.mcp.register, "run", function() end))
    "#,
    );
    let host = f.start();
    let hub = host.mcp();
    started.wait();
    assert!(hub.entries().is_empty());
    release.open();
    activity(&host, "ready");
    assert_eq!(hub.entries().len(), 1);
    let old = entry(&hub, "run");
    let mut invalidated = pin!(old.invalidated());
    let mut cx = Context::from_waker(Waker::noop());
    assert!(invalidated.as_mut().poll(&mut cx).is_pending());
    let (call, rx) = queue(&hub, &old, json!({}));
    activity(&host, "claimed");
    send_event(&host, "source", "replace");
    activity(&host, "cancelled");
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(5)).unwrap(),
        Err(Failure::Unknown)
    );
    assert!(call.cancel());
    assert!(invalidated.as_mut().poll(&mut cx).is_ready());
    assert!(pin!(old.invalidated()).poll(&mut cx).is_ready());
    assert!(!hub.is_live(&old));
    assert!(matches!(
        hub.call(&old, json!({}), |_| unreachable!()),
        Err(Failure::Unavailable)
    ));
    assert_eq!(
        invoke(&hub, &entry(&hub, "run"), json!({})),
        text("replacement")
    );
}

#[test]
fn json_shape_precision_and_explicit_result_categories_are_checked() {
    let f = Fixture::new();
    plugin(
        &f,
        "source",
        r#"
        local n = 0
        m.register("read", function(req)
            assert(next(req.arguments) == nil)
            n = n + 1
            if n == 1 then return {kind="resource", text="内容"} end
            return {kind="not_found"}
        end)
        m.register("compose", function(req)
            local arg = req.arguments.arg
            if not arg then return {kind="invalid_arguments"} end
            return {kind="prompt", messages={{role="user", text=arg}, {role="assistant", text="回复"}}}
        end)
        m.register("run", function(req)
            local a = req.arguments
            if a.reject then return {kind="rejected", text="公开拒绝说明"} end
            assert(a.missing == nil and a.null == m.null and a.values[1] == m.null)
            assert(m.is_array(a.empty) and not m.is_array(a.object))
            a.extra = m.array()
            a.list = m.array({"item", {}})
            return {kind="tool", text="完成", structured=a}
        end)
    "#,
    );
    let host = f.start();
    activity(&host, "ready");
    let hub = host.mcp();
    let tool = entry(&hub, "run");
    let mut args = json!({
        "null":null, "empty":[], "object":{}, "values":[null, true, 1.5, "文\u{0}本"],
        "min": -9_007_199_254_740_991i64, "max": 9_007_199_254_740_991u64,
    });
    let output = invoke(&hub, &tool, args.clone());
    args["extra"] = json!([]);
    args["list"] = json!(["item", {}]);
    assert_eq!(
        output,
        Ok(Output::Tool {
            text: "完成".into(),
            structured: Some(args)
        })
    );
    for invalid in [
        json!([]),
        json!({"n":[9_007_199_254_740_993u64]}),
        json!({"n":-9.1e16}),
    ] {
        assert!(matches!(
            hub.call(&tool, invalid, |_| unreachable!()),
            Err(Failure::InvalidArguments)
        ));
    }
    assert_eq!(
        invoke(&hub, &tool, json!({"reject":true})),
        Err(Failure::Rejected("公开拒绝说明".into()))
    );
    let resource = entry(&hub, "read");
    assert_eq!(
        invoke(&hub, &resource, json!({})),
        Ok(Output::Resource("内容".into()))
    );
    assert_eq!(invoke(&hub, &resource, json!({})), Err(Failure::NotFound));
    let prompt = entry(&hub, "compose");
    assert_eq!(
        invoke(&hub, &prompt, json!({})),
        Err(Failure::InvalidArguments)
    );
    assert_eq!(
        invoke(&hub, &prompt, json!({"arg":"请求"})),
        Ok(Output::Prompt(vec![
            ("user".into(), "请求".into()),
            ("assistant".into(), "回复".into()),
        ]))
    );
    assert!(
        host.diagnostics()
            .plugin("source")
            .unwrap()
            .recent_log
            .is_empty()
    );
}

#[test]
fn errors_and_garbage_collection_settle_once_and_lua_remains_available() {
    let f = Fixture::new();
    plugin(
        &f,
        "source",
        r#"
        local held
        m.register("run", function(req)
            local key = req.arguments.key
            if key == "throw" then error("secret argument") end
            if key == "explicit" then return {kind="internal"} end
            if key == "wrong" then return {kind="resource", text="private"} end
            if key == "array" then return {kind="tool", text="bad", structured=m.array()} end
            if key == "sparse" then return {kind="tool", text="bad", structured={a={[3]="oops"}}} end
            if key == "number" then return {kind="tool", text="bad", structured={n=9007199254740993}} end
            if key == "cycle" then
                local a = {}
                a.loop = a
                return {kind="tool", text="bad", structured=a}
            end
            if key == "garbage" then
                req:defer()
                island.after(1, function() collectgarbage() end)
                return
            end
            if key == "both" then
                held = req:defer()
                return {kind="tool", text="wrong"}
            end
            if key == "later" then
                local ok, why = held:send({})
                assert(not ok and why == "closed")
                local reply = req:defer()
                assert(not pcall(req.defer, req))
                assert(reply:send({kind="tool", text="accepted"}))
                local ok2, why2 = reply:send({})
                assert(not ok2 and why2 == "closed")
                error("secret result")
            end
            return {kind="tool", text="alive"}
        end)
    "#,
    );
    let host = f.start();
    activity(&host, "ready");
    let hub = host.mcp();
    let tool = entry(&hub, "run");
    for key in [
        "throw", "explicit", "wrong", "array", "sparse", "number", "cycle", "garbage", "both",
    ] {
        assert_eq!(
            invoke(&hub, &tool, json!({"key":key})),
            Err(Failure::Internal),
            "{key}"
        );
    }
    assert_eq!(
        invoke(&hub, &tool, json!({"key":"later"})),
        text("accepted")
    );
    assert_eq!(invoke(&hub, &tool, json!({})), text("alive"));
    let diag = host.diagnostics();
    let log = &diag.plugin("source").unwrap().recent_log;
    assert!(!log.is_empty());
    assert!(log.iter().all(|l| !l.message.contains("secret")));
}

#[test]
fn full_queue_yields_to_services_and_timers_and_reserves_slots_until_cleanup_returns() {
    let f = Fixture::new();
    let (paused, release) = (Gate::new(), Gate::new());
    plugin(
        &f,
        "source",
        &format!(
            r#"
        local ffi = require 'ffi'
        ffi.cdef [[ int SetEvent(void*); unsigned long WaitForSingleObject(void*, unsigned long); ]]
        local function pause()
            assert(ffi.C.SetEvent(ffi.cast('void*', {})) ~= 0)
            assert(ffi.C.WaitForSingleObject(ffi.cast('void*', {}), 10000) == 0)
        end
        island.on("pause", pause)
        local s = require "island.services"
        local replies, cleaned, timer, service = {{}}, 0, false, false
        s.register({{entry="self"}}, function(req)
            assert(req.peer == s.identity)
            return req.payload
        end)
        m.register("run", function(req)
            if req.arguments.probe then
                assert(cleaned == 64)
                return {{kind="tool", text="recovered"}}
            end
            local id = req.arguments.id
            assert(id == #replies + 1)
            replies[id] = req:defer(function()
                local ok, why = replies[id]:send({{kind="tool",text="late"}})
                assert(not ok and why == "closed")
                cleaned = cleaned + 1
                if cleaned == 1 then pause() end
                if cleaned == 64 then report("cleared") end
            end)
            if id == 1 then
                island.after(0, function() timer = true end)
                local instance = s.snapshot({{identity=s.identity}}).plugins[1].registered[1].instance
                local link = assert(s.bind(instance))
                assert(link:call("echo", "ok", {{}}, function(bytes) service = bytes == "ok" end))
            elseif id == 64 then
                assert(timer and service)
                pause()
            end
        end)
    "#,
            paused.raw(),
            release.raw()
        ),
    );
    let host = f.start();
    activity(&host, "ready");
    let hub = host.mcp();
    let tool = entry(&hub, "run");
    let full = || {
        assert!(matches!(
            hub.call(&tool, json!({}), |_| unreachable!()),
            Err(Failure::Busy)
        ))
    };
    send_event(&host, "source", "pause");
    paused.wait();
    let queued: Vec<_> = (0..64)
        .map(|_| hub.call(&tool, json!({}), |_| unreachable!()).unwrap())
        .collect();
    full();
    for call in queued {
        assert!(!call.cancel());
    }
    let active: Vec<_> = (1..=64)
        .map(|id| {
            hub.call(&tool, json!({"id":id}), |_| unreachable!())
                .unwrap()
        })
        .collect();
    release.open();
    paused.wait();
    for call in active {
        assert!(call.cancel());
    }
    full();
    release.open();
    paused.wait();
    full();
    release.open();
    activity(&host, "cleared");
    assert_eq!(
        invoke(&hub, &tool, json!({"probe":true})),
        text("recovered")
    );
}

#[test]
fn abandoned_generation_loses_both_queued_and_claimed_work_before_replacement() {
    let f = Fixture::new();
    let (entered, release, exited) = (Gate::new(), Gate::new(), Gate::new());
    plugin(
        &f,
        "source",
        &format!(
            r#"
        local ffi = require 'ffi'
        ffi.cdef [[ int SetEvent(void*); unsigned long WaitForSingleObject(void*, unsigned long); ]]
        local function signal(h) assert(ffi.C.SetEvent(ffi.cast('void*', h)) ~= 0) end
        local rejected
        m.register("run", function(req)
            if req.arguments.fresh then return {{kind="tool",text="fresh"}} end
            local reply = req:defer()
            signal({})
            assert(ffi.C.WaitForSingleObject(ffi.cast('void*', {}), 10000) == 0)
            local ok, why = reply:send({{kind="tool", text="late"}})
            rejected = not ok and why == "closed"
        end)
        island.on("unload", function() if rejected then signal({}) end end)
    "#,
            entered.raw(),
            release.raw(),
            exited.raw()
        ),
    );
    let mut host = f.start();
    activity(&host, "ready");
    let hub = host.mcp();
    let old = entry(&hub, "run");
    let (active, rx) = queue(&hub, &old, json!({}));
    entered.wait();
    let (pending, rx2) = queue(&hub, &old, json!({}));
    let spec = host.plugins()[0].clone();
    let retired = host.unload_with_timeout("source", Duration::ZERO);
    let end = next(&host);
    // SAFETY: 仅重新加载此夹具的可信源码，三个事件句柄均保留至旧代退出。
    unsafe { host.load(spec, None) }.unwrap();
    activity(&host, "ready");
    release.open();
    exited.wait();
    assert_eq!(retired, UnloadResult::Abandoned);
    assert!(matches!(end, HostCommand::End(id) if &*id.id == "ready"));
    assert!(active.cancel());
    assert!(!pending.cancel());
    assert_eq!(rx.try_recv().unwrap(), Err(Failure::Unknown));
    assert_eq!(rx2.try_recv().unwrap(), Err(Failure::Unavailable));
    assert!(!hub.is_live(&old));
    assert_eq!(
        invoke(&hub, &entry(&hub, "run"), json!({"fresh":true})),
        text("fresh")
    );
}

#[test]
fn native_fault_retires_the_provider_and_reload_recovers() {
    let f = Fixture::new();
    f.install_fault_module();
    plugin(
        &f,
        "source",
        r#"
        m.register("run", function(req)
            if req.arguments.fail then require("fault") end
            return {kind="tool", text="available"}
        end)
    "#,
    );
    let mut host = f.start();
    activity(&host, "ready");
    let hub = host.mcp();
    let old = entry(&hub, "run");
    assert_eq!(
        invoke(&hub, &old, json!({"fail":true})),
        Err(Failure::Unknown)
    );
    assert!(matches!(next(&host), HostCommand::End(id) if &*id.id == "ready"));
    assert!(matches!(next(&host), HostCommand::Alert(_)));
    assert!(matches!(
        host.diagnostics().plugin("source").unwrap().health,
        PluginHealth::Fatal { .. }
    ));
    assert!(hub.entries().is_empty());
    let spec = host.plugins()[0].clone();
    // SAFETY: 新代仅加载此夹具的可信脚本和本地构建的异常测试模块。
    assert_eq!(
        unsafe { host.reload(spec, None) }.unwrap(),
        UnloadResult::Exited
    );
    activity(&host, "ready");
    assert!(!hub.is_live(&old));
    assert_eq!(
        invoke(&hub, &entry(&hub, "run"), json!({})),
        text("available")
    );
    assert_eq!(host.unload("source"), UnloadResult::Exited);
}

#[test]
fn deferred_tool_can_call_a_private_service_without_forwarding_mcp_identity_or_limits() {
    let f = Fixture::new();
    f.plugin(
        "backend",
        r#"
        require("island.services").register({entry="peer"}, function(req) return req.peer end)
        island.after(0, function() island.activity{id="ready"} end)
    "#,
    );
    plugin(
        &f,
        "source",
        r#"
        local s = require "island.services"
        m.register("run", function(req)
            local data = req.arguments.data
            local reply = req:defer()
            local p = s.snapshot({id="backend"}).plugins[1]
            local link = assert(s.bind(p.registered[1].instance))
            assert(link:call("identify", "", {}, function(peer, err)
                assert(not err and peer == s.identity)
                assert(not pcall(req.defer, req))
                assert(reply:send({kind="tool", text=data, structured={peer=peer}}))
                local ok, why = reply:send({kind="tool", text="duplicate"})
                assert(not ok and why == "closed")
                report("settled")
            end))
        end)
    "#,
    );
    let host = f.start();
    activity(&host, "ready");
    activity(&host, "ready");
    let hub = host.mcp();
    assert_eq!(hub.entries().len(), 1);
    let tool = entry(&hub, "run");
    let data = "x".repeat(256 * 1024);
    let answer = invoke(&hub, &tool, json!({"data": data}));
    assert_eq!(
        answer,
        Ok(Output::Tool {
            text: data,
            structured: Some(json!({"peer":format!("{}@{}", tool.plugin, tool.origin)})),
        })
    );
    activity(&host, "settled");
}
