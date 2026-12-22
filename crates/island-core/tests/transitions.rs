use island_core::{
    DockPosition, Stage, TextMeasurer,
    activity::*,
    arbiter::Owner,
    geometry::{Point, Taskbar, Viewport},
    layout::{Identity, Monospace, NodeId, Paint},
    scene::{Anchor, BlobId},
    stage::{Gesture, Input},
    view::{Align, CanvasOp, Color, ContentTransition as Transition, Rect, Size, TextStyle, View},
};
use std::{cell::Cell, rc::Rc, time::Duration};

struct Counting(Rc<Cell<usize>>);
impl TextMeasurer for Counting {
    fn measure(&self, t: &str, s: TextStyle, w: f32, l: u8) -> Size {
        self.0.set(self.0.get() + 1);
        Monospace.measure(t, s, w, l)
    }
    fn measure_cells(&self, text: &str, style: TextStyle, width: f32) -> Option<Vec<(f32, f32)>> {
        self.0.set(self.0.get() + 1);
        Monospace.measure_cells(text, style, width)
    }
}
struct Host {
    stage: Stage<Counting>,
    measured: Rc<Cell<usize>>,
    now: u64,
}
#[derive(Debug)]
struct Sample {
    blob: BlobId,
    owner: Owner,
    text: String,
    rect: Rect,
    alpha: f32,
    scale: f32,
    font_size: Option<f32>,
    blur: f32,
    glyph: Option<char>,
    window: Option<Rect>,
    button: f32,
    accent: Color,
}

impl Host {
    fn new(reduced: bool) -> Self {
        let screen = Rect::new(0., 0., 1280., 720.);
        let measured = Rc::new(Cell::new(0));
        Self {
            stage: Stage::new(
                Viewport {
                    monitor: screen,
                    work: screen,
                },
                reduced,
                Counting(measured.clone()),
            ),
            measured,
            now: 0,
        }
    }
    fn input(&mut self, input: Input) {
        self.stage.handle(input, Duration::from_millis(self.now));
    }
    fn tick(&mut self, ms: u64) -> bool {
        self.now += ms;
        self.stage
            .advance(ms as f32 / 1000., Duration::from_millis(self.now))
    }
    fn settle(&mut self) {
        for _ in 0..150 {
            self.tick(10);
        }
        assert!(self.stage.is_settled());
    }
    fn update(&mut self, name: &str, value: &str, effect: Transition) {
        let keyed = |style| View::text_with(value, style, None, Some(effect)).key("value");
        self.input(Input::Command(HostCommand::Upsert(Box::new(
            ActivitySnapshot {
                id: ActivityId::new("sample", name),
                channel: "default".into(),
                active: false,
                accent: None,
                priority: 0,
                views: ActivityViews {
                    compact_leading: Some(keyed(TextStyle::Metric)),
                    compact_trailing: Some(View::symbol("Clock")),
                    expanded: ExpandedViews {
                        center: Some(keyed(TextStyle::Kpi)),
                        bottom: Some(View::button(View::symbol("Next")).key("action")),
                        ..Default::default()
                    },
                    ..Default::default()
                },
            },
        ))));
    }
    fn samples(&self, key: &str) -> Vec<Sample> {
        let mut out = Vec::new();
        self.stage.draw_commands(|c| {
            if c.node == &NodeId::Stable(Identity::Key(key.into())) {
                out.push(Sample {
                    blob: *c.blob,
                    owner: c.owner.clone(),
                    rect: c.rect,
                    text: match c.paint {
                        Paint::Text(r) => r.text.content.to_string(),
                        _ => String::new(),
                    },
                    alpha: c.opacity,
                    scale: c.scale,
                    font_size: match c.paint {
                        Paint::Text(run) => {
                            Some(c.font_size.unwrap_or(run.text.style.metrics().size) * c.scale)
                        }
                        Paint::Symbol(_) => c.font_size.map(|size| size * c.scale),
                        _ => None,
                    },
                    blur: c.blur,
                    glyph: c.glyph,
                    window: c.digit_window,
                    button: c.button_feedback,
                    accent: c.accent,
                });
            }
        });
        out
    }
    fn single_value(&self) -> Sample {
        let [s]: [Sample; 1] = self.samples("value").try_into().unwrap();
        assert_eq!(s.blur, 0.);
        s
    }
    fn dock_center(&self) -> Point {
        self.stage
            .frame()
            .blobs
            .iter()
            .find(|b| b.id == BlobId::Anchor(Anchor::Dock))
            .unwrap()
            .contour
            .center
    }
    fn open(&mut self) {
        let p = self.dock_center();
        self.input(Input::Down(p, Gesture::Left));
        self.input(Input::Up(p));
    }
}
fn near(a: f32, b: f32) {
    assert!((a - b).abs() < 0.002, "{a} vs {b}");
}

// Unit step from rest, sampled before the velocity limit.
fn critical_step(response: f32, seconds: f32) -> f32 {
    let t = std::f32::consts::TAU * seconds / response;
    1. - (1. + t) * (-t).exp()
}

#[test]
fn ring_and_gauge_retarget_one_live_reading_and_return_to_idle() {
    for reduced in [false, true] {
        let mut h = Host::new(reduced);
        let publish = |h: &mut Host, value| {
            let mut gauge = View::ring(value, None).key("gauge");
            let island_core::view::ViewKind::Ring(r) = &mut gauge.kind else {
                unreachable!()
            };
            r.ring.gauge = true;
            r.ring.segments = 8;
            r.center = Some(Box::new(View::symbol("Timer")));
            h.input(Input::Command(HostCommand::Upsert(Box::new(
                ActivitySnapshot {
                    id: ActivityId::new("sample", "meters"),
                    channel: "default".into(),
                    priority: 1,
                    active: false,
                    accent: None,
                    views: ActivityViews {
                        compact_leading: Some(View::ring(value, None).key("ring")),
                        compact_trailing: Some(gauge),
                        ..Default::default()
                    },
                },
            ))));
        };
        let check = |h: &Host, expected| {
            let mut count = 0;
            h.stage.draw_commands(|c| {
                if matches!(c.paint, Paint::Ring(_)) {
                    count += 1;
                    near(c.progress.unwrap(), expected);
                    assert_eq!((c.opacity, c.blur), (1., 0.));
                }
            });
            assert_eq!(count, 2);
        };
        publish(&mut h, 0.);
        h.settle();
        publish(&mut h, 1.);
        h.tick(4);
        let sample = critical_step(if reduced { 0.10 } else { 0.28 }, 0.004);
        check(&h, sample);
        publish(&mut h, 0.);
        check(&h, sample);
        h.settle();
        check(&h, 0.);
        assert!(h.stage.next_deadline().is_none() && !h.tick(1000));
    }
}

#[test]
fn instant_text_interrupts_rolls_and_replacements_with_one_frame() {
    for reduced in [false, true] {
        for effect in [Transition::Numeric, Transition::Fade] {
            let mut h = Host::new(reduced);
            h.update("a", "11", effect);
            h.settle();
            h.update("a", "22", effect);
            h.tick(12);
            for value in ["33", "44"] {
                let revision = h.stage.frame().blobs[0].content_revision;
                h.update("a", value, Transition::Instant);
                assert!(h.tick(0) && h.stage.frame().clusters[0].dirty);
                assert_ne!(h.stage.frame().blobs[0].content_revision, revision);
                let s = h.single_value();
                assert_eq!(s.text, value);
                assert_eq!((s.alpha, s.scale, s.glyph), (1., 1., None));
                assert!(h.stage.next_deadline().is_none() && !h.tick(1000));
            }
        }
    }
}

#[test]
fn instant_text_leaves_a_later_opacity_change_in_flight() {
    let mut h = Host::new(false);
    let text = |value: &str, effect, opacity| {
        snapshot(
            "a",
            0,
            None,
            ActivityViews {
                compact_leading: Some(
                    View::text_with(value, TextStyle::Metric, None, Some(effect))
                        .key("value")
                        .opacity(opacity),
                ),
                ..Default::default()
            },
        )
    };
    for value in ["1", "2"] {
        h.input(text(value, Transition::Fade, 0.2));
        h.settle();
    }
    h.input(text("2", Transition::Fade, 1.));
    h.tick(15);
    let alpha = h.samples("value")[0].alpha;
    assert!(alpha > 0.2 && alpha < 1.);
    h.input(text("3", Transition::Instant, 1.));
    near(h.samples("value")[0].alpha, alpha);
}

#[test]
fn instant_text_keeps_the_entry_fade_and_does_not_restart_the_card_animation() {
    let mut h = Host::new(false);
    let views = ActivityViews {
        compact_trailing: Some(View::symbol("Clock")),
        ..Default::default()
    };
    h.input(snapshot("a", 0, None, views));
    h.settle();
    // 已有 Activity 新增的文字也用 Fade 入场，换字不能跳过余下的入场过程。
    h.update("a", "1", Transition::Numeric);
    h.tick(15);
    let entering = &h.samples("value")[0];
    assert!(entering.alpha > 0. && entering.alpha < 1.);
    h.update("a", "2", Transition::Instant);
    let updated = &h.samples("value")[0];
    assert_eq!(updated.text, "2");
    near(updated.alpha, entering.alpha);
    near(updated.scale, entering.scale);
    h.settle();
    h.open();
    h.tick(75);
    let card = |h: &Host| {
        h.samples("value")
            .into_iter()
            .find(|s| matches!(s.blob, BlobId::Expanded(_)))
            .expect("detached card value")
    };
    let before = card(&h);
    h.update("a", "3", Transition::Instant);
    let after = h.samples("value");
    // 分离展开：锚点与卡片各自保留同 Key 读数，Instant 换字不重启动画。
    assert_eq!(after.len(), 2);
    let updated = card(&h);
    assert_eq!(updated.text, "3");
    assert_eq!(updated.rect, before.rect);
    near(updated.scale, before.scale);
    assert_eq!(
        after
            .iter()
            .find(|s| s.blob == BlobId::Anchor(Anchor::Dock))
            .unwrap()
            .text,
        "3"
    );
    assert!(h.tick(10));
    assert_ne!(card(&h).rect, before.rect);
}

#[test]
fn keyed_plain_text_reverses_size_in_one_layer_without_remeasuring_frames() {
    let mut h = Host::new(false);
    let publish = |h: &mut Host, style| {
        h.input(Input::Command(HostCommand::Upsert(Box::new(
            ActivitySnapshot {
                id: ActivityId::new("sample", "focus"),
                channel: "default".into(),
                priority: 0,
                active: false,
                accent: None,
                views: ActivityViews {
                    compact_leading: Some(View::text("A", style).key("line")),
                    ..Default::default()
                },
            },
        ))));
    };
    let size = |h: &Host| {
        let layers = h.samples("line");
        assert_eq!(layers.len(), 1);
        assert_eq!((layers[0].alpha, layers[0].blur), (1., 0.));
        layers[0].font_size.unwrap()
    };
    publish(&mut h, TextStyle::Caption);
    h.settle();
    publish(&mut h, TextStyle::Title);
    h.tick(60);
    let middle = size(&h);
    assert!(11. < middle && middle < 15.);
    publish(&mut h, TextStyle::Caption);
    near(size(&h), middle);
    let measured = h.measured.get();
    h.settle();
    near(size(&h), 11.);
    assert_eq!(h.measured.get(), measured);
}

