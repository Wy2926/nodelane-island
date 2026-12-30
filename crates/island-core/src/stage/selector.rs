use super::*;
use crate::view::{TextStyle, View};

// 每个簇都为锚点和正在交接的展开体各留一位。
const MAX_ROWS: usize = scene::MAX_CLUSTER_BLOBS - 2;
const PANEL_WIDTH: f32 = 235.;

#[derive(Default)]
pub(super) struct Selector {
    order: u64,
    choices: Vec<ActivityId>,
    pub(super) top: usize,
    visible: usize,
    up: bool,
}

impl Selector {
    pub(super) fn rows(&self) -> &[ActivityId] {
        &self.choices[self.top..self.top + self.visible]
    }
}

impl<M: TextMeasurer> Stage<M> {
    pub fn set_activity_hotkeys(&mut self, keys: BTreeMap<ActivityId, crate::Hotkey>) {
        if self.activity_hotkeys != keys {
            self.activity_hotkeys = keys;
            self.cache
                .retain(|k, _| !matches!(k.form, Form::Compact(CompactKind::More, _)));
            if self.more_open() {
                self.sync(None);
            }
        }
    }

    pub(super) fn more_views(
        &self,
        id: &ActivityId,
        views: &ActivityViews,
        gap: f32,
    ) -> ActivityViews {
        let mut icon = views.plugin_icon();
        icon.common.shrink = false;
        let name = View::text(self.arbiter.plugin_name(&id.plugin), TextStyle::Label);
        let key = self.activity_hotkeys.get(id).map(ToString::to_string);
        ActivityViews {
            compact_leading: Some(View::hstack(gap, vec![icon, name])),
            compact_trailing: Some(View::text(
                key.as_deref().unwrap_or("—"),
                TextStyle::Caption,
            )),
            ..Default::default()
        }
    }

    /// 主窗口常驻入口，即使当前没有可选活动。预览和临时窗口不预留这个位置。
    pub fn pin_more(&mut self) {
        self.more_pinned = true;
        self.sync(None);
    }

    pub fn more_open(&self) -> bool {
        !self.selectors.is_empty()
    }

    pub fn more_open_at(&self, anchor: Anchor) -> bool {
        self.selectors.contains_key(&anchor.parent())
    }

    pub(super) fn more_ready(&self, id: BlobId) -> bool {
        self.body(&id).is_some_and(|body| {
            crate::content::more_opacity(body) == 1. && !self.content.more_moving(body)
        })
    }

    pub(super) fn has_more(&self, anchor: Anchor) -> bool {
        anchor == Anchor::Dock
            && self.arbiter.demand_candidates().len() > self.arbiter.on_demand().len()
            || self
                .segments(&BlobId::Anchor(anchor))
                .any(|s| matches!(s.kind, SegmentKind::Overflow(_)))
    }

    pub(super) fn toggle_dock_more(&mut self) {
        let anchor = Anchor::Dock;
        if self.pointer_captured()
            || self.editing()
            || self.menu_open()
            || self.is_transient()
            || !self.arbiter.allows_anchor_click(anchor)
        {
            return;
        }
        if self.auto_hide(anchor).is_bar() {
            self.wake_anchor(anchor);
            self.sync(None);
        }
        self.toggle_more(anchor, None);
        if self.more_open_at(anchor) {
            self.awaiting_pointer
                .insert(anchor, Owner::Overflow(anchor));
            self.hold_reading();
        }
    }

    pub(super) fn toggle_more(&mut self, anchor: Anchor, point: Option<Point>) {
        let anchor = anchor.parent();
        if self.more_open_at(anchor) {
            self.close_at(anchor);
        } else if self.arbiter.allows_anchor_click(anchor) && self.has_more(anchor) {
            if self.has_transient_at(anchor) {
                self.dismiss_transient(self.now);
            }
            self.stationary_click = point.map(|p| (BlobId::Anchor(anchor), p));
            self.arbiter.open_more(anchor, self.now);
            // 给每组预留连续的行 Z 序，交叠时后打开的列表优先。
            self.selectors.insert(
                anchor,
                Selector {
                    order: self.order,
                    ..Default::default()
                },
            );
            self.order += MAX_ROWS as u64;
            self.sync(None);
        }
    }

