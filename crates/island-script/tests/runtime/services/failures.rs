use super::{Fixture, Gate, SETUP, expect_activity, next, send_event};
use island_core::activity::HostCommand;

fn plugin(f: &Fixture, id: &str, body: &str) {
    f.plugin(id, &format!("{SETUP}{body}"));
}

#[test]
fn queued_timeouts_and_cancellation_release_bounded_capacity_without_side_effects() {
    let stalled = Gate::new();
    let release = Gate::new();
    let f = Fixture::new();
    plugin(
        &f,
        "source",
        &format!(
            r#"
        local ffi = require 'ffi'
        ffi.cdef [[ int SetEvent(void*); unsigned long WaitForSingleObject(void*, unsigned long); ]]
        island.on('stall', function()
            assert(ffi.C.SetEvent(ffi.cast('void*', {})) ~= 0)
            assert(ffi.C.WaitForSingleObject(ffi.cast('void*', {}), 5000) == 0)
        end)
        s.register({{entry='one'}}, function(req)
            assert(req.operation == 'probe')
            return req.payload
        end)
    "#,
            stalled.raw(),
            release.raw()
        ),
    );
    plugin(
        &f,
        "client",
        r#"
        s.watch({entry='one'}, function(view)
            if #view.plugins == 0 then return end
            local link = assert(s.bind(view.plugins[1].registered[1].instance))
            local function forbidden() error('cancelled callback') end
            island.on('fill', function()
                local data = string.rep('\255',65536)
                local ok, err = link:call('x', data .. '!', {}, forbidden)
                assert(not ok and err == 'too_large')
                assert(not pcall(link.call, link, 'x', 12, {}, forbidden))
                assert(not pcall(link.call, link, '', '', {}, forbidden))
                assert(not pcall(link.call, link, 'x', '', {timeout_ms=0}, forbidden))
                assert(not pcall(link.call, link, 'x', '', {timeout_ms=60001}, forbidden))
                assert(not pcall(link.call, link, 'x', '', {timeout=1}, forbidden))
                local requests = {}
                for i=1,63 do requests[i] = assert(link:call('x', '', {}, forbidden)) end
                local last
                last = assert(link:call('x', '', {timeout_ms=100}, function(value, err)
                    assert(not value and err == 'timeout' and not last:cancel())
                    for i=1,63 do
                        assert(requests[i]:cancel() and not requests[i]:cancel())
                    end
                    assert(link:call('probe', data, {}, function(bytes, err)
                        assert(bytes == data and not err)
                        report('recovered')
                    end))
                    report('timeout')
                end))
                local extra, why = link:call('x', '', {}, forbidden)
                assert(not extra and why == 'busy')
            end)
            report('ready')
        end)
    "#,
    );
    let host = f.start();
    expect_activity(&host, "ready");
    send_event(&host, "source", "stall");
    stalled.wait();
    send_event(&host, "client", "fill");
    expect_activity(&host, "timeout");
    release.open();
    expect_activity(&host, "recovered");
}

#[test]
fn a_deferred_timeout_reports_an_unknown_result_and_rejects_late_answers() {
    let f = Fixture::new();
    let cancelled = Gate::new();
    plugin(
        &f,
        "source",
        &format!(
            r#"
        local ffi = require 'ffi'
        ffi.cdef [[ int SetEvent(void*); ]]
        s.register({{entry='one'}}, function(req)
            local reply
            reply = req:defer(function()
                local ok, why = reply:send('late')
                assert(not ok and why == 'closed')
                assert(ffi.C.SetEvent(ffi.cast('void*', {})) ~= 0)
            end)
            assert(not pcall(req.defer, req))
        end)
    "#,
            cancelled.raw()
        ),
    );
    plugin(
        &f,
        "client",
        r#"
        s.watch({entry='one'}, function(view)
            if #view.plugins == 0 then return end
            local link = assert(s.bind(view.plugins[1].registered[1].instance))
            assert(link:call('write', '', {timeout_ms=400}, function(value, err)
                assert(value == nil and err == 'timeout_unknown')
                report('unknown')
            end))
        end)
    "#,
    );
    let host = f.start();
    expect_activity(&host, "unknown");
    cancelled.wait();
}