#[test]
fn local_color_changes_transition_as_one_run_without_remeasuring_animation_frames() {
    use island_core::view::{TextSpan, Truncate, ViewKind};
    for reduced in [false, true] {
        let mut h = Host::new(reduced);
        for color in [Color::SEMANTIC_WARNING, Color::SEMANTIC_POSITIVE] {
            let mut value =
                View::text_with("90%", TextStyle::Metric, None, Some(Transition::Numeric));
            let ViewKind::Text(t) = &mut value.kind else {
                unreachable!()
            };
            t.truncate = Truncate::Middle;
            t.spans = [TextSpan {
                range: 0..2,
                color: Some(color),
                highlight: true,
                progress: None,
            }]
            .into();
            h.input(Input::Command(HostCommand::Upsert(Box::new(
                ActivitySnapshot {
                    id: ActivityId::new("sample", "rich"),
                    channel: "default".into(),
                    priority: 0,
                    active: false,
                    accent: None,
                    views: ActivityViews {
                        compact_leading: Some(value.key("value")),
                        ..Default::default()
                    },
                },
            ))));
            let measured = h.measured.get();
            if color == Color::SEMANTIC_POSITIVE {
                h.tick(if reduced { 5 } else { 50 });
                let s = h.single_value();
                assert_eq!((s.glyph, s.window), (None, None));
                assert_eq!((s.alpha, s.scale), (1., 1.));
                assert!(h.stage.is_settled(), "只改颜色不应启动换字动画");
            }
            h.settle();
            assert_eq!(h.samples("value").len(), 1);
            assert_eq!(h.measured.get(), measured);
            assert!(!h.tick(1000));
        }
    }
}

#[test]
fn reduced_replacements_sample_only_the_content_alpha_spring() {
    for effect in [Transition::Numeric, Transition::Fade] {
        let mut h = Host::new(true);
        h.update("a", "11", effect);
        h.settle();
        let rect = h.samples("value")[0].rect;
        h.update("a", "22", effect);
        h.tick(2);
        let s = h.single_value();
        assert_eq!(s.text, "22");
        assert_eq!(s.rect, rect);
        assert_eq!((s.scale, s.glyph, s.window), (1., None, None));
        near(s.alpha, 0.72 + 0.28 * critical_step(0.10, 0.002));
        h.settle();
        assert_eq!(h.samples("value")[0].text, "22");
        assert!(!h.tick(1000));
    }
}

#[test]
fn enabling_reduced_motion_during_a_digit_roll_never_stacks_two_digits() {
    let mut h = Host::new(false);
    h.update("a", "8", Transition::Numeric);
    h.settle();
    h.update("a", "9", Transition::Numeric);
    h.tick(24);
    let rolling = h.samples("value");
    assert_eq!(rolling.len(), 2);
    assert!(rolling.iter().all(|s| s.window.is_some() && s.blur == 0.));
    h.input(Input::ReducedMotion(true));
    let new = h.single_value();
    assert_eq!(new.text, "9");
    assert_eq!((new.scale, new.window, new.glyph), (1., None, None));
    h.tick(12);
    let moving = h.single_value();
    assert_eq!(moving.rect, new.rect);
    assert!(moving.alpha > new.alpha);
    h.settle();
    assert_eq!(h.samples("value")[0].glyph, None);
    h.input(Input::ReducedMotion(false));
    h.update("a", "7", Transition::Numeric);
    h.tick(8);
    let rolling = h.samples("value");
    assert_eq!(rolling.len(), 2);
    assert!(rolling.iter().all(|s| s.window.is_some() && s.blur == 0.));
}

#[test]
fn switching_motion_policy_during_a_replacement_keeps_one_clear_run() {
    let mut h = Host::new(false);
    h.update("a", "old", Transition::Fade);
    h.settle();
    h.update("a", "new", Transition::Fade);
    h.tick(45);
    let before = h.single_value();
    assert!(before.alpha < 1.);
    h.input(Input::ReducedMotion(true));
    near(h.single_value().alpha, before.alpha);
    h.tick(4);
    h.input(Input::ReducedMotion(false));
    h.tick(4);
    let after = h.single_value();
    assert_eq!(after.text, "new");
    assert!(after.alpha > before.alpha);
    assert_eq!(after.scale, 1.);
    h.settle();
    assert!(!h.tick(1000));
}

#[test]
fn reduced_button_press_uses_the_micro_spring_without_scaling_its_child() {
    let mut h = Host::new(true);
    h.update("a", "value", Transition::Fade);
    h.settle();
    h.open();
    h.settle();
    let button = h.samples("action")[0].rect;
    h.input(Input::Down(button.midpoint(), Gesture::Left));
    h.tick(1);
    let pressed = &h.samples("action")[0];
    assert_eq!(pressed.rect, button);
    near(pressed.button, 2. * critical_step(0.08, 0.001));
    h.stage
        .draw_commands(|c| assert_eq!((c.scale, c.blur), (1., 0.)));
    h.input(Input::ReducedMotion(false));
    h.tick(10);
    assert!(h.samples("action")[0].rect.width < button.width);
    h.input(Input::ReducedMotion(true));
    let back = h.samples("action")[0].rect;
    assert_eq!((back.width, back.height), (button.width, button.height));
    near(back.x, button.x);
}

#[test]
fn detached_title_and_mark_render_independently_in_the_card() {
    for (compact, leading) in [
        (
            View::text("T", TextStyle::Title),
            View::text("T", TextStyle::Kpi),
        ),
        (View::canvas(22., 22., []), View::canvas(58., 58., [])),
    ] {
        let mut h = Host::new(false);
        let views = ActivityViews {
            compact_leading: Some(compact.key("mark")),
            expanded: ExpandedViews {
                size: ExpandedSize::S,
                leading: Some(leading.key("mark")),
                center: Some(View::text("Translating…", TextStyle::Title).key("title")),
                ..Default::default()
            },
            ..Default::default()
        };
        h.input(snapshot("a", 0, None, views));
        h.settle();
        h.open();
        let mut seen_title = false;
        for _ in 0..50 {
            h.tick(8);
            let expanded = |key: &str| {
                h.samples(key)
                    .into_iter()
                    .find(|s| matches!(s.blob, BlobId::Expanded(_)))
            };
            if let Some(mark) = expanded("mark")
                && let Some(title) = expanded("title")
            {
                seen_title = true;
                assert!(title.rect.x >= mark.rect.right() + 4., "t={}", h.now);
            }
            // 锚点保留自身紧凑 mark，卡片独立排版，不等待跨 Blob 迁移。
            assert!(
                h.samples("mark")
                    .iter()
                    .any(|s| s.blob == BlobId::Anchor(Anchor::Dock))
            );
        }
        assert!(seen_title);
        h.settle();
        assert!(
            h.samples("title")
                .into_iter()
                .find(|s| matches!(s.blob, BlobId::Expanded(_)))
                .unwrap()
                .alpha
                > 0.99
        );
    }
}

#[test]
fn expanded_labels_fit_the_moving_contour_before_becoming_visible_or_clickable() {
    let mut h = Host::new(false);
    let label = View::text("Show all messages in this conversation", TextStyle::Label).key("label");
    let mut views = ActivityViews {
        compact_leading: Some(View::symbol("Clock")),
        ..Default::default()
    };
    views.expanded.bottom = Some(View::button(label));
    h.input(snapshot("a", 0, None, views));
    h.settle();
    h.open();
    for opening in [true, false] {
        if !opening {
            h.input(Input::OutsideDown);
        }
        for _ in 0..50 {
            h.tick(8);
            let blobs = &h.stage.frame().blobs;
            h.stage.draw_commands(|c| {
                if matches!(c.paint, Paint::Text(_))
                    || c.interactive && matches!(c.paint, Paint::Button(_))
                {
                    let contour = blobs.iter().find(|b| &b.id == c.blob).unwrap().contour;
                    for x in [c.rect.x, c.rect.right()] {
                        for y in [c.rect.y, c.rect.bottom()] {
                            assert!(contour.sdf(Point::new(x, y)) <= 0., "t={}", h.now);
                        }
                    }
                }
            });
        }
        h.settle();
        assert_eq!(h.samples("label").len(), usize::from(opening));
    }
}

#[test]
fn activity_and_expanded_delays_are_one_shot_and_do_not_measure_on_frames() {
    let mut h = Host::new(false);
    h.update("a", "12", Transition::Fade);
    assert_eq!(h.stage.next_deadline(), Some(Duration::from_millis(60)));
    h.tick(50);
    h.tick(10);
    assert!(h.samples("value").is_empty());
    let count = h.measured.get();
    h.tick(1);
    let first = h.single_value();
    assert!(first.alpha > 0. && first.alpha < 0.01);
    assert_eq!(first.scale, 1.);
    h.settle();
    assert_eq!(h.measured.get(), count);
    h.open();
    let count = h.measured.get();
    h.tick(49);
    assert!(h.samples("action").is_empty());
    h.tick(2);
    assert!(h.samples("action")[0].alpha > 0.);
    h.settle();
    assert_eq!(h.measured.get(), count);
    h.input(Input::OutsideDown);
    h.tick(10);
    let fading = h.samples("action")[0].alpha;
    assert!(fading > 0. && fading < 1.);
    h.settle();
    assert!(h.samples("action").is_empty());
    h.input(Input::Command(HostCommand::End(ActivityId::new(
        "sample", "a",
    ))));
    h.tick(10);
    let exiting = h.single_value();
    assert!(exiting.alpha < 1.);
    assert_eq!(exiting.scale, 1.);
    h.settle();
    assert!(!h.tick(600_000));
    assert_eq!(h.stage.next_deadline(), None);
}

#[test]
fn numeric_rolls_only_changed_columns_in_the_direction_of_the_whole_value() {
    let mut h = Host::new(false);
    h.update("a", "109", Transition::Numeric);
    h.settle();
    h.update("a", "110", Transition::Numeric);
    let samples = h.samples("value");
    assert_eq!(samples.len(), 3, "全透明的入场数字不用绘制");
    let old = samples.iter().find(|s| s.glyph == Some('9')).unwrap();
    near(old.rect.y, old.window.unwrap().y);
    h.tick(16);
    let samples = h.samples("value");
    assert_eq!(samples.len(), 5);
    let old = samples.iter().find(|s| s.glyph == Some('9')).unwrap();
    let new = samples.iter().find(|s| s.glyph == Some('0')).unwrap();
    assert!(old.rect.y < old.window.unwrap().y && new.rect.y > new.window.unwrap().y);
    near(
        new.rect.y - old.rect.y,
        TextStyle::Metric.metrics().line_height,
    );
    assert!(samples.iter().all(|s| s.blur == 0.));
    assert_eq!(
        samples
            .iter()
            .filter(|s| s.glyph == Some('1') && s.window.is_none() && s.blur == 0.)
            .count(),
        1
    );
    // Reverse before the previous roll settles, then supersede it again. No third layer queues up.
    for value in ["108", "107", "106", "105"] {
        h.update("a", value, Transition::Numeric);
        assert!(h.samples("value").len() <= 6);
        h.tick(10);
    }
    let samples = h.samples("value");
    let latest = samples.iter().find(|s| s.glyph == Some('5')).unwrap();
    assert!(latest.rect.y < latest.window.unwrap().y);
    h.settle();
    assert_eq!(h.samples("value").len(), 3);
    assert!(h.samples("value").iter().all(|s| s.blur == 0.));
}

