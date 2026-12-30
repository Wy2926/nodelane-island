use super::*;

#[test]
fn filtered_watch_ignores_other_entries_and_sees_safe_mode_release() {
    let _session = SESSION.lock().unwrap_or_else(|e| e.into_inner());
    let root = Temp::new();
    let plugins = root.0.join("config/plugins");
    fs::create_dir(root.0.join("state")).unwrap();
    fs::write(root.0.join("state/initializing.plugin"), "source\n").unwrap();
    let write = |extra: &str| {
        write_entry_with_header(
            &plugins,
            "source.lua",
            "source",
            &format!("==Services==\nmain = {{}}\n{extra}==/Services==\n"),
            "require('island.services').register({entry='main'}, function() return '' end)",
        );
    };
    write("");
    write_entry(
        &plugins,
        "observer.lua",
        "observer",
        r#"
        local s = require 'island.services'
        local seen = 0
        s.watch({id='source', entry='main'}, function(view)
            local p = assert(view.plugins[1])
            assert(#p.declared == 1 and p.enabled)
            if p.runtime == 'safe_mode' then
                assert(#p.registered == 0)
                seen = seen + 1
            elseif p.runtime == 'running' then
                assert(#p.registered == 1 and seen == 1)
                island.activity {priority=23}
            end
        end)
        s.watch({id='source'}, function(view)
            local p = assert(view.plugins[1])
            if p.runtime == 'safe_mode' then
                assert(seen == 1)
                island.activity {priority=20+#p.declared}
            end
        end)
    "#,
    );
    let rt = Runtime::open(&root.0);
    rt.until(|i| upsert(i, "observer", 21));
    write("extra = {}\n");
    rt.until(|i| upsert(i, "observer", 22));
    assert!(
        rt.host
            .as_ref()
            .unwrap()
            .clear_safe_mode_and_reload("source")
    );
    rt.until(|i| upsert(i, "observer", 23));
}

#[test]
fn service_watch_tracks_disabled_reloaded_failed_and_removed_providers() {
    let _session = SESSION.lock().unwrap_or_else(|e| e.into_inner());
    let root = Temp::new();
    let plugins = root.0.join("config/plugins");
    write_entry_with_header(
        &plugins,
        "source.lua",
        "source",
        "==Services==
main = {protocol='example/1'}
==/Services==
==Settings==
fail = {type='toggle', label='Fail', default=false}
==/Settings==
",
        r#"
        local s = require 'island.services'
        s.register({entry='main'}, function(req) return '' end)
        if island.settings.fail then error('initialization failed') end
        "#,
    );
    write_entry(
        &plugins,
        "observer.lua",
        "observer",
        r#"
        local s = require 'island.services'
        local identity, first, first_generation, last
        local function report(n)
            if last == n then return end
            last = n
            island.activity {priority=n}
        end
        s.watch({id='source'}, function(snapshot)
            if snapshot.scanning then return end
            local p = snapshot.plugins[1]
            if not p then return report(16) end
            assert(#snapshot.plugins == 1 and p.id == 'source')
            assert(p.name == 'source' and p.version == '1')
            identity = identity or assert(p.identity)
            assert(p.identity == identity)
            local d = p.declared[1]
            assert(#p.declared == 1 and d.entry == 'main' and d.protocol == 'example/1')
            assert(d.instance == nil)
            if p.runtime == 'running' then
                local r = p.registered[1]
                assert(p.enabled and #p.registered == 1 and r.entry == d.entry)
                assert(r.protocol == d.protocol and r.instance)
                first = first or r.instance
                first_generation = first_generation or assert(p.generation)
                assert((first == r.instance) == (first_generation == p.generation))
                report(first == r.instance and 12 or 13)
            elseif p.runtime == 'stopped' and p.enabled == false then
                assert(#p.registered == 0)
                report(first and 14 or 11)
            elseif p.runtime == 'failed' then
                assert(p.enabled and #p.registered == 0)
                report(15)
            end
        end)
        "#,
    );
    let config = root.0.join("config/config.toml");
    let disabled = "[plugins.source]\nenabled=false";
    fs::write(&config, disabled).unwrap();
    let rt = Runtime::open(&root.0);
    let observe = |priority| {
        rt.until(|i| upsert(i, "observer", priority));
    };
    observe(11);
    assert!(rt.routes.generation("source").is_none());

    fs::write(&config, "[plugins.source]\nenabled=true").unwrap();
    observe(12);
    let old = rt.routes.generation("source").unwrap().handle;
    rt.host.as_ref().unwrap().reload_plugin("source");
    observe(13);
    assert_ne!(rt.routes.generation("source").unwrap().handle, old);

    fs::write(&config, disabled).unwrap();
    observe(14);
    fs::write(
        &config,
        "[plugins.source]\nenabled=true\nsettings.fail=true",
    )
    .unwrap();
    observe(15);
    fs::remove_file(plugins.join("source.lua")).unwrap();
    observe(16);
}

#[test]
fn reenabled_consumer_queries_current_state_without_replaying_notifications() {
    let _session = SESSION.lock().unwrap_or_else(|e| e.into_inner());
    let root = Temp::new();
    let plugins = root.0.join("config/plugins");
    write_entry(
        &plugins,
        "source.lua",
        "source",
        r#"
        local s = require 'island.services'
        local version = 0
        local reg = s.register({entry='main', protocol='state/1'}, function(req)
            assert(req.operation == 'read')
            return tostring(version)
        end)
        island.on('advance', function()
            version = version + 1
            local accepted, dropped = reg:notify('changed', tostring(version))
            assert(dropped == 0)
            island.activity {priority=40 + accepted}
        end)
        "#,
    );
    write_entry(
        &plugins,
        "observer.lua",
        "observer",
        r#"
        local s = require 'island.services'
        local initial, received = nil, 0
        s.watch({protocol='state/1'}, function(view)
            local p = view.plugins[1]
            if not p then return end
            local link = assert(s.bind(p.registered[1].instance))
            assert(link:subscribe('changed', function(payload)
                received = received + 1
                assert(received == 1 and tonumber(payload) == initial + 1)
                island.activity {priority=20 + tonumber(payload)}
            end))
            assert(link:call('read', '', {}, function(payload, err)
                assert(err == nil and received == 0)
                initial = tonumber(payload)
                island.activity {priority=10 + initial}
            end))
        end)
        "#,
    );
    let config = root.0.join("config/config.toml");
    let rt = Runtime::open(&root.0);
    // 查询和通知分别以 10、20 加版本号回报，提供方以 40 加入队数回报。
    rt.until(|i| upsert(i, "observer", 10));
    let source = rt.routes.generation("source").unwrap().handle;
    rt.post("source", "advance");
    rt.until_upserts(&[("source", 41), ("observer", 21)]);

    fs::write(&config, "[plugins.observer]\nenabled=false").unwrap();
    rt.wait_for_diagnostics(|s| {
        !s.scanning
            && s.plugin("observer")
                .is_some_and(|p| !p.spec.policy.enabled && p.generation.is_none())
    });
    rt.post("source", "advance");
    rt.until(|i| upsert(i, "source", 40));

    fs::write(&config, "[plugins.observer]\nenabled=true").unwrap();
    rt.until(|i| upsert(i, "observer", 12));
    rt.post("source", "advance");
    rt.until_upserts(&[("source", 41), ("observer", 23)]);
    assert_eq!(rt.routes.generation("source").unwrap().handle, source);
}
