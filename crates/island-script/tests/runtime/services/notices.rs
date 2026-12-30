use super::{Fixture, Gate, SETUP, expect_activity, send_event};

fn plugin(f: &Fixture, id: &str, body: &str) {
    f.plugin(id, &format!("{SETUP}{body}"));
}

#[test]
fn nested_notifications_wake_the_next_batch_even_with_a_nonempty_queue() {
    let f = Fixture::new();
    plugin(
        &f,
        "local",
        r#"
        local function echo(req) return req.payload end
        local reg = s.register({entry='one', protocol='example/1'}, echo)
        local other = s.register({entry='two', protocol='example/1'}, echo)
        local ok, why = reg:notify('topic','early')
        assert(not ok and why == 'unavailable')
        s.watch({entry='one'}, function(view)
            local link = assert(s.bind(view.plugins[1].registered[1].instance))
            local count = 0
            local bytes = string.rep('\000\255',32768)
            local function post(data)
                local accepted, dropped = reg:notify('topic',data)
                assert(accepted == 1 and dropped == 0)
            end
            assert(link:subscribe('topic', function(payload)
                count = count + 1
                if count == 1 then
                    assert(payload == 'first')
                    post(bytes)
                elseif count == 2 then
                    assert(payload == 'second')
                else
                    assert(count == 3 and payload == bytes)
                    report('nested')
                end
            end))
            assert(not pcall(link.subscribe, link, '', function() end))
            assert(not pcall(reg.notify, reg, 'bad ', ''))
            assert(not pcall(reg.notify, reg, 'topic', 123))
            assert(other:notify('topic','wrong entry') == 0)
            assert(reg:notify('Topic','wrong topic') == 0)
            local sent, err = reg:notify('topic',bytes .. '!')
            assert(not sent and err == 'too_large')
            post('first')
            post('second')
            assert(count == 0)
        end)
    "#,
    );
    expect_activity(&f.start(), "nested");
}

#[test]
fn cancellation_closing_and_withdrawal_purge_pending_deliveries() {
    let f = Fixture::new();
    plugin(
        &f,
        "local",
        r#"
        local function echo(req) return req.payload end
        local reg = s.register({entry='one'}, echo)
        local watch
        watch = s.watch({entry='one'}, function(view)
            watch:cancel()
            local instance = view.plugins[1].registered[1].instance
            local link = assert(s.bind(instance))
            local function forbidden() error('stale notification') end
            local subs = {}
            for i=1,64 do subs[i] = assert(link:subscribe('topic',forbidden)) end
            local extra, why = link:subscribe('extra', forbidden)
            assert(not extra and why == 'busy')
            local accepted, dropped = reg:notify('topic','cancel')
            assert(accepted == 64 and dropped == 0)
            for i=1,64 do assert(subs[i]:cancel() and not subs[i]:cancel()) end
            local sub = assert(link:subscribe('topic', forbidden))
            assert(reg:notify('topic','close') == 1)
            assert(link:close() and not sub:cancel())
            local stale, err = link:subscribe('topic',forbidden)
            assert(not stale and err == 'closed')

            local other = assert(s.bind(instance, function()
                local replacement = s.snapshot({entry='one'}).plugins[1].registered[1].instance
                assert(replacement ~= instance)
                local new = assert(s.bind(replacement))
                local first, second
                first = assert(new:subscribe('topic', function(data)
                    assert(data == 'new' and first:cancel() and second:cancel())
                    assert(new:call('check','ok',{},function(result)
                        assert(result == 'ok')
                        report('complete')
                    end))
                end))
                second = assert(new:subscribe('topic', forbidden))
                assert(reg:notify('topic','new') == 2)
            end))
            assert(other:subscribe('topic',forbidden))
            assert(reg:notify('topic','withdraw') == 1)
            assert(reg:cancel())
            local n, reason = reg:notify('topic','stale')
            assert(not n and reason == 'unavailable')
            reg = s.register({entry='one'}, echo)
            assert(reg:notify('topic','no listeners') == 0)
        end)
    "#,
    );
    expect_activity(&f.start(), "complete");
}