#[test]
fn interrupted_kpi_rolls_keep_the_visible_digits_a_line_apart() {
    let mut h = Host::new(false);
    h.update("a", "8", Transition::Numeric);
    h.settle();
    h.open();
    h.settle();
    let mut pairs = 0;
    for value in ["9", "8", "6", "7", "2", "4"] {
        h.update("a", value, Transition::Numeric);
        for _ in 0..8 {
            h.tick(8);
            let samples = h.samples("value");
            for (blob, style) in [
                (BlobId::Anchor(Anchor::Dock), TextStyle::Metric),
                (BlobId::Expanded(Anchor::Dock), TextStyle::Kpi),
            ] {
                let digits = samples
                    .iter()
                    .filter(|s| s.blob == blob)
                    .collect::<Vec<_>>();
                assert!((1..=2).contains(&digits.len()));
                assert!(digits.iter().all(|s| s.blur == 0. && s.alpha > 0.));
                if let [a, b] = digits.as_slice() {
                    near((a.rect.y - b.rect.y).abs(), style.metrics().line_height);
                    pairs += 1;
                }
            }
        }
    }
    assert!(pairs > 8);
    h.settle();
    assert!(h.samples("value").iter().all(|s| s.glyph == Some('4')));
    assert!(!h.tick(1000));
}

#[test]
fn fade_keeps_the_anchor_reading_still_while_the_detached_card_enters_and_leaves() {
    let mut h = Host::new(false);
    h.update("a", "old", Transition::Fade);
    h.settle();
    h.update("a", "new", Transition::Fade);
    assert!(h.stage.next_deadline().is_none());
    h.tick(50);
    let before = h.single_value();
    assert_eq!(before.text, "new");
    assert_eq!(before.scale, 1.);
    assert!(before.alpha > 0.72 && before.alpha < 1.);
    let anchor = |h: &Host| {
        h.samples("value")
            .into_iter()
            .find(|s| s.blob == BlobId::Anchor(Anchor::Dock))
            .expect("anchor value")
    };
    h.open();
    let after = anchor(&h);
    near(after.rect.midpoint().x, before.rect.midpoint().x);
    near(after.rect.midpoint().y, before.rect.midpoint().y);
    near(after.scale, before.scale);
    for _ in 0..5 {
        h.tick(10);
        assert!(h.samples("value").len() <= 2);
    }
    let before = anchor(&h).rect;
    h.input(Input::OutsideDown);
    let after = anchor(&h).rect;
    near(after.midpoint().x, before.midpoint().x);
    near(after.midpoint().y, before.midpoint().y);
    for _ in 0..80 {
        h.tick(10);
        assert!(h.samples("value").len() <= 2);
    }
    h.settle();
    let end = h.single_value();
    assert_eq!(end.blob, BlobId::Anchor(Anchor::Dock));
    assert_eq!(end.text, "new");
    assert!(h.stage.is_settled());
}

#[test]
fn reduced_detached_expansion_fades_each_blob_in_place_without_digit_effects() {
    let mut h = Host::new(true);
    h.update("a", "123", Transition::Numeric);
    h.settle();
    let src = h.samples("value")[0].rect;
    h.open();
    let mut destination = None;
    for _ in 0..100 {
        h.tick(10);
        let samples = h.samples("value");
        for blob in [BlobId::Anchor(Anchor::Dock), BlobId::Expanded(Anchor::Dock)] {
            let layers = samples
                .iter()
                .filter(|s| s.blob == blob)
                .collect::<Vec<_>>();
            assert!(layers.len() <= 1);
            if let Some(s) = layers.first() {
                assert!(s.glyph.is_none() && s.blur == 0. && s.scale == 1.);
                if matches!(blob, BlobId::Expanded(_)) {
                    assert_eq!(*destination.get_or_insert(s.rect), s.rect);
                } else {
                    assert_eq!(src, s.rect);
                }
            }
        }
    }
    let destination = destination.unwrap();
    assert!(destination.y > src.y);
    let blobs = &h.stage.frame().blobs;
    let anchor = blobs
        .iter()
        .find(|b| b.id == BlobId::Anchor(Anchor::Dock))
        .unwrap();
    let card = blobs
        .iter()
        .find(|b| b.id == BlobId::Expanded(Anchor::Dock))
        .unwrap();
    near(card.contour.rect().y - anchor.contour.rect().bottom(), 8.);
    assert!(
        h.stage
            .frame()
            .clusters
            .iter()
            .all(|c| c.couplings().is_empty())
    );
    h.settle();
    h.update("a", "120", Transition::Numeric);
    h.tick(10);
    let samples = h.samples("value");
    assert_eq!(samples.len(), 2);
    assert!(samples.iter().all(|s| (s.glyph, s.scale) == (None, 1.)));
}

#[test]
fn replacing_an_activity_never_migrates_its_key_to_the_next_activity() {
    let mut h = Host::new(false);
    h.update("first", "same", Transition::Fade);
    h.settle();
    h.input(Input::Command(HostCommand::End(ActivityId::new(
        "sample", "first",
    ))));
    h.update("second", "same", Transition::Fade);
    h.tick(30);
    let second = Owner::Activity(ActivityId::new("sample", "second"));
    let s = h.single_value();
    assert_eq!(s.owner, second);
    assert!(s.alpha < 1.);
    h.tick(40);
    assert_eq!(h.single_value().owner, second);
    h.settle();
    assert_eq!(h.single_value().owner, second);
}

#[test]
fn fade_changes_text_opacity_and_button_feedback_keeps_its_geometry() {
    let mut h = Host::new(false);
    h.update("a", "one", Transition::Fade);
    h.settle();
    let before = h.samples("value")[0].rect;
    h.update("a", "two", Transition::Fade);
    h.tick(1);
    let s = h.single_value();
    assert_eq!(s.rect, before);
    assert_eq!(s.scale, 1.);
    assert!(s.alpha < 1.);
    h.open();
    h.settle();
    let button = h.samples("action")[0].rect;
    h.input(Input::Move(button.midpoint()));
    h.settle();
    near(h.samples("action")[0].button, 1.);
    h.input(Input::Down(button.midpoint(), Gesture::Left));
    h.settle();
    let hit = &h.samples("action")[0];
    near(hit.button, 2.);
    near(hit.rect.width, button.width * 0.94);
    assert_eq!(hit.rect.midpoint(), button.midpoint());
    h.input(Input::ReducedMotion(true));
    h.settle();
    near(h.samples("action")[0].rect.width, button.width);
}

#[test]
fn a_burst_of_replacements_preserves_opacity_and_never_accumulates_old_ink() {
    let mut h = Host::new(false);
    h.update("a", "AAA", Transition::Fade);
    h.settle();
    h.update("a", "BBB", Transition::Fade);
    h.tick(40);
    h.tick(40);
    for value in ["AAA", "CCC", "DDD", "AAA"] {
        let alpha = h.samples("value")[0].alpha;
        h.update("a", value, Transition::Fade);
        let s = h.single_value();
        assert_eq!(s.text, value);
        near(s.alpha, alpha);
        h.tick(10);
    }
    h.settle();
    assert_eq!(h.samples("value")[0].text, "AAA");
}

#[test]
fn anchor_stays_present_and_keeps_its_content_when_the_detached_card_opens_and_closes() {
    for reduced in [false, true] {
        let mut h = Host::new(reduced);
        let value = |style| Some(View::text("x", style).key("value"));
        h.input(Input::Command(HostCommand::Upsert(Box::new(
            ActivitySnapshot {
                id: ActivityId::new("sample", "a"),
                priority: 0,
                channel: "default".into(),
                active: false,
                accent: None,
                views: ActivityViews {
                    compact_leading: value(TextStyle::Label),
                    expanded: ExpandedViews {
                        center: value(TextStyle::Title),
                        bottom: Some(
                            View::text("only in Expanded", TextStyle::Caption).key("bottom"),
                        ),
                        ..Default::default()
                    },
                    ..Default::default()
                },
            },
        ))));
        h.settle();
        h.open();
        for _ in 0..150 {
            h.tick(7);
            assert!(
                h.stage
                    .frame()
                    .blobs
                    .iter()
                    .any(|b| b.id == BlobId::Anchor(Anchor::Dock))
            );
            assert!(
                h.samples("value")
                    .iter()
                    .any(|s| s.blob == BlobId::Anchor(Anchor::Dock))
            );
        }
        assert!(h.stage.is_settled());
        let blobs = &h.stage.frame().blobs;
        assert_eq!(blobs.len(), 2);
        let anchor = blobs
            .iter()
            .find(|b| b.id == BlobId::Anchor(Anchor::Dock))
            .unwrap();
        let card = blobs
            .iter()
            .find(|b| b.id == BlobId::Expanded(Anchor::Dock))
            .unwrap();
        near(card.contour.rect().y - anchor.contour.rect().bottom(), 8.);
        let anchor_before = h
            .samples("value")
            .into_iter()
            .find(|s| s.blob == BlobId::Anchor(Anchor::Dock))
            .unwrap();
        assert_eq!(
            h.samples("value")
                .into_iter()
                .filter(|s| matches!(s.blob, BlobId::Expanded(_)))
                .count(),
            1
        );
        assert_eq!(h.samples("bottom").len(), 1);
        assert!(
            h.samples("value")
                .iter()
                .filter(|s| s.blob == BlobId::Anchor(Anchor::Dock))
                .all(|s| s.alpha == 1. && s.scale == 1.)
        );
        h.input(Input::OutsideDown);
        for _ in 0..150 {
            let anchor_now = h
                .samples("value")
                .into_iter()
                .find(|s| s.blob == BlobId::Anchor(Anchor::Dock))
                .expect("anchor stays readable while the card leaves");
            assert_eq!(anchor_now.rect, anchor_before.rect);
            assert_eq!((anchor_now.alpha, anchor_now.scale), (1., 1.));
            if h.stage.is_settled() {
                break;
            }
            h.tick(7);
        }
        h.settle();
        let end = h.single_value();
        assert_eq!(end.blob, BlobId::Anchor(Anchor::Dock));
        assert_eq!(end.rect, anchor_before.rect);
        assert_eq!((end.alpha, end.scale), (1., 1.));
        assert!(h.samples("bottom").is_empty());
    }
}

