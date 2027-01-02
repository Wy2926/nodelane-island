use super::*;
use crate::{spring::Spring, view::WheelPicker};

pub(super) struct SliderCapture {
    pub hit: Hit,
    pub dragging: bool,
    picker: Option<PickerDrag>,
}

struct PickerDrag {
    origin: f32,
    start: f32,
    selected: usize,
    items: Arc<[Arc<str>]>,
    wrap: bool,
}

impl PickerDrag {
    fn matches(&self, picker: &WheelPicker) -> bool {
        self.wrap == picker.wrap && self.items == picker.items
    }

    fn moved(&self, p: Point) -> bool {
        (self.origin - p.y).abs() + rounding_error(self.origin, p.y) >= 4.
    }

    fn position(&self, rect: Rect, p: Point) -> f32 {
        self.start + (self.origin - p.y) / (rect.height / 3.)
    }
}

fn bounded(picker: &WheelPicker, position: f32) -> f32 {
    if picker.wrap {
        position
    } else {
        position.clamp(0., (picker.items.len() - 1) as f32)
    }
}

fn position(rect: Rect, p: Point) -> f32 {
    ((p.x - rect.x) / rect.width).clamp(0., 1.)
}

impl<M: TextMeasurer> Stage<M> {
    fn slider_track(&mut self, hit: &mut Hit) -> Option<(Rect, &Paint, &mut Spring)> {
        let body = self
            .bodies
            .iter()
            .find(|b| b.id == hit.blob && b.presence == Presence::Live)?;
        self.content.slider(
            body,
            self.reduced,
            hit.owner.as_ref()?,
            hit.slider.as_mut()?,
        )
    }

    pub(super) fn begin_slider(&mut self, mut hit: Hit, p: Point) {
        let Some((rect, paint, spring)) = self.slider_track(&mut hit) else {
            return;
        };
        let picker = match paint {
            Paint::Slider(_) => {
                spring.target = position(rect, p);
                None
            }
            // 从指尖按住的实时位置接续拖动，点按相邻行则在松手时按目标值累进。
            Paint::WheelPicker(picker) => Some(PickerDrag {
                origin: p.y,
                start: spring.value,
                selected: picker.index_at(spring.target),
                items: picker.items.clone(),
                wrap: picker.wrap,
            }),
            _ => return,
        };
        self.slider = Some(SliderCapture {
            hit,
            dragging: false,
            picker,
        });
    }

    pub(super) fn scrub_slider(&mut self, p: Point) {
        self.cursor = Some(p);
        let Some(mut capture) = self.slider.take() else {
            return;
        };
        if let Some((rect, paint, spring)) = self.slider_track(&mut capture.hit) {
            match (paint, &capture.picker) {
                (Paint::Slider(_), None) => {
                    spring.target = position(rect, p);
                    self.slider = Some(capture);
                }
                (Paint::WheelPicker(picker), Some(drag)) if drag.matches(picker) => {
                    if capture.dragging {
                        spring.target = bounded(picker, drag.position(rect, p));
                    }
                    self.slider = Some(capture);
                }
                _ => {}
            }
        }
        if self.slider.is_none() {
            // 换代、换选项或抢占使原动作失效，不能将松手转交给新的 View。
            self.resume_pointer();
            self.feedback();
        }
    }

    fn commit_slider(&mut self, hit: Hit, value: f32) {
        if let (Some(owner), Some((node, path))) = (hit.owner, hit.slider) {
            self.events.push(StageEvent::SliderCommit {
                serial: self.interaction,
                owner,
                node,
                path,
                value,
            });
        }
    }

    fn commit_picker(&mut self, hit: Hit, index: usize) {
        if let (Some(owner), Some((node, path))) = (hit.owner, hit.slider) {
            self.events.push(StageEvent::WheelPickerCommit {
                serial: self.interaction,
                owner,
                node,
                path,
                index,
            });
        }
    }

