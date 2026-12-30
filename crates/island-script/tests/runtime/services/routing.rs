use super::{Fixture, SETUP, expect_activity, send_event};

fn plugin(f: &Fixture, id: &str, body: &str) {
    f.plugin(id, &format!("{SETUP}{body}"));
}

#[test]
fn shared_protocol_routes_binary_payloads_to_each_selected_instance() {
    let f = Fixture::new();
    for id in ["left", "right"] {
        plugin(
            &f,
            id,
            r#"
            s.register({entry='main', protocol='echo/1'}, function(req)
                assert(req.operation == 'echo')
                assert(req.payload == s.identity .. '\000\255\128' .. req.peer)
                return req.payload
            end)
            "#,
        );
    }
    plugin(
        &f,
        "client",
        r#"
        s.watch({protocol='echo/1'}, function(view)
            if #view.plugins ~= 2 then return end
            assert(view.plugins[1].identity ~= view.plugins[2].identity)
            local pending = 2
            for _, p in ipairs(view.plugins) do
                local link = assert(s.bind(p.registered[1].instance))
                local bytes = p.identity .. '\000\255\128' .. s.identity
                local request
                request = assert(link:call('echo', bytes, {}, function(result, err)
                    assert(request and err == nil and result == bytes)
                    assert(link:close() and not link:close())
                    pending = pending - 1
                    if pending == 0 then report('echoed') end
                end))
            end
        end)
        "#,
    );
    expect_activity(&f.start(), "echoed");
}

#[test]
fn private_entry_defers_two_calls_without_blocking_and_answers_in_reverse() {
    let f = Fixture::new();
    plugin(
        &f,
        "source",
        r#"
        local pending = {}
        s.register({entry='private'}, function(req)
            local remaining = req:remaining_ms()
            assert(req.operation == 'read' and remaining > 0 and remaining <= 10000)
            pending[req.payload] = req:defer()
            if pending.first and pending.second then report('pending') end
        end)
        island.on('release', function()
            local key = pending.second and 'second' or 'first'
            local reply = pending[key]
            pending[key] = nil
            assert(reply:send('answer-' .. key) and not reply:send('duplicate'))
        end)
        "#,
    );
    plugin(
        &f,
        "client",
        r#"
        s.watch({id='source', entry='private'}, function(view)
            local p = view.plugins[1]
            if not p then return end
            local entry = p.registered[1]
            assert(entry.protocol == nil)
            local link = assert(s.bind(entry.instance))
            local function read(key)
                return assert(link:call('read', key, {timeout_ms=10000}, function(bytes, err)
                    assert(err == nil and bytes == 'answer-' .. key)
                    report(key)
                end))
            end
            local first, second
            island.on('probe', function()
                assert(first and second)
                report('free')
            end)
            first = read('first')
            second = read('second')
        end)
        "#,
    );
    let host = f.start();
    expect_activity(&host, "pending");
    send_event(&host, "client", "probe");
    expect_activity(&host, "free");
    for id in ["second", "first"] {
        send_event(&host, "source", "release");
        expect_activity(&host, id);
    }
}

#[test]
fn independent_adapter_translates_between_protocols_under_its_own_identity() {
    let f = Fixture::new();
    plugin(
        &f,
        "backend",
        r#"
        s.register({entry='main', protocol='vendor/2'}, function(req)
            assert(req.operation == 'upper')
            return req.peer .. ':' .. req.payload:upper()
        end)
        "#,
    );
    plugin(
        &f,
        "adapter",
        r#"
        s.watch({protocol='vendor/2'}, function(view)
            local p = view.plugins[1]
            if not p then return end
            local link = assert(s.bind(p.registered[1].instance))
            s.register({entry='public', protocol='format/1'}, function(req)
                assert(req.operation == 'title')
                local options = {timeout_ms=req:remaining_ms()}
                local reply = req:defer()
                assert(link:call('upper', '[' .. req.payload .. ']', options, function(bytes, err)
                    local prefix = s.identity .. ':'
                    assert(err == nil and bytes:sub(1, #prefix) == prefix)
                    assert(reply:send(bytes:sub(#prefix + 1)))
                end))
            end)
        end)
        "#,
    );
    plugin(
        &f,
        "client",
        r#"
        s.watch({protocol='format/1'}, function(view)
            local p = view.plugins[1]
            if not p then return end
            local link = assert(s.bind(p.registered[1].instance))
            assert(link:call('title', 'demo', {}, function(bytes, err)
                assert(err == nil and bytes == '[DEMO]')
                report('translated')
            end))
        end)
        "#,
    );
    expect_activity(&f.start(), "translated");
}