#[test]
fn detached_card_text_stays_still_while_the_anchor_gains_content_without_blur() {
    let mut h = Host::new(false);
    let activity = |extra| {
        let title = || Some(View::text("今日活动", TextStyle::Title).key("title"));
        snapshot(
            "a",
            0,
            None,
            ActivityViews {
                compact_leading: title(),
                compact_trailing: extra,
                expanded: ExpandedViews {
                    center: title(),
                    ..Default::default()
                },
                ..Default::default()
            },
        )
    };
    h.input(activity(None));
    h.settle();
    h.open();
    h.settle();
    let card_title = |h: &Host| {
        h.samples("title")
            .into_iter()
            .find(|s| matches!(s.blob, BlobId::Expanded(_)))
            .expect("card title")
    };
    let before = card_title(&h);
    assert_eq!(before.blur, 0.);
    // 新增的符号留在锚点侧；卡片内容独立成型，不因锚点改版而迁移或模糊。
    h.input(activity(Some(View::symbol("Clock"))));
    h.tick(32);
    let during = card_title(&h);
    assert_eq!(during.rect, before.rect);
    assert_eq!(during.blur, 0.);
    h.settle();
    let after = card_title(&h);
    assert_eq!(after.rect, before.rect);
    assert_eq!(after.blur, 0.);
    assert!(
        h.samples("title")
            .iter()
            .any(|s| s.blob == BlobId::Anchor(Anchor::Dock))
    );
}

#[test]
fn immediate_timeout_cannot_leave_a_stale_expanded_blob_after_pointer_reconciliation() {
    let mut h = Host::new(false);
    h.input(Input::Move(Point::new(10., 600.)));
    let mut alert = AlertSnapshot::new(ActivityId::new("sample", "zero"), ActivityViews::default());
    alert.duration = Some(Duration::ZERO);
    h.input(Input::Command(HostCommand::Alert(Box::new(alert))));
    h.settle();
    assert!(h.stage.arbiter().decision().expanded.is_none());
    assert!(
        h.stage
            .frame()
            .blobs
            .iter()
            .all(|b| !matches!(b.id, BlobId::Expanded(_)))
    );
    assert_eq!(h.stage.next_deadline(), None);
}

#[test]
fn switching_segments_retargets_the_detached_card_and_keeps_each_anchored_activity() {
    let mut h = Host::new(false);
    let owner = |id: &str| Owner::Activity(ActivityId::new("sample", id));
    let dock = BlobId::Anchor(Anchor::Dock);
    let expanded = BlobId::Expanded(Anchor::Dock);
    let segment = |h: &Host, name: &str| {
        h.stage
            .segments(&dock)
            .find(|s| *s.owner == owner(name))
            .unwrap()
            .rect
    };
    let contour = |h: &Host| {
        h.stage
            .frame()
            .blobs
            .iter()
            .find(|b| b.id == expanded)
            .unwrap()
            .contour
    };
    let click = |h: &mut Host, p| {
        h.input(Input::Down(p, Gesture::Left));
        h.input(Input::Up(p));
    };
    h.update("a", "alpha", Transition::Fade);
    h.update("b", "beta", Transition::Fade);
    h.settle();
    let slots = |h: &Host| {
        h.stage
            .segments(&dock)
            .map(|s| (s.owner.clone(), s.rect))
            .collect::<Vec<_>>()
    };
    let original = slots(&h);
    let pressed = segment(&h, "a");
    click(&mut h, pressed.midpoint());
    h.settle();
    assert_eq!(h.stage.frame().blobs.len(), 2);
    let dock_rect = h
        .stage
        .frame()
        .blobs
        .iter()
        .find(|b| b.id == dock)
        .unwrap()
        .contour
        .rect();
    let card = contour(&h).rect();
    // 分离展开：锚点保持原分段；卡片独立成块，留 8 DIP 净距并与胶囊中心对齐。
    assert_eq!(slots(&h), original);
    near(card.y - dock_rect.bottom(), 8.);
    near(card.width, 380.);
    near(card.midpoint().x, dock_rect.midpoint().x);
    // A newer sibling snapshot reaches its live Compact Slot while the first member stays expanded.
    h.update("b", "BETA", Transition::Fade);
    h.settle();
    let values = h.samples("value");
    assert_eq!(values.len(), 3);
    assert!(
        values
            .iter()
            .any(|v| v.owner == owner("b") && v.blob == dock && v.text == "BETA")
    );
    assert!(
        values
            .iter()
            .any(|v| v.owner == owner("a") && v.blob == dock && v.text == "alpha")
    );
    assert!(
        values
            .iter()
            .any(|v| v.owner == owner("a") && v.blob == expanded)
    );
    let old = contour(&h);
    let next = segment(&h, "b").midpoint();
    click(&mut h, next);
    assert_eq!(contour(&h), old);
    assert_eq!(slots(&h), original);
    h.tick(16);
    h.settle();
    // 切换源单元只重定位卡片内容；锚点与卡片几何保持不动。
    assert_eq!(contour(&h), old);
    assert_eq!(slots(&h), original);
    assert_eq!(h.stage.frame().blobs.len(), 2);
    let current = h.samples("value");
    assert_eq!(current.len(), 3);
    assert!(
        current
            .iter()
            .any(|s| s.owner == owner("a") && s.blob == dock && s.text == "alpha")
    );
    assert!(
        current
            .iter()
            .any(|s| s.owner == owner("b") && s.blob == dock && s.text == "BETA")
    );
    assert!(
        current
            .iter()
            .any(|s| s.owner == owner("b") && s.blob == expanded && s.text == "BETA")
    );
    assert!(
        !current
            .iter()
            .any(|s| s.owner == owner("a") && s.blob == expanded)
    );
}

#[test]
fn narrow_work_area_constrains_the_xl_layout_before_positioning_it() {
    use island_core::arbiter::{ChannelOverride, PluginPolicy};
    let mut h = Host::new(false);
    h.input(Input::Viewport(Viewport {
        monitor: Rect::new(0., 0., 500., 800.),
        work: Rect::new(48., 0., 452., 800.),
    }));
    let mut policy = PluginPolicy::default();
    policy.overrides.insert(
        "alert".into(),
        ChannelOverride {
            level: Some(InterruptionLevel::Prominent),
            ..Default::default()
        },
    );
    h.input(Input::Configure("sample".into(), policy));
    h.input(Input::Command(HostCommand::Alert(Box::new(
        AlertSnapshot::new(ActivityId::new("sample", "x"), ActivityViews::default()),
    ))));
    h.settle();
    let rect = h
        .stage
        .frame()
        .blobs
        .iter()
        .find(|b| matches!(b.id, BlobId::Expanded(_)))
        .unwrap()
        .contour
        .rect();
    assert_eq!((rect.x, rect.right()), (56., 492.));
}

#[test]
fn disappearing_most_significant_digit_has_its_own_column() {
    for (from, to) in [("100", "99"), ("10%", "9%")] {
        let mut h = Host::new(false);
        h.update("a", from, Transition::Numeric);
        h.settle();
        h.update("a", to, Transition::Numeric);
        for _ in 0..4 {
            h.tick(5);
            let samples = h.samples("value");
            let removed = samples.iter().find(|s| s.glyph == Some('1')).unwrap();
            let leftmost = samples
                .iter()
                .filter(|s| s.glyph == Some('9'))
                .map(|s| s.rect.x)
                .reduce(f32::min)
                .unwrap();
            assert!(
                removed.rect.right() <= leftmost + 0.002,
                "{from} → {to}: {samples:?}"
            );
            assert!(removed.window.is_some());
        }
        h.settle();
        assert_eq!(h.samples("value").len(), to.chars().count());
    }
}

fn snapshot(id: &str, priority: u8, accent: Option<Color>, views: ActivityViews) -> Input {
    Input::Command(HostCommand::Upsert(Box::new(ActivitySnapshot {
        id: ActivityId::new("sample", id),
        channel: "default".into(),
        priority,
        active: false,
        accent,
        views,
    })))
}

fn busy(indicator: View) -> Input {
    snapshot(
        "work",
        1,
        Some(Color::SEMANTIC_POSITIVE),
        ActivityViews {
            compact_leading: Some(indicator.key("busy")),
            compact_trailing: Some(View::text("同步", TextStyle::Label)),
            expanded: ExpandedViews {
                leading: Some(View::spinner(Some(48.), None).key("busy")),
                ..Default::default()
            },
            ..Default::default()
        },
    )
}

fn spinner_phase(h: &Host) -> f32 {
    let mut phase = None;
    h.stage.draw_commands(|c| {
        if matches!(c.paint, Paint::Spinner(_)) {
            assert!(c.progress.is_none() && phase.replace(c.phase).is_none());
        }
    });
    phase.expect("仅有一个可见圆弧")
}

#[test]
fn transparent_parent_snaps_hidden_tracks_but_preserves_the_visible_fade() {
    let update = |size, opacity| {
        busy(
            View::hstack(
                0.,
                vec![
                    View::spinner(Some(size), None).key("spin"),
                    View::ring(size / 22., None),
                    View::text(if size == 22. { "A" } else { "B" }, TextStyle::Label),
                ],
            )
            .frame(Some(80.), Some(22.))
            .opacity(opacity),
        )
    };
    for reduced in [false, true] {
        let mut h = Host::new(reduced);
        h.input(update(22., 1.));
        for _ in 0..100 {
            h.tick(10);
        }
        h.input(update(22., 0.));
        h.tick(16);
        let alpha = h.samples("spin")[0].alpha;
        assert!(alpha > 0. && alpha < 1.);
        h.settle();
        h.input(update(14., 0.));
        h.tick(7);
        assert!(h.stage.is_settled() && h.stage.next_deadline().is_none());
        assert!(!h.tick(1000) && h.samples("spin").is_empty());
        h.input(update(14., 1.));
        h.tick(7);
        near(h.samples("spin")[0].rect.width, 14.);
        h.stage.draw_commands(|c| {
            if matches!(c.paint, Paint::Ring(_)) {
                near(c.progress.unwrap(), 14. / 22.);
            }
        });
    }
}

