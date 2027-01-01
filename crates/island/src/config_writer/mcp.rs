//! 本机 MCP 入口。只在启动、偏好后台服务和配置写入线程上访问，关窗不影响监听。
use super::{ConfigWriter, read_file, update_file};
use anyhow::{Context, Result, ensure};
use island::mcp::{Server, grant_key, valid_token};
use island_core::prefs::window::{DEFAULT_MCP_PORT, McpEdit, McpItem, McpStatus};
use island_script::{
    Credentials, McpKind, PluginDiagnostics, PluginRouter, PluginSpec, Supervisor, mcp::Hub,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    path::PathBuf,
    sync::{Arc, Mutex},
};

const TOKEN: &str = "token";

#[derive(Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
struct Settings {
    enabled: bool,
    port: u16,
    grants: BTreeSet<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: false,
            port: DEFAULT_MCP_PORT,
            grants: BTreeSet::new(),
        }
    }
}

pub(crate) struct Mcp {
    path: PathBuf,
    credentials: Credentials,
    hub: Arc<Hub>,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    settings: Settings,
    loaded: bool,
    token_set: bool,
    server: Option<Server>,
    error: Option<String>,
}

impl ConfigWriter {
    pub(crate) fn start_mcp(
        &self,
        supervisor: &Supervisor,
        routes: &PluginRouter,
        credentials: Credentials,
    ) -> Result<()> {
        let path = crate::runtime_state::priorities_path()?.with_file_name("mcp.toml");
        let mcp = Arc::new(Mcp {
            path,
            credentials,
            hub: supervisor.mcp(),
            state: Mutex::default(),
        });
        ensure!(self.mcp.set(mcp.clone()).is_ok(), "MCP 入口已初始化");
        // 首次发现可能先于订阅完成。读取或绑定失败只影响本机入口。
        let mut state = mcp.state.lock().expect("MCP 入口");
        if let Err(error) = mcp.load(&mut state, routes) {
            state.error = Some(format!("{error:#}"));
        }
        Ok(())
    }

    pub(crate) fn mcp(&self) -> Option<&Mcp> {
        self.mcp.get().map(Arc::as_ref)
    }
}

fn matches(spec: &PluginSpec, key: &str) -> bool {
    spec.mcp
        .iter()
        .any(|item| grant_key(&spec.id, &spec.origin, item) == key)
}

impl Mcp {
    fn load(&self, state: &mut State, routes: &PluginRouter) -> Result<()> {
        let bytes = read_file(&self.path)?.unwrap_or_default();
        state.settings = toml::from_str(std::str::from_utf8(&bytes)?)
            .map_err(|_| anyhow::anyhow!("无法读取 mcp.toml，请修复文件后重试"))?;
        // 未选端口时保存的零值也使用固定地址。
        if state.settings.port == 0 {
            state.settings.port = DEFAULT_MCP_PORT;
        }
        state.token_set = self.credentials.has(TOKEN).context("无法读取本机凭据库")?;
        state.loaded = true;
        self.prune(state, routes)?;
        if state.settings.enabled {
            self.listen(state)?;
        }
        Ok(())
    }

    fn save(&self, settings: &Settings) -> Result<()> {
        update_file(&self.path, |_| Ok(Some(toml::to_string(settings)?)))
            .context("未能保存本机 MCP 设置")?;
        Ok(())
    }

    fn bind(&self, state: &mut State, port: u16) -> Result<Server> {
        ensure!(port != 0, "端口号须为 1–65535");
        let token = self.credentials.get(TOKEN).context("无法读取本机凭据库")?;
        state.token_set = token.is_some();
        let token = token
            .filter(|t| valid_token(t))
            .context("请先设置有效的本机令牌")?;
        Server::start(self.hub.clone(), port, token).with_context(|| {
            format!(
                "无法监听端口 {port}，请检查占用情况或更换端口。若令牌已发送给其他进程，请更换令牌"
            )
        })
    }

    fn listen(&self, state: &mut State) -> Result<()> {
        // 更换令牌必须先结束旧会话。启动和重试都只绑定保存的端口。
        state.server = None;
        state.settings.enabled = true;
        let server = self.bind(state, state.settings.port)?;
        self.save(&state.settings)?;
        server.set_grants(state.settings.grants.clone());
        state.server = Some(server);
        Ok(())
    }

    pub(crate) fn edit(&self, routes: &PluginRouter, edit: McpEdit) -> Result<()> {
        let mut state = self.state.lock().expect("MCP 入口");
        let result = self.apply(&mut state, routes, edit);
        routes.notify_diagnostics();
        result
    }