#[test]
fn a_provider_can_expire_a_deferred_request_when_the_caller_stalls() {
    let release = Gate::new();
    let f = Fixture::new();
    plugin(
        &f,
        "source",
        r#"
        s.register({entry='one'}, function(req)
            if req.operation == 'probe' then return 'free' end
            req:defer(function() report('cleared') end)
            report('handling')
        end)
    "#,
    );
    plugin(
        &f,
        "slow",
        &format!(
            r#"
        local ffi = require 'ffi'
        ffi.cdef [[ unsigned long WaitForSingleObject(void*, unsigned long); ]]
        s.watch({{entry='one'}}, function(view)
            if #view.plugins == 0 then return end
            local link = assert(s.bind(view.plugins[1].registered[1].instance))
            assert(link:call('work', '', {{timeout_ms=750}}, function(value, err)
                assert(not value and err == 'timeout_unknown')
                report('resumed')
            end))
            assert(ffi.C.WaitForSingleObject(ffi.cast('void*', {}), 5000) == 0)
        end)
    "#,
            release.raw()
        ),
    );
    plugin(
        &f,
        "healthy",
        r#"
        island.on('probe', function()
            local instance = s.snapshot({entry='one'}).plugins[1].registered[1].instance
            local link = assert(s.bind(instance))
            assert(link:call('probe', '', {}, function(bytes)
                assert(bytes == 'free')
                report('healthy')
            end))
        end)
    "#,
    );
    let host = f.start();
    expect_activity(&host, "handling");
    expect_activity(&host, "cleared");
    send_event(&host, "healthy", "probe");
    expect_activity(&host, "healthy");
    release.open();
    expect_activity(&host, "resumed");
}

#[test]
fn receiver_capacity_is_shared_and_recovered_when_a_caller_retires() {
    let f = Fixture::new();
    plugin(
        &f,
        "source",
        r#"
        local count = 0
        s.register({entry='one'}, function(req)
            if req.operation == 'probe' then return 'ok' end
            req:defer(function()
                count = count - 1
                if count == 0 then report('cleared') end
            end)
            count = count + 1
            if count == 64 then report('full') end
        end)
    "#,
    );
    plugin(
        &f,
        "first",
        r#"
        s.watch({entry='one'}, function(view)
            if #view.plugins == 0 then return end
            local link = assert(s.bind(view.plugins[1].registered[1].instance))
            for i=1,64 do
                assert(link:call('work', '', {timeout_ms=60000}, function() error('retired') end))
            end
        end)
    "#,
    );
    plugin(
        &f,
        "second",
        r#"
        local link
        island.on('probe', function()
            link = link or assert(s.bind(s.snapshot({entry='one'}).plugins[1].registered[1].instance))
            local handle, err = link:call('probe','',{},function(bytes)
                assert(bytes == 'ok')
                report('accepted')
            end)
            if not handle then assert(err == 'busy') report('busy') end
        end)
    "#,
    );
    let mut host = f.start();
    expect_activity(&host, "full");
    send_event(&host, "second", "probe");
    expect_activity(&host, "busy");
    assert_eq!(host.unload("first"), island_script::UnloadResult::Exited);
    expect_activity(&host, "cleared");
    send_event(&host, "second", "probe");
    expect_activity(&host, "accepted");
}

#[test]
fn same_vm_calls_are_async_and_cancellation_can_win_before_callback_dispatch() {
    let f = Fixture::new();
    plugin(
        &f,
        "both",
        r#"
        local first, link, got
        s.register({entry='self'}, function(req)
            if req.operation == 'first' then
                assert(first)
                local reply = req:defer()
                assert(reply:send('done'))
                assert(first:cancel() and not first:cancel())
                return
            end
            assert(req.operation == 'second')
            return 'ok'
        end)
        s.watch({identity=s.identity}, function(view)
            local target = view.plugins[1].registered[1].instance
            local links = {}
            for i=1,64 do links[i] = assert(s.bind(target)) end
            local extra, why = s.bind(target)
            assert(not extra and why == 'busy')
            for _, v in ipairs(links) do assert(v:close()) end
            link = assert(s.bind(target, function() error('explicit close') end))
            first = assert(link:call('first','',{},function() got = true end))
            assert(link:call('second','',{},function(bytes)
                assert(not got and bytes == 'ok')
                assert(link:call('never','',{},function() error('closed') end))
                assert(link:close())
                report('done')
            end))
        end)
    "#,
    );
    expect_activity(&f.start(), "done");
}