#[test]
fn spinner_sleeps_only_behind_fully_opaque_canvas_ink() {
    let fill = |width, color: Color| {
        View::canvas(
            22.,
            22.,
            [CanvasOp::Rect {
                rect: Rect::new(0., 0., width, 22.),
                corner: 0.,
                color: color.into(),
            }],
        )
    };
    let solid = fill(22., Color::TEXT_PRIMARY);
    let clipped = |width| {
        let island_core::view::ViewKind::Canvas(canvas) = &solid.kind else {
            unreachable!()
        };
        View::canvas(
            22.,
            22.,
            [CanvasOp::Clip {
                rect: Rect::new(1., 1., width, 20.),
                ops: [CanvasOp::Clip {
                    rect: Rect::new(2., 2., 18., 18.),
                    ops: canvas.ops.clone(),
                }]
                .into(),
            }],
        )
    };
    let spinner = View::spinner(Some(12.), None).key("spin");
    let covered = |layer| busy(View::zstack(Align::Center, vec![spinner.clone(), layer]));
    let mut h = Host::new(false);
    h.input(covered(solid.clone()));
    h.settle();
    let revision = h.stage.frame().blobs[0].content_revision;
    assert!((0..1440).all(|_| !h.tick(7)));
    assert_eq!(h.stage.frame().blobs[0].content_revision, revision);
    h.input(covered(clipped(20.)));
    h.settle();
    assert!(!h.tick(7));
    for input in [
        covered(clipped(10.)),
        covered(solid.clone().opacity(0.99)),
        covered(fill(22., Color::TEXT_SECONDARY)),
        covered(fill(15., Color::TEXT_PRIMARY)),
        covered(View::canvas(
            22.,
            22.,
            [CanvasOp::Path {
                points: [(0., 0.), (22., 0.), (22., 22.), (0., 22.)].into(),
                width: 1.,
                closed: true,
                fill: false,
                color: Color::TEXT_PRIMARY.into(),
            }],
        )),
        busy(View::zstack(Align::Center, vec![solid, spinner])),
    ] {
        h.input(input);
        for _ in 0..100 {
            h.tick(10);
        }
        let before = spinner_phase(&h);
        assert!(h.tick(7));
        assert_ne!(spinner_phase(&h), before);
    }
}

#[test]
fn spinner_uses_elapsed_frame_time_and_sleeps_under_reduced_motion() {
    for hz in [60, 120, 144, 240] {
        let mut h = Host::new(true);
        h.input(busy(View::spinner(None, None)));
        h.settle();
        assert_eq!(spinner_phase(&h), 0.);
        h.input(Input::ReducedMotion(false));
        let measurements = h.measured.get();
        let mut timing = Vec::with_capacity(hz * 2);
        let dt = 1. / hz as f32;
        let mut last = spinner_phase(&h);
        for tick in 1..=hz * 2 {
            let now =
                Duration::from_millis(h.now) + Duration::from_secs_f64(tick as f64 / hz as f64);
            let revision = h.stage.frame().blobs[0].content_revision;
            let start = std::time::Instant::now();
            assert!(h.stage.advance(dt, now));
            let phase = spinner_phase(&h);
            timing.push(start.elapsed());
            assert_ne!(h.stage.frame().blobs[0].content_revision, revision);
            assert!(h.stage.frame().clusters[0].dirty);
            assert_eq!(h.stage.next_deadline(), None);
            assert!(((phase - last).rem_euclid(1.) - dt / 1.2).abs() < 1e-6);
            last = phase;
        }
        h.now += 2000;
        near(last, 2. / 3.);
        assert_eq!(h.measured.get(), measurements);
        h.input(Input::ReducedMotion(true));
        h.settle();
        assert_eq!(spinner_phase(&h), last);
        assert_eq!(h.stage.next_deadline(), None);
        let idle = (0..600).filter(|_| h.tick(1000)).count();
        assert_eq!(idle, 0);
        timing.sort_unstable();
        let p99 = timing[(timing.len() * 99).div_ceil(100) - 1];
        eprintln!(
            "spinner {hz} Hz: 2s={} frames, advance+commands p99={p99:?}, reduced 600s={idle} frames",
            timing.len()
        );
    }
}

#[test]
fn spinner_keeps_one_animation_per_blob_and_invisible_ink_does_not_request_frames() {
    let mut h = Host::new(false);
    let spinner = View::spinner(None, None);
    h.input(busy(spinner.clone()));
    h.tick(60);
    assert!(h.samples("busy").is_empty());
    h.tick(20);
    let entry = &h.samples("busy")[0];
    assert!(entry.alpha > 0. && entry.alpha < 1. && entry.scale < 1.);
    for _ in 0..100 {
        h.tick(10);
    }
    let before = spinner_phase(&h);
    h.open();
    assert_eq!(spinner_phase(&h), before);
    h.tick(40);
    near((spinner_phase(&h) - before).rem_euclid(1.), 0.04 / 1.2);
    for _ in 0..100 {
        h.tick(10);
    }
    let samples = h.samples("busy");
    assert_eq!(samples.len(), 2);
    let expanded = samples
        .iter()
        .find(|s| matches!(s.blob, BlobId::Expanded(_)))
        .unwrap();
    let anchor = samples
        .iter()
        .find(|s| s.blob == BlobId::Anchor(Anchor::Dock))
        .unwrap();
    assert_eq!(expanded.rect.width, 48.);
    assert_eq!(anchor.rect.width, 22.);
    assert_eq!(expanded.accent, Color::SEMANTIC_POSITIVE);
    h.input(Input::Hidden(true));
    h.stage.settle_occluded_hidden();
    assert!(h.stage.is_settled() && h.stage.next_deadline().is_none());
    assert!(!h.tick(600_000));
    h.input(Input::Hidden(false));
    for _ in 0..100 {
        h.tick(10);
    }
    assert!(!h.stage.is_settled());
    h.input(busy(View::ring(0.6, None)));
    h.tick(40);
    assert_eq!(h.samples("busy").len(), 2);
    h.settle();
    for invisible in [
        spinner.clone().opacity(0.),
        View::spinner(None, Some(Color::rgba(0x00ff0000))),
        View::spinner(Some(2.), None),
        spinner.clone().frame(Some(0.), None),
    ] {
        h.input(busy(invisible));
        h.settle();
        assert!(!h.tick(1000) && h.stage.next_deadline().is_none());
    }
    h.input(busy(spinner));
    h.tick(100);
    h.input(Input::Command(HostCommand::End(ActivityId::new(
        "sample", "work",
    ))));
    h.settle();
    assert!(!h.tick(1000) && h.stage.next_deadline().is_none());
}

#[test]
fn spinner_repaints_only_its_own_cluster_and_sleeps_behind_an_expansion() {
    let mut h = Host::new(false);
    h.update("dock", "42", Transition::Fade);
    h.input(Input::Restore(DetachedGroup {
        members: vec![ActivityId::new("sample", "work")],
        placement: Placement::clamped(0.5, 0.16),
    }));
    h.input(busy(View::spinner(None, None)));
    for _ in 0..150 {
        h.tick(10);
    }
    let frame = h.stage.frame();
    assert_eq!(frame.clusters.len(), 2);
    for cluster in &frame.clusters {
        let blob = &frame.blobs[cluster.blobs()[0]];
        assert_eq!(
            cluster.dirty,
            matches!(blob.id, BlobId::Anchor(Anchor::Detached(_)))
        );
    }
    h.open();
    h.settle();
    assert!(!h.tick(1000) && h.stage.next_deadline().is_none());
    let frozen = spinner_phase(&h);
    h.input(Input::OutsideDown);
    for _ in 0..100 {
        h.tick(10);
    }
    assert_ne!(spinner_phase(&h), frozen);
    assert!(!h.stage.is_settled());
}

#[test]
fn unchanged_ink_follows_the_live_slot_when_the_capsule_grows_and_shrinks() {
    for hot_switch in [false, true] {
        let mut h = Host::new(!hot_switch);
        let dock = BlobId::Anchor(Anchor::Dock);
        let owner = Owner::Activity(ActivityId::new("sample", "stay"));
        h.input(snapshot(
            "stay",
            1,
            None,
            ActivityViews {
                compact_leading: Some(View::symbol("Clock").key("stay")),
                ..Default::default()
            },
        ));
        h.settle();
        for growing in [true, false] {
            let start = h.samples("stay")[0].rect.midpoint();
            if growing {
                h.input(snapshot(
                    "wide",
                    2,
                    None,
                    ActivityViews {
                        compact_leading: Some(View::progress(0.5, None)),
                        compact_trailing: Some(View::progress(0.8, None)),
                        ..Default::default()
                    },
                ));
            } else {
                h.input(Input::Command(HostCommand::End(ActivityId::new(
                    "sample", "wide",
                ))));
            }
            assert_eq!(h.samples("stay")[0].rect.midpoint(), start);
            if hot_switch && growing {
                h.tick(16);
                let before = h.samples("stay")[0].rect;
                h.input(Input::ReducedMotion(true));
                assert_eq!(h.samples("stay")[0].rect, before);
            }
            h.tick(2);
            let first = h.samples("stay")[0].rect.midpoint();
            for _ in 0..80 {
                let s = &h.samples("stay")[0];
                let body = h.stage.frame().blobs.iter().find(|b| b.id == dock).unwrap();
                let slot = h.stage.segments(&dock).find(|s| s.owner == &owner).unwrap();
                let at = s.rect.midpoint();
                assert!(body.contour.sdf(at) < 0.);
                assert!(slot.rect.contains(at.x, at.y));
                assert_eq!((s.alpha, s.scale, s.blur), (1., 1., 0.));
                h.tick(4);
            }
            h.settle();
            let end = h.samples("stay")[0].rect.midpoint();
            assert!((end.x - start.x).abs() > 40.);
            if !hot_switch || !growing {
                near(
                    first.x,
                    start.x + (end.x - start.x) * critical_step(0.12, 0.002),
                );
            }
        }
    }
}

#[test]
fn reduced_expanded_opens_and_collapses_in_place_with_fade_at_the_gap() {
    let mut h = Host::new(true);
    h.input(snapshot(
        "stay",
        1,
        None,
        ActivityViews {
            compact_leading: Some(View::symbol("Clock")),
            ..Default::default()
        },
    ));
    h.settle();
    let expansion = |h: &Host| {
        let b = h
            .stage
            .frame()
            .blobs
            .iter()
            .find(|b| b.id == BlobId::Expanded(Anchor::Dock))
            .unwrap();
        (b.contour.rect(), b.opacity, b.z)
    };
    let anchor = |h: &Host| {
        let b = h
            .stage
            .frame()
            .blobs
            .iter()
            .find(|b| b.id == BlobId::Anchor(Anchor::Dock))
            .unwrap();
        (b.contour.rect(), b.z)
    };
    h.open();
    let (card, opening, _) = expansion(&h);
    near(card.y, anchor(&h).0.bottom() + 8.);
    near(opening, 0.);
    h.tick(2);
    // 降低动态：卡片矩形直接到位，仅以临界阻尼做透明度淡入。
    let step = critical_step(0.10, 0.002);
    let (opening_rect, opacity, _) = expansion(&h);
    assert_eq!(opening_rect, card);
    near(opacity, step);
    h.settle();
    let large = expansion(&h).0;
    assert_eq!(large, card);
    h.input(Input::OutsideDown);
    h.tick(2);
    let (closing, alpha, z) = expansion(&h);
    assert!(z > anchor(&h).1);
    assert_eq!(closing, large);
    near(alpha, 1. - step);
    h.open();
    let (resumed, resumed_alpha, _) = expansion(&h);
    assert_eq!(resumed, closing);
    near(resumed_alpha, alpha);
    h.settle();
    near(expansion(&h).1, 1.);
    assert_eq!(expansion(&h).0, large);
    h.input(Input::OutsideDown);
    h.settle();
    assert!(!h.tick(1000));
}