    pub(super) fn reconcile_selectors(&mut self) {
        while let Some(anchor) = self
            .selectors
            .keys()
            .copied()
            .find(|&a| self.arbiter.decision().expanded(a) != Some(&Owner::Overflow(a)))
        {
            self.clear_more(anchor);
        }
    }

    pub(super) fn clear_more(&mut self, anchor: Anchor) {
        let anchor = anchor.parent();
        if self.selectors.remove(&anchor).is_some() {
            self.cancel_row_press(anchor);
            self.collapse_at.remove(&anchor);
            if anchor == Anchor::Dock
                && self.cursor.is_none()
                && !self.awaiting_pointer.contains_key(&anchor)
            {
                self.arbiter.dock_hover(false, self.now);
            }
        }
    }

    // 替换或调序后，松手不能落到同一行的新主人；其他组的手势仍然有效。
    fn cancel_row_press(&mut self, anchor: Anchor) {
        let row = |hit: &Hit| hit.blob.more() && hit.blob.moves_with(anchor);
        self.pressed.take_if(|p| row(&p.hit));
        self.button_press.take_if(|p| row(&p.hit));
        if self
            .hover
            .as_ref()
            .is_some_and(|h| h.blob.moves_with(anchor))
        {
            self.wheel_delta = 0;
        }
    }

