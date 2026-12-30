use super::{Fixture, SETUP, expect_activity, next, plugin, send_event};
use island_core::activity::HostCommand;
use island_script::discover;
use std::{collections::BTreeSet, fs};

#[test]
fn failed_handoff_before_worker_creation_keeps_the_new_declaration() {
    let f = Fixture::new();
    f.plugin_with_header(
        "source",
        "==Services==\nmain={protocol='example/1'}\n==/Services==\n",
        "require('island.services').register({entry='main'}, function() return '' end)",
    );
    plugin(
        &f,
        "observer",
        r#"
        s.watch({id='source'}, function(view)
            local p = assert(view.plugins[1])
            if p.runtime == 'running' then
                assert(p.registered[1].protocol == 'example/1')
                report('ready')
            elseif p.runtime == 'failed' then
                assert(not p.generation and #p.registered == 0)
                assert(p.version == '2' and p.declared[1].protocol == 'example/2')
                report('failed')
            end
        end)
    "#,
    );
    let mut host = f.start();
    expect_activity(&host, "ready");
    f.plugin_with_header(
        "source",
        "==Services==\nmain={protocol='example/2'}\n==/Services==\n",
        "",
    );
    let mut replacement = discover(&f.dir)
        .unwrap()
        .plugins
        .into_iter()
        .find(|s| s.id == "source")
        .unwrap();
    replacement.version = "2".into();
    replacement.source.clear(); // 进入新代前的路径检查失败。
    // SAFETY: The fixture and both versions are owned by this test.
    let error = unsafe { host.reload(replacement, None) }.unwrap_err();
    assert!(error.to_string().contains("missing plugin directory"));
    expect_activity(&host, "failed");
    let diagnostics = host.diagnostics();
    let source = diagnostics.plugin("source").unwrap();
    assert_eq!(source.spec.version, "2");
    assert!(
        matches!(&source.health, island_core::prefs::PluginHealth::Fatal { error } if error.contains("missing plugin directory"))
    );
}

#[test]
fn one_consumer_chooses_between_candidates_and_uses_four_independent_entries() {
    let f = Fixture::new();
    let shared = "==Services==\nmain={protocol='example/1'}\n==/Services==\n";
    fs::write(f.dir.join("config.toml"), "plugins.offline.enabled=false").unwrap();
    f.plugin_with_header("offline", shared, "error('must stay disabled')");
    f.plugin_with_header(
        "other",
        shared,
        &format!(
            "{SETUP}{}",
            r#"
        s.register({entry='main'}, function() error('not selected') end)
    "#
        ),
    );
    f.plugin_with_header(
        "chosen",
        shared,
        &format!(
            "{SETUP}{}",
            r#"
        local services, replies = {}, {}
        local count = 0
        local function provide(name, protocol)
            services[name] = s.register({entry=name, protocol=protocol}, function(req)
                assert(not replies[name] and req.payload == name and req.operation == 'read')
                replies[name] = req:defer()
                count = count + 1
                -- 四个入口都收到请求以后才答复，逐个同步调用会死锁。
                if count == 4 then
                    for _, key in ipairs({'private','v2','stats','main'}) do
                        assert(services[key]:notify('state', 'notice-' .. key) == 1)
                        assert(replies[key]:send('reply-' .. key))
                    end
                end
            end)
        end
        provide('main')
        provide('v2','example/2')
        provide('stats','metrics/7')
        provide('private')
    "#
        ),
    );
    // 测试夹具模拟在候选列表里选择来源，消费脚本没有提供者 ID 对照表。
    let chosen = discover(&f.dir)
        .unwrap()
        .plugins
        .into_iter()
        .find(|p| p.id == "chosen")
        .unwrap()
        .notification_key();
    plugin(
        &f,
        "consumer",
        &format!(
            "local preferred = '{chosen}'\n{}",
            r#"
        local function choose(plugins, identity)
            local result
            for _, p in ipairs(plugins) do
                if not identity or p.identity == identity then
                    for _, entry in ipairs(p.registered) do
                        if result then return nil end
                        result = entry
                    end
                end
            end
            return result
        end

        local watch
        watch = s.watch({}, function(view)
            for _, p in ipairs(view.plugins) do
                if p.enabled and p.runtime ~= 'running' then return end
            end
            watch:cancel()
            local shared = s.snapshot({protocol='example/1'}).plugins
            assert(#shared == 3 and not choose(shared))
            local offline
            for _, p in ipairs(shared) do
                assert(#p.declared == 1)
                if not p.enabled then
                    assert(#p.registered == 0 and p.runtime == 'stopped')
                    offline = p.identity
                end
            end
            assert(offline and not choose(shared,offline))
            local entries = {
                main=assert(choose(shared,preferred)),
                v2=assert(choose(s.snapshot({protocol='example/2'}).plugins)),
                stats=assert(choose(s.snapshot({protocol='metrics/7'}).plugins)),
                private=assert(choose(s.snapshot({identity=preferred,entry='private'}).plugins))
            }
            assert(not entries.private.protocol)
            local count, seen = 0, {}
            local function accept(actual, expected)
                assert(actual == expected and not seen[actual])
                seen[actual] = true
                count = count + 1
                if count == 8 then report('all') end
            end
            for name, entry in pairs(entries) do
                local key = name
                assert(entry.entry == key)
                local link = assert(s.bind(entry.instance))
                assert(link:subscribe('state', function(data) accept(data,'notice-' .. key) end))
                assert(link:call('read',key,{},function(data) accept(data,'reply-' .. key) end))
            end
        end)
    "#
        ),
    );
    expect_activity(&f.start(), "all");
}

#[test]
fn a_plugin_owned_job_log_and_pull_protocol_recover_a_missing_notice_and_large_result() {
    let f = Fixture::new();
    plugin(
        &f,
        "producer",
        r#"
        local job, changes = nil, {}
        local reg = s.register({entry='work'}, function(req)
            if req.operation == 'start' then
                assert(not job)
                job = 'job-1'
                changes[1] = job .. '/started'
                return job
            end
            if req.operation == 'since' then
                return table.concat(changes, ',', tonumber(req.payload)+1)
            end
            assert(req.operation == 'page' and #changes == 2)
            local id, index = req.payload:match('^(.-)/(%d+)$')
            assert(id == job)
            local i = tonumber(index)
            return string.rep(string.char(i), i < 3 and 65536 or 17)
        end)
        island.on('finish', function()
            changes[2] = job .. '/ready'
            local accepted, dropped = reg:notify('changed','2')
            assert(accepted == 0 and dropped == 0)
            report('finished')
        end)
    "#,
    );
    plugin(
        &f,
        "client",
        r#"
        s.watch({entry='work'}, function(view)
            if #view.plugins == 0 then return end
            local instance = view.plugins[1].registered[1].instance
            local link = assert(s.bind(instance))
            local job, cursor
            assert(link:subscribe('changed',function() error('unexpected replay') end))
            assert(link:call('start','',{},function(id)
                job = assert(id)
                assert(link:call('since','0',{},function(record)
                    assert(record == id .. '/started')
                    cursor = 1
                    assert(link:close())
                    report('disconnected')
                end))
            end))
            island.on('resume', function()
                local resumed = assert(s.bind(instance))
                assert(resumed:subscribe('changed',function() error('unexpected replay') end))
                local chunks = {}
                local function pull(i)
                    assert(resumed:call('page',job .. '/' .. i,{},function(data)
                        assert(#data == (i < 3 and 65536 or 17))
                        assert(data == string.rep(string.char(i),#data))
                        chunks[i] = data
                        if i < 3 then return pull(i+1) end
                        assert(#table.concat(chunks) == 131089)
                        assert(resumed:call('since',tostring(cursor),{},function(rest)
                            assert(rest == '')
                            report('complete')
                        end))
                    end))
                end
                assert(resumed:call('since',tostring(cursor),{},function(record)
                    assert(record == job .. '/ready')
                    cursor = 2
                    pull(1)
                end))
            end)
        end)
    "#,
    );
    let host = f.start();
    expect_activity(&host, "disconnected");
    send_event(&host, "producer", "finish");
    expect_activity(&host, "finished");
    send_event(&host, "client", "resume");
    expect_activity(&host, "complete");
}

#[test]
fn documented_lua_examples_run_on_real_plugin_threads() {
    fn expect_all(host: &island_script::PluginHost, ids: &[&str]) {
        let mut expected: BTreeSet<_> = ids.iter().copied().collect();
        while !expected.is_empty() {
            match next(host) {
                HostCommand::Upsert(a) => assert!(expected.remove(&*a.id.id)),
                other => panic!("example failed: {other:?}"),
            }
        }
    }

    let snippets: Vec<_> = include_str!("../../../../../docs/plugin-api/services.md")
        .split("```lua")
        .skip(1)
        .map(|s| s.split_once("```").unwrap().0)
        .collect();
    let [register, list, select, defer, counter, monitor] = snippets.as_slice() else {
        panic!("check each documented Lua example")
    };

    let f = Fixture::new();
    plugin(&f, "echo", &format!("{register}\n{defer}"));
    plugin(
        &f,
        "client",
        &format!(
            r#"
        local function print(label,n,entry)
            if entry == 'main' then return report('listed') end
            assert(label == '收到' and n == 5)
            report('answered')
        end
        {list}
        {select}
        s.watch({{entry='slow'}},function(view)
            if #view.plugins == 0 then return end
            local link = assert(s.bind(view.plugins[1].registered[1].instance))
            assert(link:call('read','delayed',{{}},function(bytes)
                assert(bytes == 'delayed')
                report('delayed')
            end))
        end)
    "#
        ),
    );
    expect_all(&f.start(), &["listed", "answered", "delayed"]);

    let pair = Fixture::new();
    pair.plugin("counter", counter);
    plugin(
        &pair,
        "monitor",
        &format!(
            r#"
        local function print(label, n)
            assert(label == '当前计数')
            report('value' .. n)
        end
        {monitor}
        island.on('increment', function()
            assert(active:call('advance','',{{}},function(bytes)
                assert(bytes == '1')
                report('confirmed')
            end))
        end)
    "#
        ),
    );
    let host = pair.start();
    expect_activity(&host, "value0");
    send_event(&host, "monitor", "increment");
    expect_all(&host, &["value1", "confirmed"]);
}