#[test]
fn reduced_detached_retires_in_place_with_a_shape_fade_and_a_content_fade() {
    let mut h = Host::new(true);
    let id = ActivityId::new("sample", "parked");
    h.input(Input::Restore(DetachedGroup {
        members: vec![id.clone()],
        placement: Placement::clamped(0.3, 0.4),
    }));
    h.input(snapshot(
        "parked",
        1,
        None,
        ActivityViews {
            compact_leading: Some(View::symbol("Clock").key("ink")),
            ..Default::default()
        },
    ));
    h.settle();
    let id_blob = BlobId::Anchor(h.stage.anchor_for(&id).unwrap());
    let blob = |h: &Host| {
        h.stage
            .frame()
            .blobs
            .iter()
            .find(|b| b.id == id_blob)
            .cloned()
            .unwrap()
    };
    let silhouette = blob(&h).contour;
    let ink = h.samples("ink")[0].rect;
    h.input(Input::Command(HostCommand::End(id)));
    h.tick(2);
    let b = blob(&h);
    assert_eq!(b.contour, silhouette);
    near(b.opacity, 1. - critical_step(0.12, 0.002));
    let s = &h.samples("ink")[0];
    assert_eq!((s.rect, s.scale, s.blur), (ink, 1., 0.));
    near(s.alpha, b.opacity * (1. - critical_step(0.10, 0.002)));
    h.settle();
    assert!(h.stage.frame().blobs.iter().all(|b| b.id != id_blob));
    assert!(!h.tick(1000));
}

#[test]
fn reducing_motion_clears_full_motion_entry_and_collapse_delays() {
    for delay in [60, 50, 20] {
        let mut h = Host::new(false);
        h.update("a", "old", Transition::Fade);
        if delay != 60 {
            h.settle();
            match delay {
                50 => h.open(),
                20 => h.input(Input::Command(HostCommand::End(ActivityId::new(
                    "sample", "a",
                )))),
                _ => unreachable!(),
            }
        }
        assert_eq!(
            h.stage.next_deadline(),
            Some(Duration::from_millis(h.now + delay))
        );
        h.tick(1);
        h.input(Input::ReducedMotion(true));
        assert_eq!(h.stage.next_deadline(), None);
        assert!(h.tick(1));
        h.settle();
        assert!(!h.tick(1000));
    }
}

#[test]
fn reduced_ordinary_content_follows_the_live_blob_during_hiding_and_work_area_changes() {
    let mut h = Host::new(true);
    let views = ActivityViews {
        compact_leading: Some(View::symbol("Clock").key("pin")),
        ..Default::default()
    };
    h.input(snapshot("primary", 90, None, views));
    h.settle();
    let pin = h.samples("pin")[0].rect.midpoint();
    let initial = h.dock_center();
    for input in [
        Input::Hidden(true),
        Input::Hidden(false),
        Input::Viewport(Viewport {
            monitor: Rect::new(0., 0., 1280., 720.),
            work: Rect::new(48., 0., 1232., 720.),
        }),
    ] {
        let starting = h
            .stage
            .frame()
            .blobs
            .iter()
            .find(|b| b.id == BlobId::Anchor(Anchor::Dock))
            .map(|b| b.contour.center);
        h.input(input);
        let mut centers = Vec::new();
        for _ in 0..40 {
            h.tick(5);
            for s in h.samples("pin") {
                let actual = s.rect.midpoint();
                let center = h.dock_center();
                near(actual.x - center.x, pin.x - initial.x);
                near(actual.y - center.y, pin.y - initial.y);
                assert_eq!(s.scale, 1.);
                centers.push(center);
            }
        }
        assert!(
            centers.len() > 1 && centers.windows(2).any(|w| w[0] != w[1]),
            "{starting:?}: {centers:?}"
        );
        h.settle();
    }
}

#[test]
fn reduced_same_key_replacement_tracks_the_moving_blob_in_one_layer() {
    let mut h = Host::new(true);
    let replace = |value| {
        snapshot(
            "primary",
            90,
            None,
            ActivityViews {
                compact_leading: Some(View::text(value, TextStyle::Metric).key("value")),
                ..Default::default()
            },
        )
    };
    h.input(replace("old"));
    h.settle();
    let start = h.dock_center();
    let text = h.samples("value")[0].rect.midpoint();
    h.input(Input::Viewport(Viewport {
        monitor: Rect::new(0., 0., 1280., 720.),
        work: Rect::new(48., 0., 1232., 720.),
    }));
    h.tick(8);
    h.input(replace("new"));
    let mut moving = false;
    let mut hiding = false;
    for frame in 0..10 {
        if frame == 4 {
            h.input(Input::Hidden(true));
        }
        h.tick(4);
        let layer = h.single_value();
        assert_eq!(layer.text, "new");
        let center = h.dock_center();
        moving |= center.x != start.x;
        hiding |= center.y < start.y;
        let p = layer.rect.midpoint();
        near(p.x - center.x, text.x - start.x);
        near(p.y - center.y, text.y - start.y);
        assert_eq!(layer.scale, 1.);
    }
    assert!(moving && hiding);
}

#[test]
fn enabling_reduced_motion_mid_expansion_keeps_anchor_and_card_separate() {
    let mut h = Host::new(false);
    h.update("a", "value", Transition::Fade);
    h.settle();
    let anchor_before = h
        .samples("value")
        .into_iter()
        .find(|s| s.blob == BlobId::Anchor(Anchor::Dock))
        .unwrap();
    h.open();
    h.tick(65);
    let card = |h: &Host| {
        h.samples("value")
            .into_iter()
            .find(|s| matches!(s.blob, BlobId::Expanded(_)))
            .unwrap()
    };
    let before = h.samples("value");
    assert_eq!(before.len(), 2);
    let interrupted = card(&h);
    assert!(interrupted.alpha > 0. && interrupted.alpha < 1.);
    let anchor_now = h
        .samples("value")
        .into_iter()
        .find(|s| s.blob == BlobId::Anchor(Anchor::Dock))
        .unwrap();
    assert_eq!(anchor_now.rect, anchor_before.rect);
    assert_eq!(anchor_now.alpha, 1.);
    h.input(Input::ReducedMotion(true));
    let immediate = h.samples("value");
    assert_eq!(immediate.len(), 2);
    near(card(&h).alpha, interrupted.alpha);
    for _ in 0..160 {
        h.tick(4);
        let layers = h.samples("value");
        for blob in [BlobId::Anchor(Anchor::Dock), BlobId::Expanded(Anchor::Dock)] {
            let group = layers.iter().filter(|s| s.blob == blob).collect::<Vec<_>>();
            assert!(group.len() <= 1);
            if let Some(s) = group.first() {
                assert_eq!((s.scale, s.blur), (1., 0.));
            }
        }
        if h.stage.is_settled() {
            break;
        }
    }
    h.settle();
    let samples = h.samples("value");
    assert_eq!(samples.len(), 2);
    let end = card(&h);
    assert_eq!(end.alpha, 1.);
    near(end.font_size.unwrap(), TextStyle::Kpi.metrics().size);
    let anchor = samples
        .iter()
        .find(|s| s.blob == BlobId::Anchor(Anchor::Dock))
        .unwrap();
    assert_eq!(anchor.rect, anchor_before.rect);
    assert_eq!(anchor.alpha, 1.);
    near(anchor.font_size.unwrap(), TextStyle::Metric.metrics().size);
    assert_eq!(h.stage.frame().blobs.len(), 2);
}

#[test]
fn a_collapse_switched_to_reduced_fades_the_card_out_before_releasing_it() {
    for interrupted_at in [20, 60, 100, 140, 260, 300] {
        let mut h = Host::new(false);
        h.update("a", "value", Transition::Fade);
        h.settle();
        h.open();
        h.settle();
        h.input(Input::OutsideDown);
        for _ in 0..interrupted_at / 4 {
            h.tick(4);
        }
        let card_opacity = |h: &Host| {
            h.stage
                .frame()
                .blobs
                .iter()
                .find(|b| b.id == BlobId::Expanded(Anchor::Dock))
                .map(|b| b.opacity)
        };
        let Some(before) = card_opacity(&h) else {
            h.input(Input::ReducedMotion(true));
            h.settle();
            assert_eq!(h.single_value().blob, BlobId::Anchor(Anchor::Dock));
            continue;
        };
        h.input(Input::ReducedMotion(true));
        let mut previous_alpha = before;
        let mut released = false;
        for _ in 0..180 {
            if let Some(opacity) = card_opacity(&h) {
                previous_alpha = opacity;
            } else {
                assert!(
                    previous_alpha < 0.001,
                    "card vanished at opacity={previous_alpha}, interrupted at {interrupted_at} ms"
                );
                released = true;
                break;
            }
            h.tick(2);
        }
        assert!(released || card_opacity(&h).is_none());
        h.settle();
        let end = h.single_value();
        assert_eq!(end.blob, BlobId::Anchor(Anchor::Dock));
        assert_eq!(end.alpha, 1.);
        assert!(!h.tick(1000));
    }
}

#[test]
fn reopening_during_an_interrupted_collapse_resumes_the_detached_card_in_place() {
    let mut h = Host::new(false);
    h.update("a", "clock", Transition::Fade);
    h.settle();
    h.open();
    h.settle();
    h.input(Input::OutsideDown);
    h.tick(44);
    h.input(Input::ReducedMotion(true));
    h.tick(16);
    let card = |h: &Host| {
        h.samples("value")
            .into_iter()
            .find(|s| matches!(s.blob, BlobId::Expanded(_)))
            .expect("retiring card still rendered")
    };
    let source = card(&h);
    assert!(source.font_size.unwrap() > TextStyle::Metric.metrics().size);
    assert!(source.alpha < 1.);
    h.open();
    let now = card(&h);
    assert_eq!(
        (now.rect, now.font_size, now.alpha),
        (source.rect, source.font_size, source.alpha)
    );
    // 续接现有透明度弹簧（保留速度），不回零重播；随后收敛回完全可见。
    let mut risen = false;
    for _ in 0..80 {
        h.tick(4);
        let resumed = card(&h);
        assert_eq!(resumed.rect, source.rect);
        if resumed.alpha > source.alpha {
            risen = true;
            break;
        }
    }
    assert!(risen);
    h.settle();
    let end = card(&h);
    assert_eq!(
        (end.blob, end.rect, end.font_size, end.alpha),
        (
            BlobId::Expanded(Anchor::Dock),
            source.rect,
            Some(TextStyle::Kpi.metrics().size),
            1.
        )
    );
}