    pub(super) fn more_rows(&mut self, target: &Target) -> Option<Vec<Target>> {
        let parent = *target.id.anchor();
        let base = target.rect;
        let entry = target
            .segments
            .iter()
            .find(|s| s.owner == Owner::Overflow(parent))?;
        let mut choices: Vec<_> = self
            .arbiter
            .decision()
            .members(parent)
            .iter()
            .filter_map(|owner| {
                let Owner::Activity(id) = owner else {
                    return None;
                };
                (!target.segments.iter().any(|s| &s.owner == owner)).then(|| id.clone())
            })
            .collect();
        if parent == Anchor::Dock {
            // 已经归位的按需项也在 Dock 顺序里，只补上尚未唤出的候选。
            choices.extend(
                self.arbiter
                    .demand_candidates()
                    .iter()
                    .filter(|id| !self.arbiter.on_demand().contains(id))
                    .cloned(),
            );
        }
        let edge = self.edge(parent);
        let side = edge.is_some_and(DockEdge::vertical);
        let left = edge == Some(DockEdge::Left);
        let viewport = self.anchor_viewport(parent);
        let work = viewport.work;
        let mut c = self.metrics();
        let row_step = c
            .compact_height
            .min((work.height - 2. * crate::TOP_MARGIN).max(1.));
        // 相邻行的圆角重叠成直边，保留各行独立的内容、手势与导航身份。
        let radius = row_step * 0.25;
        let available = work.width - 2. * crate::TOP_MARGIN - if side { base.width } else { 0. };
        let width = PANEL_WIDTH
            .min(ExpandedSize::width_limit(viewport.monitor.width))
            .min(available)
            .max(1.);
        if width < PANEL_WIDTH {
            c.compact_padding_x.get_or_insert(6.);
        }
        let size = Size::new(width, row_step + 2. * radius);
        let cy = base.midpoint().y + entry.rect.midpoint().y;
        let count = choices.len().min(MAX_ROWS);
        let (bottom, room) = if side {
            // 首行向内，沿锚点钳制后的中心决定其余行伸向哪一侧。
            let first = viewport.side_rect(base, cy, size, left, false, -radius);
            let above = first.y - work.y - crate::TOP_MARGIN;
            let below = work.bottom() - crate::TOP_MARGIN - first.bottom();
            (above > below, row_step + above.max(below))
        } else {
            let above = base.y.min(work.bottom()) - work.y - crate::TOP_MARGIN - radius;
            let below = work.bottom() - crate::TOP_MARGIN - base.bottom() - radius;
            // 自由停放优先向下；放不下整列时选余量较大的一侧，避免列表越界。
            let up = match edge {
                None => below < row_step * count as f32 && above > below,
                Some(edge) => edge == DockEdge::Bottom,
            };
            (up, if up { above } else { below })
        };
        let visible = count.min((room / row_step) as usize);
        if visible == 0 {
            return None;
        }
        let s = self.selectors.get_mut(&parent)?;
        let changed = choices != s.choices || visible != s.visible || s.up != bottom;
        if changed {
            if let Some(first) = s.rows().first()
                && let Some(index) = choices.iter().position(|id| id == first)
            {
                s.top = index;
            }
            s.top = s.top.min(choices.len() - visible);
            s.visible = visible;
            s.choices = choices;
            s.up = bottom;
        }
        // 第零行总是紧邻三点，向上展开时镜像生长方向和翻行提示。
        let has_prev = s.top > 0;
        let has_next = s.top + visible < s.choices.len();
        let order = s.order;
        if changed {
            self.cancel_row_press(parent);
        }
        let origin = if side {
            Rect::new(
                if left { base.right() - 1. } else { base.x },
                cy - entry.rect.height * 0.5,
                1.,
                entry.rect.height,
            )
        } else {
            Rect::new(
                base.midpoint().x + entry.rect.x,
                if bottom { base.y } else { base.bottom() - 1. },
                entry.rect.width,
                1.,
            )
        };
        let mut rect = if side {
            viewport.side_rect(base, cy, size, left, false, -radius)
        } else {
            let y = if bottom {
                base.y.min(work.bottom()) + radius - size.height
            } else {
                base.bottom() - radius
            };
            let mut panel = viewport.fit_rect(base.right() - width, y, size);
            if base.y >= work.bottom() {
                panel.y = work.bottom() - size.height;
            }
            panel
        };
        let mut rows = Vec::with_capacity(visible);
        let step = if bottom { -row_step } else { row_step };
        for i in 0..visible {
            let anchor = parent.row(i as u8);
            let id = self.selectors[&parent].rows()[i].clone();
            let mut row = self.segment_plan(
                Owner::Activity(id),
                Form::compact(CompactKind::More, width),
                &c,
            );
            row.rect = Rect::around(Point::default(), row.layout.size);
            let prev = i == 0 && has_prev;
            let next = i + 1 == visible && has_next;
            let (up, down) = if bottom { (next, prev) } else { (prev, next) };
            if up || down {
                layout::more_hint(
                    Arc::make_mut(&mut row.layout),
                    up,
                    down,
                    c.compact_padding_x.unwrap_or(12.),
                    &self.measurer,
                );
            }
            rows.push(Target {
                id: BlobId::Anchor(anchor),
                taskbar_slot: None,
                segments: vec![row],
                rect,
                radius,
                origin: Some(origin),
                absorbed: false,
                anchor: false,
                z: (3, order + i as u64 + 1),
                stroke: None,
            });
            rect.y += step;
        }
        Some(rows)
    }

    pub(super) fn avoid_more(&self, rows: &[Target], targets: &mut [Target]) {
        if self.parks.is_empty() {
            return;
        }
        let viewport = self.anchor_viewport(*rows[0].id.anchor());
        let zone = targets[0].rect.outset(DROP_MARGIN);
        let mut resting: Vec<_> = rows.iter().map(|row| row.rect).collect();
        // 已有读数、展开体和其他列表都要跟自身锚点一起留在原处，不能只挪走锚点。
        let mut movable = Vec::new();
        for (i, t) in targets.iter().enumerate().skip(1) {
            let anchor = *t.id.anchor();
            if self.anchor_viewport(anchor) != viewport {
                continue;
            }
            if t.id.detached()
                && t.taskbar_slot.is_none()
                && !self.auto_hide(anchor).is_bar()
                && !self.more_open_at(anchor)
                && !targets
                    .iter()
                    .any(|other| other.id == BlobId::Expanded(anchor))
                && self
                    .drag
                    .as_ref()
                    .is_none_or(|d| Anchor::Detached(d.id) != anchor)
            {
                movable.push(i);
            } else {
                resting.push(t.rect);
            }
        }
        // 只调整本次绘制目标，收起即回到原 Placement。贴边分组沿原边避让。
        for i in movable {
            let t = &mut targets[i];
            let size = Size::new(t.rect.width, t.rect.height);
            let edge = self.edge(*t.id.anchor());
            if let Some(center) =
                clamp_parked(viewport, zone, t.rect.midpoint(), size, &resting, edge)
            {
                t.rect = Rect::around(center, size);
            }
            resting.push(t.rect);
        }
    }