    pub(super) fn step_picker(&mut self, mut hit: Hit, steps: f32) {
        if let Some((_, Paint::WheelPicker(picker), spring)) = self.slider_track(&mut hit) {
            let old = picker.index_at(spring.target);
            let target = bounded(picker, spring.target + steps);
            let index = picker.index_at(target);
            if index != old {
                spring.target = target;
                self.content.prepare_pickers(&self.measurer);
                self.commit_picker(hit, index);
            }
        }
    }

    pub(super) fn step_slider(&mut self, mut hit: Hit, step: f32) {
        if let Some((_, Paint::Slider(_), spring)) = self.slider_track(&mut hit) {
            // 连按按目标值累进，不受当前帧距目标还有多远影响。
            let value = (spring.target + step).clamp(0., 1.);
            // 百次 1% 累加的 f32 舍入误差会让末秒读成倒数第二秒。
            let value = if (value - value.round()).abs() < 1e-6 {
                value.round()
            } else {
                value
            };
            if spring.target != value {
                spring.target = value;
                self.commit_slider(hit, value);
            }
        }
    }

    pub(super) fn slider_input(&mut self, input: &Input) -> bool {
        let Some(capture) = &mut self.slider else {
            return false;
        };
        match *input {
            Input::Move(p) => {
                // 按下即定位，但点按、长按和轨道重排都不算拖动。
                let moved = match &capture.picker {
                    Some(drag) => drag.moved(p),
                    None => self.cursor.is_some_and(|last| last.x != p.x),
                };
                if !capture.dragging && moved {
                    capture.dragging = true;
                    self.feedback();
                }
                self.scrub_slider(p);
                if self
                    .slider
                    .as_ref()
                    .is_some_and(|s| s.dragging && s.picker.is_some())
                {
                    self.content.prepare_pickers(&self.measurer);
                }
                return true;
            }
            Input::Wheel { .. } | Input::Down(..) | Input::Leave => return true,
            Input::Up(p) => self.cursor = Some(p),
            Input::CaptureLost
            | Input::CancelInteraction
            | Input::OutsideDown
            | Input::Key(NavigationKey::Escape)
            | Input::EndNavigation => {}
            Input::Reload(ref plugin) => {
                // 重载宽限期内旧画面仍可见，不能等替代快照到达后才释放捕获。
                let owner = capture.hit.owner.as_ref();
                if !matches!(owner, Some(Owner::Activity(id) | Owner::Alert(id)) if &id.plugin == plugin)
                {
                    return false;
                }
            }
            _ => return false,
        }
        if let Some(SliderCapture {
            mut hit,
            picker,
            dragging,
        }) = self.slider.take()
        {
            if let Some((rect, paint, spring)) = self.slider_track(&mut hit) {
                match (paint, picker, input) {
                    (Paint::Slider(_), None, Input::Up(p)) => {
                        let value = position(rect, *p);
                        spring.target = value;
                        self.commit_slider(hit, value);
                    }
                    (Paint::Slider(v), None, _) => spring.target = v.value,
                    (Paint::WheelPicker(picker), Some(drag), Input::Up(p))
                        if drag.matches(picker) =>
                    {
                        if dragging || drag.moved(*p) {
                            spring.target = bounded(picker, drag.position(rect, *p).round());
                            let index = picker.index_at(spring.target);
                            // 拖动中插件可能已改值，即使松手回到起点也须重新提交。
                            if index != drag.selected || index != picker.index {
                                self.commit_picker(hit, index);
                            }
                            self.content.prepare_pickers(&self.measurer);
                        } else if rect.contains(p.x, p.y) {
                            let row = ((p.y - rect.y) / (rect.height / 3.)).floor().min(2.);
                            self.step_picker(hit, row - 1.);
                        }
                    }
                    (Paint::WheelPicker(picker), Some(_), _) => {
                        spring.target = picker.index as f32;
                        self.content.prepare_pickers(&self.measurer);
                    }
                    _ => {}
                }
            }
            self.resume_pointer();
            self.feedback();
        }
        matches!(
            input,
            Input::Up(_) | Input::CaptureLost | Input::Key(NavigationKey::Escape)
        )
    }
}