#[test]
fn reversing_the_motion_policy_keeps_each_detached_blob_continuous() {
    for phase in ["entry", "collapse"] {
        let mut h = Host::new(true);
        h.update("a", "value", Transition::Fade);
        h.settle();
        if phase == "collapse" {
            h.open();
            h.settle();
            h.input(Input::OutsideDown);
        } else {
            h.open();
        }
        let blob = |h: &Host| {
            h.stage
                .frame()
                .blobs
                .iter()
                .find(|b| b.id == BlobId::Expanded(Anchor::Dock))
                .map(|b| (b.contour.rect(), b.opacity))
        };
        let before = (0..200)
            .find_map(|_| {
                h.tick(4);
                let (_, opacity) = blob(&h)?;
                (0.2..0.8).contains(&opacity).then(|| blob(&h).unwrap())
            })
            .expect("card has a visible fade sample");
        h.input(Input::ReducedMotion(false));
        let full = blob(&h).unwrap();
        near(full.0.midpoint().distance(before.0.midpoint()), 0.);
        near(full.1, before.1);
        h.tick(8);
        let full = blob(&h).unwrap();
        h.input(Input::ReducedMotion(true));
        let reduced = blob(&h).unwrap();
        near(reduced.0.midpoint().distance(full.0.midpoint()), 0.);
        near(reduced.1, full.1);
        h.input(Input::OutsideDown);
        h.settle();
        let end = h.samples("value");
        assert_eq!(end.len(), 1);
        assert_eq!(
            (end[0].blob, end[0].alpha),
            (BlobId::Anchor(Anchor::Dock), 1.)
        );
        assert!(!h.tick(1000));
    }
}

#[test]
fn detached_card_and_anchor_keep_opacity_and_accent_while_retiring() {
    let mut h = Host::new(false);
    let id = ActivityId::new("sample", "parked");
    let accent = Color::rgb(0x102870);
    let views = ActivityViews {
        compact_leading: Some(View::symbol("Clock").key("shared")),
        compact_trailing: Some(View::symbol("Play").key("stayed")),
        expanded: ExpandedViews {
            center: Some(View::symbol("Clock").key("shared")),
            ..Default::default()
        },
        ..Default::default()
    };
    h.input(Input::Restore(DetachedGroup {
        members: vec![id.clone()],
        placement: Placement::clamped(0.3, 0.4),
    }));
    h.input(snapshot("parked", 1, Some(accent), views));
    h.settle();
    let blob = BlobId::Anchor(h.stage.anchor_for(&id).unwrap());
    let hit = h
        .stage
        .frame()
        .blobs
        .iter()
        .find(|b| b.id == blob)
        .unwrap()
        .contour
        .center;
    h.input(Input::Down(hit, Gesture::Left));
    h.input(Input::Up(hit));
    h.settle();
    let open = h.samples("shared");
    assert_eq!(open.len(), 2);
    assert!(open.iter().any(|s| matches!(s.blob, BlobId::Expanded(_))));
    assert!(open.iter().any(|s| s.blob == blob));
    h.input(Input::OutsideDown);
    h.settle();
    let closed = h.samples("shared");
    assert_eq!(closed.len(), 1);
    assert_eq!(closed[0].blob, blob);
    h.input(Input::Command(HostCommand::End(id)));
    for _ in 0..5 {
        h.tick(10);
        let fill = h
            .stage
            .frame()
            .blobs
            .iter()
            .find(|b| b.id == blob)
            .unwrap()
            .opacity;
        let moved = &h.samples("shared")[0];
        let stayed = &h.samples("stayed")[0];
        assert!(fill < 1. && moved.alpha <= fill);
        near(moved.alpha, stayed.alpha);
        assert_eq!(moved.accent, accent);
        assert_eq!(stayed.accent, moved.accent);
    }
}

#[test]
fn tiny_glyph_in_the_detached_card_settles_without_disturbing_the_anchor() {
    let mut h = Host::new(false);
    h.input(snapshot(
        "a",
        1,
        None,
        ActivityViews {
            compact_leading: Some(View::symbol("Timer").key("icon")),
            expanded: ExpandedViews {
                leading: Some(View::symbol_with("Timer", Some(1e-7), None).key("icon")),
                ..Default::default()
            },
            ..Default::default()
        },
    ));
    h.settle();
    h.open();
    let sample = |h: &Host, expanded: bool| {
        h.samples("icon")
            .into_iter()
            .find(|s| matches!(s.blob, BlobId::Expanded(_)) == expanded)
            .expect("icon per blob")
    };
    near(sample(&h, false).font_size.unwrap(), 16.);
    h.settle();
    assert_eq!(sample(&h, true).font_size, Some(1e-7));
    near(sample(&h, false).font_size.unwrap(), 16.);
    assert!(!h.tick(10));
}

#[test]
fn badge_glyph_in_the_detached_card_keeps_its_size_when_reversed() {
    use island_core::view::ViewKind;
    let mut h = Host::new(false);
    let icon = View::symbol("Timer").key("icon");
    let mut badge = icon.clone();
    let ViewKind::Symbol(s) = &mut badge.kind else {
        unreachable!()
    };
    s.badge = Some(Color::SEMANTIC_WARNING);
    h.input(snapshot(
        "a",
        1,
        None,
        ActivityViews {
            compact_leading: Some(icon),
            expanded: ExpandedViews {
                leading: Some(badge),
                ..Default::default()
            },
            ..Default::default()
        },
    ));
    h.settle();
    let size = |h: &Host, expanded: bool| {
        h.samples("icon")
            .into_iter()
            .find(|s| matches!(s.blob, BlobId::Expanded(_)) == expanded)
            .unwrap()
            .font_size
            .unwrap()
    };
    h.open();
    near(size(&h, false), 16.);
    h.tick(80);
    let current = size(&h, true);
    assert!((16. ..=24.).contains(&current));
    h.input(Input::OutsideDown);
    near(size(&h, true), current);
    h.settle();
    h.open();
    h.settle();
    near(size(&h, true), 24.);
    near(size(&h, false), 16.);
    h.input(Input::OutsideDown);
    near(size(&h, true), 24.);
    h.settle();
    let icons = h.samples("icon");
    assert_eq!(icons.len(), 1);
    assert_eq!(icons[0].blob, BlobId::Anchor(Anchor::Dock));
    near(icons[0].font_size.unwrap(), 16.);
}

#[test]
fn avatar_reorder_and_interrupted_expansion_keep_one_track_per_member() {
    use island_core::view::{DecodedImage, Image, ImageFit, ViewKind};
    use std::sync::Arc;

    let people = |keys: [&str; 2], side: f32, anna: u8| {
        let px = (side * 2.5) as u32;
        let members = keys.map(|key| {
            let blue = if key == "anna" { anna } else { 128 };
            View::new(ViewKind::Image(Image {
                source: Arc::new(DecodedImage {
                    natural: (512, 512),
                    width: px,
                    height: px,
                    source_hash: u64::from(blue),
                    opaque: true,
                    bgra: [blue, 0, 0, 255].repeat((px * px) as usize).into(),
                }),
                size: Some(Size::new(side, side)),
                corner: Some(side * 0.5),
                fit: ImageFit::Avatar,
            }))
            .key(key)
        });
        View::new(ViewKind::AvatarGroup(members.into())).key("team")
    };
    let publish = |keys, side, anna| {
        snapshot(
            "a",
            1,
            None,
            ActivityViews {
                compact_leading: Some(people(keys, side, anna)),
                expanded: ExpandedViews {
                    center: Some(people(keys, 44., anna)),
                    ..Default::default()
                },
                ..Default::default()
            },
        )
    };
    let rect = |h: &Host| {
        let a = h.samples("anna");
        assert_eq!((a.len(), h.samples("bo").len()), (1, 1));
        a[0].rect
    };
    let mut h = Host::new(false);
    h.input(publish(["anna", "bo"], 16., 255));
    h.settle();
    let start = rect(&h);
    // 同源从 40 px 换到 55 px 纹理，重排与尺寸应在同一条轨道上续接。
    h.input(publish(["bo", "anna"], 22., 255));
    near(rect(&h).x, start.x);
    h.tick(40);
    let moving = rect(&h);
    assert!(moving.x > start.x && moving.x < start.x + 16.);
    assert!(moving.width > 16. && moving.width < 22.);
    near(h.samples("anna")[0].alpha, 1.);
    h.stage.draw_commands(|c| {
        if let Paint::Image(src, ImageFit::Avatar) = c.paint {
            assert_eq!(src.width, 55);
        }
    });
    h.open();
    near(rect(&h).x, moving.x);
    h.tick(40);
    let opening = rect(&h);
    h.input(Input::OutsideDown);
    near(rect(&h).width, opening.width);
    h.settle();
    near(rect(&h).x, start.x + 16.);
    near(rect(&h).width, 22.);
    // 同 Key 真正换图仍保留旧图淡出、新图淡入。
    h.input(publish(["bo", "anna"], 22., 64));
    h.tick(40);
    let layers = h.samples("anna");
    assert_eq!(layers.len(), 2);
    assert!(layers.iter().all(|s| s.alpha > 0. && s.alpha < 1.));
    assert_eq!(h.samples("bo").len(), 1);
    h.settle();
    near(rect(&h).width, 22.);
    assert!(!h.tick(1000));
}

#[test]
fn detached_expansion_keeps_compact_trailing_in_place_while_the_card_renders_its_own_slots() {
    use island_core::{layout::Slot, view::DecodedImage};
    use std::sync::Arc;
    let mut h = Host::new(false);
    let pixels = Arc::new(DecodedImage {
        natural: (1, 1),
        width: 1,
        height: 1,
        source_hash: 42,
        opaque: false,
        bgra: vec![0; 4].into_boxed_slice(),
    });
    let image = |side| View::image(pixels.clone(), Some(Size::new(side, side)), Some(6.));
    let group = View::hstack(6., vec![image(20.), View::symbol("Play")]).key("group");
    h.input(snapshot(
        "a",
        1,
        None,
        ActivityViews {
            compact_leading: Some(group),
            compact_trailing: Some(View::hstack(
                6.,
                vec![image(20.).key("cover"), View::symbol("Play").key("play")],
            )),
            expanded: ExpandedViews {
                leading: Some(
                    View::hstack(2., vec![View::text("new", TextStyle::Title)]).key("group"),
                ),
                center: Some(image(40.).key("cover")),
                trailing: Some(View::symbol("Play").key("play")),
                ..Default::default()
            },
            ..Default::default()
        },
    ));
    h.settle();
    let positions = |stage: &Stage<Counting>, slots: &[Slot]| {
        let mut positions = [None; 2];
        stage.draw_commands(|cmd| {
            if slots.contains(&cmd.path.slot) {
                match cmd.paint {
                    Paint::Image(..) => positions[0] = Some(cmd.rect.midpoint()),
                    Paint::Symbol(_) => positions[1] = Some(cmd.rect.midpoint()),
                    _ => {}
                }
            }
        });
        positions.map(Option::unwrap)
    };
    assert_eq!(h.measured.get(), 0, "Compact 不应预先测量 Expanded 文本");
    let anchor_before = positions(&h.stage, &[Slot::CompactTrailing]);
    h.open();
    h.settle();
    let card = h
        .stage
        .frame()
        .blobs
        .iter()
        .find(|b| b.id == BlobId::Expanded(Anchor::Dock))
        .unwrap()
        .contour
        .rect();
    let destination = positions(&h.stage, &[Slot::Center, Slot::Trailing]);
    // 分离展开：紧凑尾部留在锚点，卡片在自身矩形内排版中心与尾部，不从相邻容器迁移。
    assert_eq!(positions(&h.stage, &[Slot::CompactTrailing]), anchor_before);
    for point in destination {
        assert!(
            card.contains(point.x, point.y),
            "{point:?} outside {card:?}"
        );
    }
    let mut leading_text = false;
    h.stage.draw_commands(|c| {
        if let Paint::Text(run) = c.paint
            && run.text.content.as_ref() == "new"
        {
            leading_text = true;
        }
    });
    assert!(leading_text, "card renders its own expanded leading text");
    let expanded = destination;
    for (a, b) in destination.into_iter().zip(expanded) {
        near(a.x, b.x);
        near(a.y, b.y);
    }
    h.input(Input::OutsideDown);
    let returning = positions(&h.stage, &[Slot::CompactTrailing]);
    for (a, b) in anchor_before.into_iter().zip(returning) {
        near(a.x, b.x);
        near(a.y, b.y);
    }
    h.settle();
    assert!(positions(&h.stage, &[Slot::CompactTrailing]) == anchor_before);
}