#[test]
fn callbacks_waiting_for_loss_dispatch_still_count_toward_the_subscription_limit() {
    let f = Fixture::new();
    plugin(
        &f,
        "both",
        r#"
        local function echo(req) return req.payload end
        local first = s.register({entry='one'}, echo)
        s.register({entry='two'}, echo)
        local watch
        watch = s.watch({identity=s.identity}, function()
            watch:cancel()
            local function target(entry)
                return s.snapshot({entry=entry}).plugins[1].registered[1].instance
            end
            local b = assert(s.bind(target('two')))
            local a = assert(s.bind(target('one'), function()
                assert(b:subscribe('x', function() end))
                report('reclaimed')
            end))
            for i=1,64 do
                assert(a:subscribe('x', function() end))
            end
            assert(first:cancel())
            local sub, err = b:subscribe('x', function() end)
            assert(not sub and err == 'busy')
        end)
    "#,
    );
    expect_activity(&f.start(), "reclaimed");
}

#[test]
fn a_slow_recipient_has_a_bounded_queue_and_cannot_block_others_or_requests() {
    let subscribed = Gate::new();
    let release = Gate::new();
    let f = Fixture::new();
    plugin(
        &f,
        "source",
        r#"
        local reg
        reg = s.register({entry='one'}, function(req)
            assert(req.operation == 'last')
            local accepted, dropped = reg:notify('wave','65')
            assert(accepted == 1 and dropped == 1)
            return 'answered'
        end)
        island.on('flood', function()
            for i=1,64 do
                local n, dropped = reg:notify('wave', tostring(i))
                assert(n == 1 and dropped == 0)
            end
            report('full')
        end)
    "#,
    );
    plugin(
        &f,
        "slow",
        &format!(
            r#"
        local ffi = require 'ffi'
        ffi.cdef [[ int SetEvent(void*); unsigned long WaitForSingleObject(void*, unsigned long); ]]
        s.watch({{entry='one'}}, function(view)
            if #view.plugins == 0 then return end
            local link = assert(s.bind(view.plugins[1].registered[1].instance))
            local count = 0
            assert(link:subscribe('wave', function(bytes)
                count = count + 1
                assert(count <= 64 and bytes == tostring(count))
                if count == 64 then report('drained') end
            end))
            assert(ffi.C.SetEvent(ffi.cast('void*', {})) ~= 0)
            assert(ffi.C.WaitForSingleObject(ffi.cast('void*', {}), 5000) == 0)
        end)
    "#,
            subscribed.raw(),
            release.raw()
        ),
    );
    plugin(
        &f,
        "fast",
        r#"
        island.on('join', function()
            local link = assert(s.bind(s.snapshot({entry='one'}).plugins[1].registered[1].instance))
            local notified, answered
            local function check()
                if notified and answered then report('served') end
            end
            assert(link:subscribe('wave',function(bytes)
                assert(bytes == '65' and not notified)
                notified = true
                check()
            end))
            assert(link:call('last','',{},function(bytes)
                assert(bytes == 'answered')
                answered = true
                check()
            end))
        end)
    "#,
    );
    let host = f.start();
    subscribed.wait();
    send_event(&host, "source", "flood");
    expect_activity(&host, "full");
    send_event(&host, "fast", "join");
    expect_activity(&host, "served");
    release.open();
    expect_activity(&host, "drained");
}

#[test]
fn subscription_precedes_query_and_protocol_revision_rejects_an_older_reply() {
    let f = Fixture::new();
    plugin(
        &f,
        "source",
        r#"
        local reg, first
        reg = s.register({entry='one'}, function(req)
            if req.operation == 'read' then
                first = req:defer()
                assert(reg:notify('state','2') == 1)
            else
                assert(req.operation == 'ack')
                assert(first:send('1'))
                return ''
            end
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
            local revision = 0
            local function apply(payload)
                revision = math.max(revision, tonumber(payload))
            end
            assert(link:subscribe('state',function(bytes)
                apply(bytes)
                assert(link:call('ack','',{},function() end))
            end))
            assert(link:call('read','',{},function(bytes)
                assert(bytes == '1')
                apply(bytes)
                assert(revision == 2)
                report('current')
            end))
        end)
    "#,
    );
    expect_activity(&f.start(), "current");
}
