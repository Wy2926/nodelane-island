use super::support::{Fixture, Gate, next, send_event};
use island_core::activity::HostCommand;
use island_script::PluginHost;

#[path = "services/failures.rs"]
mod failures;
#[path = "services/lifecycle.rs"]
mod lifecycle;
#[path = "services/notices.rs"]
mod notices;
#[path = "services/routing.rs"]
mod routing;
#[path = "services/scenarios.rs"]
mod scenarios;

const SETUP: &str = r#"
    local s = require "island.services"
    local function report(id) island.activity {id=id} end
"#;

fn plugin(f: &Fixture, id: &str, body: &str) {
    f.plugin(id, &format!("{SETUP}{body}"));
}

#[track_caller]
fn expect_activity(host: &PluginHost, id: &str) {
    match next(host) {
        HostCommand::Upsert(a) => assert_eq!(&*a.id.id, id),
        other => panic!("expected {id}, received {other:?}"),
    }
}

#[test]
fn catalog_separates_claims_and_instances_and_rechecks_cancellation() {
    let f = Fixture::new();
    f.plugin_with_header(
        "source",
        "==Services==\nmain = {protocol='example/1'}\noptional = {}\n==/Services==\n",
        &format!(
            "{SETUP}{}",
            r#"
        local function echo(req) return req.payload end
        assert(not pcall(s.register, {entry='main', protocol='other'}, echo))
        assert(not pcall(s.register, {entry='..'}, echo))
        assert(not pcall(s.register, {entry='x', protocol=1}, echo))
        assert(not pcall(s.register, {entry='x', extra='x'}, echo))
        assert(not pcall(s.snapshot, {protcol='example/1'}))
        local active = s.register({entry='main'}, echo)
        assert(not pcall(s.register, {entry='main'}, echo))
        s.register({entry='dynamic'}, echo)
        local own = s.snapshot({identity=s.identity}).plugins[1]
        assert(own.runtime == 'starting' and #own.registered == 0 and #own.declared == 2)
        island.on('withdraw', function()
            assert(active:cancel() and not active:cancel())
        end)
        island.on('replace', function()
            s.register({entry='main', protocol='example/1'}, echo)
            assert(not active:cancel())
        end)
        "#
        ),
    );
    f.plugin(
        "reader",
        &format!(
            "{SETUP}{}",
            r#"
        local first, second, old, count
        first = s.watch({protocol='example/1'}, function(view)
            assert(not view.scanning)
            local p = view.plugins[1]
            if not p or p.runtime ~= 'running' then return end
            assert(#view.plugins == 1 and p.enabled and p.id == 'source')
            assert(p.identity ~= s.identity and #p.declared == 1 and not p.declared[1].instance)
            if #p.registered == 0 then
                assert(old)
                return report('withdrawn')
            end
            assert(#p.registered == 1 and p.registered[1].entry == 'main')
            local raw = s.snapshot({id='source', entry='dynamic'}).plugins[1]
            assert(raw.identity == p.identity and #raw.declared == 0)
            assert(not raw.registered[1].protocol and raw.registered[1].instance)
            local same = s.snapshot({identity=p.identity, protocol='example/1'}).plugins[1]
            local instance = p.registered[1].instance
            assert(type(p.generation) == 'userdata' and same.generation == p.generation)
            assert(p.generation ~= instance and not pcall(s.bind,p.generation))
            assert(same.registered[1].instance == instance)
            assert(#s.snapshot({id='reader', identity=p.identity}).plugins == 0)
            if old then
                assert(old ~= instance and first:cancel() and not first:cancel())
                assert(count == 0)
                report('replaced')
            else
                old = instance
                count = 0
                assert(second:cancel())
                view.plugins[1] = nil
                report('ready')
            end
        end)
        second = s.watch({protocol='example/1'}, function()
            if count then count = count + 1 end
        end)
        "#
        ),
    );
    let host = f.start();
    expect_activity(&host, "ready");
    send_event(&host, "source", "withdraw");
    expect_activity(&host, "withdrawn");
    send_event(&host, "source", "replace");
    expect_activity(&host, "replaced");
}

#[test]
fn initializing_provider_is_not_callable_and_hosts_do_not_share_registries() {
    let started = Gate::new();
    let release = Gate::new();
    let f = Fixture::new();
    f.plugin(
        "source",
        &format!(
            r#"{SETUP}
        local ffi = require 'ffi'
        ffi.cdef [[ int SetEvent(void*); unsigned long WaitForSingleObject(void*, unsigned long); ]]
        s.register({{entry='x'}}, function() return '' end)
        assert(ffi.C.SetEvent(ffi.cast('void*', {})) ~= 0)
        assert(ffi.C.WaitForSingleObject(ffi.cast('void*', {}), 10000) == 0)
    "#,
            started.raw(),
            release.raw()
        ),
    );
    f.plugin(
        "reader",
        &format!(
            "{SETUP}{}",
            r#"
        s.watch({id='source'}, function(snapshot)
            local p = assert(snapshot.plugins[1])
            if p.runtime == 'starting' then
                assert(#p.registered == 0)
                report('starting')
            else
                assert(p.runtime == 'running' and p.registered[1].entry == 'x')
                report('running')
            end
        end)
    "#
        ),
    );
    let host = f.start();
    started.wait();
    expect_activity(&host, "starting");
    let separate = Fixture::new();
    separate.plugin(
        "reader",
        &format!(
            "{SETUP}{}",
            r#"
        assert(#s.snapshot({id='source'}).plugins == 0)
        s.watch({}, function(snapshot)
            assert(#snapshot.plugins == 1 and snapshot.plugins[1].identity == s.identity)
            report('alone')
        end)
    "#
        ),
    );
    let other = separate.start();
    expect_activity(&other, "alone");
    release.open();
    expect_activity(&host, "running");
}

#[test]
fn retired_generation_cannot_read_or_publish_during_unload() {
    let done = Gate::new();
    let f = Fixture::new();
    f.plugin(
        "old",
        &format!(
            r#"{SETUP}
        local ffi = require 'ffi'
        ffi.cdef [[ int SetEvent(void*); ]]
        island.on('unload', function()
            assert(not pcall(s.snapshot))
            assert(not pcall(s.watch, {{}}, function() end))
            assert(not pcall(s.register, {{entry='old'}}, function() return '' end))
            assert(ffi.C.SetEvent(ffi.cast('void*', {})) ~= 0)
        end)
        report('loaded')
    "#,
            done.raw()
        ),
    );
    let mut host = f.start();
    expect_activity(&host, "loaded");
    assert_eq!(host.unload("old"), island_script::UnloadResult::Exited);
    done.wait();
}

#[test]
fn runtime_entries_and_watches_are_bounded_and_release_capacity() {
    let f = Fixture::new();
    f.plugin(
        "bounded",
        &format!(
            "{SETUP}{}",
            r#"
        local registrations, watches = {}, {}
        local function empty() return '' end
        for i=1,64 do
            registrations[i] = s.register({entry=tostring(i)}, empty)
            watches[i] = s.watch({}, function() error('cancelled watch ran') end)
        end
        assert(not pcall(s.register, {entry='more'}, empty))
        assert(not pcall(s.watch, {}, empty))
        for i=1,64 do assert(watches[i]:cancel()) end
        assert(registrations[1]:cancel())
        s.register({entry='more'}, empty)
        s.watch({}, function(view)
            assert(#view.plugins[1].registered == 64)
            report('bounded')
        end)
    "#
        ),
    );
    let host = f.start();
    expect_activity(&host, "bounded");
}