#[test]
fn replacing_a_banner_keeps_each_outgoing_and_incoming_layers_accent() {
    let mut h = Host::new(false);
    let a = ActivityId::new("sample", "first");
    let b = ActivityId::new("sample", "next");
    let first = Color::rgba(0x1630_2380);
    let next = Color::SEMANTIC_WARNING;
    let alert = |id: &ActivityId, accent| {
        let mut snap = AlertSnapshot::new(
            id.clone(),
            ActivityViews {
                expanded: ExpandedViews {
                    center: Some(View::ring(0.5, None).key("badge")),
                    ..Default::default()
                },
                ..Default::default()
            },
        );
        snap.accent = Some(accent);
        Input::Command(HostCommand::Alert(Box::new(snap)))
    };
    h.input(alert(&a, first));
    h.settle();
    h.input(alert(&b, next));
    h.input(Input::Command(HostCommand::Dismiss(a.clone())));
    for _ in 0..8 {
        h.tick(10);
    }
    let layers = h.samples("badge");
    assert_eq!(layers.len(), 2);
    for (owner, accent) in [(Owner::Alert(a), first), (Owner::Alert(b), next)] {
        assert_eq!(
            layers
                .iter()
                .find(|sample| sample.owner == owner)
                .unwrap()
                .accent,
            accent
        );
    }
}

#[test]
fn opening_and_closing_a_far_slot_keeps_the_docked_end_and_its_ink_still() {
    let dock = BlobId::Anchor(Anchor::Dock);
    let card = BlobId::Expanded(Anchor::Dock);
    for (position, stay) in [
        (DockPosition::BottomLeft, 0),
        (DockPosition::TaskbarRight, 1),
    ] {
        let mut h = Host::new(false);
        h.input(Input::Viewport(Viewport {
            monitor: Rect::new(0., 0., 1280., 768.),
            work: Rect::new(0., 0., 1280., 720.),
        }));
        // 右端 711 DIP 在 150% 下正好落在半像素，中心和宽度的舍入误差不能改变取整方向。
        h.stage.set_taskbars(vec![Taskbar {
            bounds: Rect::new(0., 720., 1280., 48.),
            left: 0.0..200.,
            right: 220.0..719.,
        }]);
        h.input(Input::DockPosition(position));
        let tile = |w, key: &str| View::canvas(w, 22., vec![]).key(key);
        h.input(snapshot(
            "stay",
            2 - stay,
            None,
            ActivityViews {
                compact_leading: Some(tile(80.2, "fixed")),
                ..Default::default()
            },
        ));
        let publish = |w| {
            snapshot(
                "open",
                1 + stay,
                None,
                ActivityViews {
                    compact_leading: Some(tile(w, "moving")),
                    expanded: ExpandedViews {
                        center: Some(tile(98., "moving")),
                        ..Default::default()
                    },
                    ..Default::default()
                },
            )
        };
        h.input(publish(121.));
        h.settle();
        let slot = |h: &Host, i| h.stage.segments(&dock).nth(i).unwrap().rect.midpoint();
        let stay = usize::from(stay);
        let anchor_width = |h: &Host| {
            h.stage
                .frame()
                .blobs
                .iter()
                .find(|b| b.id == dock)
                .unwrap()
                .contour
                .rect()
                .width
        };
        let fixed = slot(&h, stay);
        let ink = h.samples("fixed")[0].rect.x;
        let start = anchor_width(&h);
        let open = |h: &mut Host| {
            let p = slot(h, 1 - stay);
            h.input(Input::Down(p, Gesture::Left));
            h.input(Input::Up(p));
        };
        let advance = |h: &mut Host, frames| {
            for _ in 0..frames {
                h.tick(7);
                let anchor = h.stage.frame().blobs.iter().find(|b| b.id == dock).unwrap();
                assert_eq!(anchor.raster_x, [8., 711.][stay]);
                assert!((slot(h, stay).x - fixed.x).abs() < 0.05);
                assert!((h.samples("fixed")[0].rect.x - ink).abs() < 0.05);
            }
            anchor_width(h)
        };
        open(&mut h);
        // 分离展开：锚点胶囊与停靠端/墨迹全程不动；卡片独立呈现并保持 380 DIP 宽。
        assert_eq!(advance(&mut h, 24), start);
        let card_width = |h: &Host| {
            h.stage
                .frame()
                .blobs
                .iter()
                .find(|b| b.id == card)
                .map(|b| b.contour.rect().width)
        };
        h.settle();
        assert_eq!(anchor_width(&h), start);
        near(card_width(&h).unwrap(), 380.);
        h.input(Input::OutsideDown);
        near(advance(&mut h, 150), start);
        h.settle();
        assert!(card_width(&h).is_none());
        // 插件刷新让外框中心正在移动，此时展开仍保持停靠端与锚点不吸收卡片宽度。
        h.input(publish(126.));
        h.tick(7);
        open(&mut h);
        let refreshed = advance(&mut h, 150);
        h.settle();
        near(card_width(&h).unwrap(), 380.);
        assert_eq!(anchor_width(&h), refreshed);
        assert!(refreshed != start);
        assert!(h.stage.is_settled());
    }
}

#[test]
fn detached_card_leaves_anchor_slots_and_neighbours_in_place() {
    for above in [false, true] {
        for reduced in [false, true] {
            for frame_ms in [4, 8, 16] {
                let mut h = Host::new(reduced);
                let source = ActivityId::new("sample", "source");
                let neighbour = ActivityId::new("sample", "neighbour");
                if above {
                    h.input(Input::Restore(DetachedGroup {
                        members: vec![source.clone(), neighbour.clone()],
                        placement: Placement::clamped(0.65, 0.95),
                    }));
                }
                let tile = |width, name: &str| View::canvas(width, 22., vec![]).key(name);
                let moving = tile(26., "moving");
                for (id, priority, views) in [
                    (
                        source.clone(),
                        2,
                        ActivityViews {
                            compact_leading: Some(tile(96., "leading")),
                            compact_trailing: Some(moving.clone()),
                            expanded: ExpandedViews {
                                leading: Some(tile(40., "leading")),
                                trailing: Some(moving),
                                ..Default::default()
                            },
                            ..Default::default()
                        },
                    ),
                    (
                        neighbour.clone(),
                        1,
                        ActivityViews {
                            compact_leading: Some(tile(22., "staying")),
                            compact_trailing: Some(tile(42., "label")),
                            ..Default::default()
                        },
                    ),
                ] {
                    h.input(Input::Command(HostCommand::Upsert(Box::new(
                        ActivitySnapshot {
                            id,
                            channel: "default".into(),
                            priority,
                            active: false,
                            accent: None,
                            views,
                        },
                    ))));
                }
                h.settle();
                let anchor = BlobId::Anchor(h.stage.anchor_for(&source).unwrap());
                let card = BlobId::Expanded(*anchor.anchor());
                let slots = |h: &Host| {
                    h.stage
                        .segments(&anchor)
                        .map(|s| (s.owner.clone(), s.rect))
                        .collect::<Vec<_>>()
                };
                let before_slots = slots(&h);
                let residents = [h.samples("staying")[0].rect, h.samples("label")[0].rect];
                let row = h.stage.segments(&anchor).next().unwrap().rect;
                let at = row.midpoint();
                h.input(Input::Down(at, Gesture::Left));
                h.input(Input::Up(at));
                let mut samples = 0;
                while h.tick(frame_ms) {
                    // 分离展开：锚点槽位与邻居全程不动，不吸收/迁移单元内容。
                    assert_eq!(slots(&h), before_slots);
                    let anchor_rect = h
                        .stage
                        .frame()
                        .blobs
                        .iter()
                        .find(|b| b.id == anchor)
                        .unwrap()
                        .contour
                        .rect();
                    let card_blob = h
                        .stage
                        .frame()
                        .blobs
                        .iter()
                        .find(|b| b.id == card)
                        .unwrap()
                        .clone();
                    let card_rect = card_blob.contour.rect();
                    assert!(
                        card_rect.y >= anchor_rect.bottom() - 0.01
                            || card_rect.bottom() <= anchor_rect.y + 0.01,
                        "above={above} reduced={reduced}: anchor={anchor_rect:?} card={card_rect:?}"
                    );
                    for ink in h.samples("moving").into_iter().chain(h.samples("leading")) {
                        if ink.blob != card {
                            continue;
                        }
                        let r = ink.rect;
                        for staying in residents {
                            assert!(
                                r.right() <= staying.x
                                    || r.x >= staying.right()
                                    || r.bottom() <= staying.y
                                    || r.y >= staying.bottom(),
                                "above={above} reduced={reduced} sample={samples}: {r:?} crosses {staying:?}"
                            );
                        }
                    }
                    samples += 1;
                    assert!(samples < 2000 / frame_ms, "expansion must settle");
                }
                assert!(samples > 1);
                assert_eq!(slots(&h), before_slots);
                let settled = h.stage.frame().blobs.clone();
                let anchor_rect = settled
                    .iter()
                    .find(|b| b.id == anchor)
                    .unwrap()
                    .contour
                    .rect();
                let card_rect = settled
                    .iter()
                    .find(|b| b.id == card)
                    .unwrap()
                    .contour
                    .rect();
                assert!(
                    (card_rect.y - anchor_rect.bottom() - 8.).abs() < 0.05
                        || (anchor_rect.y - card_rect.bottom() - 8.).abs() < 0.05,
                    "above={above} reduced={reduced}: anchor={anchor_rect:?} card={card_rect:?}"
                );
                let expanded_ink = h
                    .samples("moving")
                    .into_iter()
                    .find(|s| s.blob == card && matches!(s.blob, BlobId::Expanded(_)));
                let expanded_ink = expanded_ink.expect("card shows its own moving ink");
                let resident = h.samples("staying")[0].rect;
                assert!(if above {
                    expanded_ink.rect.bottom() < resident.y
                } else {
                    expanded_ink.rect.y > resident.bottom()
                });
                assert!(h.stage.is_settled());
                assert!(!h.tick(1000));
            }
        }
    }
}