    pub(super) fn scroll_more(&mut self, anchor: Anchor, down: bool) {
        let Some(s) = self.selectors.get_mut(&anchor.parent()) else {
            return;
        };
        let top = if down != s.up {
            (s.top + 1).min(s.choices.len() - s.visible)
        } else {
            s.top.saturating_sub(1)
        };
        if s.top != top {
            s.top = top;
            self.hold_wheel(anchor);
            self.sync(None);
        }
    }

    pub(super) fn navigate_more(&mut self, key: NavigationKey) -> Option<usize> {
        use NavigationKey::*;
        let BlobId::Anchor(anchor @ Anchor::More(_, row)) = self.navigation.as_ref()?.focus.blob
        else {
            return None;
        };
        let s = self.selectors.get_mut(&anchor.parent())?;
        let current = s.top + usize::from(row);
        let last = s.choices.len() - 1;
        let index = match (key, s.up) {
            (Down, false) | (Up, true) | (Right, _) => (current + 1).min(last),
            (Up, false) | (Down, true) | (Left, _) => current.saturating_sub(1),
            (PageDown, false) | (PageUp, true) => (current + s.visible).min(last),
            (PageUp, false) | (PageDown, true) => current.saturating_sub(s.visible),
            (Tab | BackTab, _) => navigation::cycle(Some(current), s.choices.len(), key == BackTab),
            _ => return None,
        };
        let top = s.top.clamp((index + 1).saturating_sub(s.visible), index);
        if s.top != top {
            s.top = top;
            self.sync(None);
        }
        Some(index - top)
    }

    pub(super) fn more_cancel_target(&self) -> Option<Anchor> {
        if self.capturing() || !self.more_open() {
            return None;
        }
        // 优先取消当前交互；无按压、焦点或指针命中时才回到最近打开的一组。
        self.pressed
            .as_ref()
            .map(|p| p.hit.blob.anchor().parent())
            .or_else(|| self.focus_anchor())
            .or_else(|| self.hover.as_ref().map(|h| h.blob.anchor().parent()))
            .or_else(|| {
                self.selectors
                    .iter()
                    .max_by_key(|(_, s)| s.order)
                    .map(|(&a, _)| a)
            })
            .filter(|&a| self.more_open_at(a))
    }

    pub(super) fn more_input(&mut self, input: &Input) -> bool {
        match *input {
            Input::CaptureLost if self.pressed.is_none() => false,
            Input::CaptureLost | Input::CancelInteraction | Input::Key(NavigationKey::Escape) => {
                let Some(anchor) = self.more_cancel_target() else {
                    return false;
                };
                if self.focus_anchor() == Some(anchor) {
                    self.exit_interaction();
                }
                self.close_at(anchor);
                true
            }
            Input::Down(p, gesture) => {
                let Some(h) = self.hit_test(p) else {
                    return false;
                };
                if h.blob.more() {
                    return h.owner.is_none();
                }
                let anchor = *h.blob.anchor();
                if self.more_open_at(anchor)
                    && !(gesture == Gesture::Left && h.owner == Some(Owner::Overflow(anchor)))
                {
                    self.close_at(anchor);
                }
                false
            }
            Input::Wheel { point, .. } => {
                if let Some(press) = &self.pressed
                    && press.hit.blob.more()
                    && let Some(hit) = self.hit_test(point)
                    && hit.blob.moves_with(press.hit.blob.anchor().parent())
                {
                    self.cancel_row_press(press.hit.blob.anchor().parent());
                    self.feedback();
                }
                false
            }
            _ => false,
        }
    }
}