#[test]
fn withdrawing_and_reusing_an_entry_never_moves_an_existing_call_or_link() {
    let f = Fixture::new();
    plugin(
        &f,
        "source",
        r#"
        local current
        current = s.register({entry='one'}, function(req)
            local reply = req:defer()
            assert(current:cancel())
            s.register({entry='one'}, function(req)
                assert(req.operation == 'new')
                return 'new'
            end)
            assert(not reply:send('stale'))
        end)
    "#,
    );
    plugin(
        &f,
        "client",
        r#"
        local original, link, failed, lost, replacement
        local function retry()
            if not (replacement and failed and lost) then return end
            local fresh = assert(s.bind(replacement))
            assert(fresh:call('new','',{},function(bytes)
                assert(bytes == 'new')
                report('rebound')
            end))
        end
        s.watch({entry='one'}, function(view)
            if #view.plugins == 0 then return end
            local instance = view.plugins[1].registered[1].instance
            if original then
                assert(instance ~= original)
                replacement = instance
                return retry()
            end
            original = instance
            link = assert(s.bind(original, function(old, reason)
                assert(old == link and reason == 'unavailable' and not lost)
                lost = true
                local t, why = s.bind(original)
                assert(not t and why == 'unavailable')
                local req, err = old:call('x','',{},function() error('stale') end)
                assert(not req and err == 'closed')
                retry()
            end))
            assert(link:call('old','',{},function(bytes,err)
                assert(not failed and not bytes and err == 'unavailable_unknown')
                failed = true
                retry()
            end))
        end)
    "#,
    );
    expect_activity(&f.start(), "rebound");
}

#[test]
fn provider_errors_are_local_and_do_not_prevent_subsequent_requests() {
    let f = Fixture::new();
    plugin(
        &f,
        "source",
        r#"
        local old
        s.register({entry='one'}, function(req)
            if req.operation == 'bad' then
                old = req
                error(req.payload)
            end
            if req.operation == 'large' then
                assert(not pcall(old.defer, old))
                return string.rep('!',65537)
            end
            if req.operation == 'extra' then return 'ok','err' end
            if req.operation == 'mixed' then req:defer() return nil,'err' end
            local reply = req:defer()
            local ok, why = reply:send(string.rep('!',65537))
            assert(not ok and why == 'too_large')
            assert(reply:send(''))
        end)
    "#,
    );
    plugin(
        &f,
        "client",
        r#"
        s.watch({entry='one'}, function(view)
            if #view.plugins == 0 then return end
            local link = assert(s.bind(view.plugins[1].registered[1].instance))
            assert(link:call('bad','private sentinel',{},function(bytes, err)
                assert(not bytes and err == 'handler_error')
                local count = 0
                local function invalid(value, reason)
                    assert(not value and reason == 'handler_error')
                    count = count + 1
                end
                assert(link:call('extra','',{},invalid))
                assert(link:call('mixed','',{},invalid))
                assert(link:call('large','',{},function(bytes, err)
                    assert(not bytes and err == 'response_too_large')
                    assert(link:call('ok','',{},function(bytes, err)
                        assert(count == 2 and bytes == '' and not err)
                        report('continued')
                    end))
                end))
            end))
        end)
    "#,
    );
    let host = f.start();
    let (mut diagnostic, mut continued) = (false, false);
    for _ in 0..2 {
        match next(&host) {
            HostCommand::Alert(a) => {
                let island_core::view::ViewKind::Text(text) =
                    &a.views.expanded.center.as_ref().unwrap().kind
                else {
                    panic!("expected a banner")
                };
                assert!(
                    text.content.contains("服务请求处理失败")
                        && !text.content.contains("private sentinel")
                );
                diagnostic = true;
            }
            HostCommand::Upsert(a) if &*a.id.id == "continued" => continued = true,
            other => panic!("unexpected command {other:?}"),
        }
    }
    assert!(diagnostic && continued);
    assert!(
        host.diagnostics()
            .plugins
            .iter()
            .flat_map(|p| &p.recent_log)
            .all(|e| !e.message.contains("private sentinel"))
    );
}
