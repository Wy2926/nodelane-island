use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WindowMode {
    Fullscreen,
    Maximized,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HidePolicy {
    pub fullscreen: bool,
    pub maximized: bool,
    /// 开启后将岛的窗口排除在截图与屏幕捕获之外。
    pub screenshot: bool,
    pub fullscreen_allowlist: Arc<[String]>,
    pub maximized_allowlist: Arc<[String]>,
}

impl Default for HidePolicy {
    fn default() -> Self {
        Self {
            fullscreen: true,
            maximized: false,
            screenshot: false,
            fullscreen_allowlist: Arc::default(),
            maximized_allowlist: Arc::default(),
        }
    }
}

/// 平台按当前窗口模式匹配白名单，命中时和普通窗口一样处理。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Foreground {
    #[default]
    Normal,
    Fullscreen,
    Maximized,
}

impl HidePolicy {
    /// 只匹配完整的可执行文件名。配置和选择器共用同一规则，不存路径或通配符。
    pub fn app_name(name: &str) -> Option<String> {
        let (stem, ext) = name.rsplit_once('.')?;
        if stem.trim().is_empty()
            || !ext.eq_ignore_ascii_case("exe")
            || name.encode_utf16().count() > 255
            || name.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|'])
            || name.chars().any(char::is_control)
        {
            return None;
        }
        // 少数字符转小写会变长，写出的名字也必须能通过同一校验。
        let name = name.to_lowercase();
        (name.encode_utf16().count() <= 255).then_some(name)
    }

    pub(super) fn effect(&self, foreground: Foreground) -> Foreground {
        match foreground {
            Foreground::Fullscreen if !self.fullscreen => Foreground::Normal,
            Foreground::Maximized if !self.maximized => Foreground::Normal,
            _ => foreground,
        }
    }

    pub fn hides_island(&self, foreground: Foreground) -> bool {
        self.fullscreen && foreground == Foreground::Fullscreen
    }
}

impl<M: TextMeasurer> Stage<M> {
    pub fn hide_policy(&self) -> &HidePolicy {
        &self.hide_policy
    }

    pub(super) fn can_hide_dock(&self) -> bool {
        self.auto_hide_dock || self.hide_policy.effect(self.foreground) == Foreground::Maximized
    }

    pub(super) fn observe_foreground(&mut self, next: Foreground) {
        // 位置通知可能连续到达。相同目标不延期，返回已确认状态则撤销切换。
        if next == self.foreground {
            self.foreground_edge = None;
        } else if self
            .foreground_edge
            .is_none_or(|(pending, _)| pending != next)
        {
            self.foreground_edge =
                Some((next, self.now.saturating_add(Duration::from_millis(150))));
        }
    }

    pub(super) fn update_visibility(&mut self) {
        // 最大化只收起 Dock，不进入 Hidden，也不打断提醒或临时岛。
        let visibility = if self.manual_hidden {
            Visibility::Paused
        } else if self.hide_policy.hides_island(self.foreground) {
            Visibility::Fullscreen
        } else {
            Visibility::Visible
        };
        let changed = visibility != self.arbiter.visibility();
        if changed {
            self.last_targets.clear();
            if visibility != Visibility::Visible {
                self.button_press = None;
                self.exit_interaction();
                self.release(false);
                self.stationary_click = None;
                self.hover = None;
                self.hover_at = None;
                self.expand_at = None;
                self.collapse_at = None;
                self.pressed = None;
            }
            self.arbiter.set_visibility(visibility, self.now);
            // 隐藏时 Dock 没有单元，换边只能按保底吸附区避让。恢复时按实际宽度重算。
            if visibility == Visibility::Visible && !self.placements.is_empty() {
                self.update_parking();
            }
        }
        // 非白名单窗口最大化时直接收成黑条，唤出后沿用移出计时。
        let bar = self.dock_bar && self.can_hide_dock()
            || self.hide_policy.effect(self.foreground) == Foreground::Maximized
                && self.dock_can_switch();
        if bar != self.dock_bar {
            self.dock_bar = bar;
            self.dock_switch_at = None;
            self.dock_exit_point = None;
        } else if !changed {
            // 唤出期间还原窗口无需重排，但要撤销离开计时。
            self.schedule_dock();
            return;
        }
        self.sync(None);
    }
}
