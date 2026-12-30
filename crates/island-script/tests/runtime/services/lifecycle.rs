use super::{Fixture, Gate, expect_activity, next, plugin, send_event};
use island_core::{activity::HostCommand, prefs::PluginHealth};
use island_script::UnloadResult;
use std::time::Duration;

#[test]
fn abandoning_a_provider_settles_claimed_and_queued_calls_without_rebinding() {
    let (entered, release, exited) = (Gate::new(), Gate::new(), Gate::new());
    let f = Fixture::new();
    plugin(
        &f,
        "source",
        &format!(
            r#"
        local ffi = require 'ffi'
        ffi.cdef [[ int SetEvent(void*); unsigned long WaitForSingleObject(void*, unsigned long); ]]
        local function signal(h) assert(ffi.C.SetEvent(ffi.cast('void*', h)) ~= 0) end
        local reg, rejected
        reg = s.register({{entry='main'}}, function(req)
            if req.operation == 'fresh' then
                assert(reg:notify('topic', 'new notice') == 1)
                return 'new reply'
            end
            assert(req.operation == 'active')
            local reply = req:defer()
            signal({})
            assert(ffi.C.WaitForSingleObject(ffi.cast('void*', {}), 15000) == 0)
            local ok, err = reply:send('late')
            rejected = not ok and err == 'closed'
        end)
        island.on('unload', function() if rejected then signal({}) end end)
        "#,
            entered.raw(),
            release.raw(),
            exited.raw()
        ),
    );
    plugin(
        &f,
        "client",
        r#"
        local old, replacement
        local seen = {}
        local function mark(key)
            assert(not seen[key])
            seen[key] = true
            if seen.lost and seen.active and seen.queued and replacement then report('ready') end
        end
        local function call(op, expected)
            assert(old:call(op, '', {timeout_ms=30000}, function(bytes, err)
                assert(bytes == nil and err == expected)
                mark(op)
            end))
        end
        s.watch({entry='main'}, function(view)
            if #view.plugins == 0 then return end
            local instance = view.plugins[1].registered[1].instance
            if old then
                assert(instance ~= old.instance)
                replacement = instance
                return mark('replacement')
            end
            old = assert(s.bind(instance, function(link, reason)
                assert(link == old and reason == 'unavailable')
                mark('lost')
            end))
            assert(old:subscribe('topic', function() error('old subscription') end))
            call('active', 'unavailable_unknown')
        end)
        island.on('enqueue', function()
            call('queued', 'unavailable')
            report('queued')
        end)
        island.on('choose', function()
            local stale, why = s.bind(old.instance)
            assert(not stale and why == 'unavailable')
            local link = assert(s.bind(replacement))
            local reply, notice
            assert(link:subscribe('topic', function(bytes)
                assert(bytes == 'new notice')
                notice = true
                if reply then report('restored') end
            end))
            assert(link:call('fresh', '', {}, function(bytes, err)
                assert(not err and bytes == 'new reply')
                reply = true
                if notice then report('restored') end
            end))
        end)
        "#,
    );
    let mut host = f.start();
    let spec = host
        .plugins()
        .iter()
        .find(|p| p.id == "source")
        .unwrap()
        .clone();
    entered.wait();
    send_event(&host, "client", "enqueue");
    let queued = host.recv_timeout(Duration::from_secs(5));
    let retired = host.unload_with_timeout("source", Duration::ZERO);
    // SAFETY: 重新加载同一夹具的可信源码，三个事件句柄均保留至两代结束。
    let loaded = unsafe { host.load(spec, None) };
    // 新实例可见后才让旧代答复，先放行旧线程再核对两个阶段的输出。
    let ready = host.recv_timeout(Duration::from_secs(5));
    release.open();
    exited.wait();
    assert_eq!(retired, UnloadResult::Abandoned);
    loaded.unwrap();
    for (event, id) in [(queued, "queued"), (ready, "ready")] {
        assert!(
            matches!(&event, Some(HostCommand::Upsert(a)) if &*a.id.id == id),
            "expected {id}, received {event:?}"
        );
    }
    send_event(&host, "client", "choose");
    expect_activity(&host, "restored");
}

#[test]
fn native_fault_during_a_request_retires_only_its_provider() {
    let f = Fixture::new();
    f.install_fault_module();
    plugin(
        &f,
        "broken",
        "s.register({entry='main'}, function() require('fault') end)",
    );
    plugin(
        &f,
        "healthy",
        "s.register({entry='main'}, function(req) return req.payload end)",
    );
    plugin(
        &f,
        "client",
        r#"
        local healthy
        s.watch({entry='main'}, function(view)
            if #view.plugins ~= 2 then return end
            local instances = {}
            for _, p in ipairs(view.plugins) do instances[p.id] = p.registered[1].instance end
            healthy = assert(s.bind(instances.healthy))
            local broken = assert(s.bind(instances.broken))
            assert(broken:call('fault', '', {}, function(bytes, err)
                assert(bytes == nil and err == 'handler_error')
                report('failed')
            end))
        end)
        island.on('continue', function()
            local p = assert(s.snapshot({id='broken'}).plugins[1])
            assert(p.runtime == 'failed' and #p.registered == 0)
            assert(healthy:call('echo', 'ok', {}, function(bytes, err)
                assert(not err and bytes == 'ok')
                report('continued')
            end))
        end)
        "#,
    );
    let mut host = f.start();
    let events = [next(&host), next(&host)];
    assert!(
        events
            .iter()
            .any(|e| matches!(e, HostCommand::Alert(a) if &*a.id.id == "broken"))
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, HostCommand::Upsert(a) if &*a.id.id == "failed"))
    );
    assert!(matches!(
        host.diagnostics().plugin("broken").unwrap().health,
        PluginHealth::Fatal { .. }
    ));
    assert!(!host.generation("broken").unwrap().is_active());
    send_event(&host, "client", "continue");
    expect_activity(&host, "continued");
    assert_eq!(host.unload("broken"), UnloadResult::Exited);
}