    fn apply(&self, state: &mut State, routes: &PluginRouter, edit: McpEdit) -> Result<()> {
        if !state.loaded {
            ensure!(matches!(edit, McpEdit::Retry), "请先重试读取本机 MCP 设置");
            state.error = self.load(state, routes).err().map(|e| format!("{e:#}"));
            return Ok(());
        }
        match edit {
            McpEdit::Port(port) => {
                ensure!(port != 0, "端口号须为 1–65535");
                if state.settings.port == port {
                    return Ok(());
                }
                // 先确认新端口可用且配置已落盘。失败时旧监听和已连接的会话保持有效。
                let next = Settings {
                    port,
                    ..state.settings.clone()
                };
                let server = next.enabled.then(|| self.bind(state, port)).transpose()?;
                self.save(&next)?;
                state.settings = next;
                state.server = server;
                state.publish();
                state.error = None;
                return Ok(());
            }
            McpEdit::Grant(key, true) => {
                ensure!(
                    key.split_once('@')
                        .and_then(|(id, _)| routes.plugin_spec(id))
                        .is_some_and(|spec| matches(&spec, &key)),
                    "插件来源或 MCP 声明已变化，请重新选择"
                );
                if state.settings.grants.insert(key.clone()) {
                    // 新授权先持久化，撤销则先停止交付。
                    if let Err(error) = self.save(&state.settings) {
                        state.settings.grants.remove(&key);
                        return Err(error);
                    }
                    state.publish();
                }
                return Ok(());
            }
            McpEdit::Grant(key, false) => return self.retain(state, |k| k != key),
            McpEdit::Token(Some(token)) => {
                ensure!(
                    valid_token(token.as_bytes()),
                    "请输入至少 32 个字符的随机 Bearer 令牌，不含空格"
                );
                self.credentials
                    .set(TOKEN, token.as_bytes())
                    .context("无法保存本机令牌")?;
                state.token_set = true;
                if !state.settings.enabled {
                    return Ok(());
                }
            }
            McpEdit::Token(None) | McpEdit::Enable(false) => {
                state.server = None;
                if matches!(edit, McpEdit::Token(None)) {
                    self.credentials.delete(TOKEN).context("无法删除本机令牌")?;
                    state.token_set = false;
                }
                state.settings.enabled = false;
                state.error = None;
                return self.persist(state);
            }
            McpEdit::Retry if !state.settings.enabled || state.server.is_some() => {
                self.save(&state.settings)?;
                state.error = None;
                return Ok(());
            }
            McpEdit::Enable(true) | McpEdit::Retry => {}
        }
        state.error = self.listen(state).err().map(|e| format!("{e:#}"));
        Ok(())
    }

    fn retain(&self, state: &mut State, keep: impl Fn(&str) -> bool) -> Result<()> {
        let before = state.settings.grants.len();
        state.settings.grants.retain(|key| keep(key));
        if state.settings.grants.len() != before {
            state.publish();
            self.persist(state)?;
        }
        Ok(())
    }

    // 关闭或撤销后不能因写盘失败恢复交付。保留重试入口，明确告知用户重启后的风险。
    fn persist(&self, state: &mut State) -> Result<()> {
        self.save(&state.settings).inspect_err(|_| {
            state.error = Some(
                "本次变更已生效，但未能保存。请在退出前重试，否则重启后可能恢复旧设置。".into(),
            );
        })
    }

    fn prune(&self, state: &mut State, routes: &PluginRouter) -> Result<()> {
        if state.settings.grants.is_empty() {
            return Ok(());
        }
        let snapshot = routes.diagnostics();
        if snapshot.scanning || snapshot.config_error.is_some() {
            return Ok(());
        }
        // 坏 Header 重扫时诊断目录仍指向继续运行的原代。其他入口报错不影响本项移除。
        self.retain(state, |key| {
            key.split_once('@').is_some_and(|(id, _)| {
                snapshot
                    .plugin(id)
                    .is_some_and(|plugin| matches(&plugin.spec, key))
            })
        })
    }

    pub(super) fn scanned(&self, routes: &PluginRouter) {
        let mut state = self.state.lock().expect("MCP 入口");
        if let Err(error) = self.prune(&mut state, routes) {
            tracing::warn!(%error, "清理过期 MCP 授权失败");
            routes.notify_diagnostics();
        }
    }

    pub(crate) fn uninstall(&self, id: &str) -> Result<()> {
        let prefix = format!("{id}@");
        self.retain(&mut self.state.lock().expect("MCP 入口"), |key| {
            !key.starts_with(&prefix)
        })
    }

    pub(crate) fn stop(&self) {
        self.state.lock().expect("MCP 入口").server = None;
    }

    pub(crate) fn snapshot(&self, plugins: &[PluginDiagnostics]) -> McpStatus {
        let state = self.state.lock().expect("MCP 入口");
        let mut items = Vec::new();
        for plugin in plugins {
            let spec = &plugin.spec;
            for item in spec.mcp.iter() {
                let kind = match item.kind {
                    McpKind::Tool => "工具",
                    McpKind::Resource => "资源",
                    McpKind::Prompt => "提示词",
                };
                let key = grant_key(&spec.id, &spec.origin, item);
                let mut label = format!("{kind} · {}.{}", spec.id, item.name);
                if let Some(title) = &item.title {
                    label.push_str(" · ");
                    label.push_str(title);
                }
                items.push(McpItem {
                    plugin: spec.id.as_str().into(),
                    granted: state.settings.grants.contains(&key),
                    key,
                    label,
                    description: item.description.clone(),
                });
            }
        }
        McpStatus {
            enabled: state.settings.enabled,
            listening: state.server.is_some(),
            token_set: state.token_set,
            port: state.settings.port,
            error: state.error.clone(),
            items: items.into(),
        }
    }
}

impl State {
    fn publish(&self) {
        if let Some(server) = &self.server {
            server.set_grants(self.settings.grants.clone());
        }
    }
}
