use super::*;
use island_core::{activity::ExpandedSize, stage::NavigationKey, view::WheelPicker};

fn columns(first: &str, index: usize) -> ActivitySnapshot {
    let column = |key: &str, wrap| {
        View::wheel_picker(WheelPicker {
            items: [first.into(), "B".into(), "C".into(), "D".into()].into(),
            index,
            wrap,
        })
        .key(key)
    };
    let mut a = snapshot("picker", 1);
    a.views.expanded = ExpandedViews {
        size: ExpandedSize::Xl,
        header_height: Some(0.),
        bottom: Some(View::pager(vec![
            View::hstack(8., vec![column("left", false), column("right", true)]),
            View::symbol("Music"),
        ])),
        ..Default::default()
    };
    a
}

fn open(reduced: bool) -> Host {
    let mut h = Host::new(reduced);
    h.upsert(columns("A", 0));
    h.input(Input::OpenActivity(id("picker"), false));
    h.ticks(180);
    h
}

fn column(h: &Host, key: &str) -> (Rect, f32) {
    let mut found = None;
    h.stage.draw_commands(|c| {
        if c.interactive
            && matches!(c.paint, Paint::WheelPicker(_))
            && c.node == &NodeId::Stable(Identity::Key(key.into()))
        {
            found = Some((c.rect, c.progress.unwrap()));
        }
    });
    found.expect("当前页可交互的滚轮选择器")
}

fn commits(h: &mut Host, key: &str) -> Vec<usize> {
    h.stage
        .drain_events()
        .map(|e| {
            let StageEvent::WheelPickerCommit {
                owner, node, index, ..
            } = e
            else {
                panic!("unexpected event: {e:?}");
            };
            assert_eq!(owner, Owner::Activity(id("picker")));
            assert_eq!(node, NodeId::Stable(Identity::Key(key.into())));
            index
        })
        .collect()
}

#[test]
fn wheel_steps_accumulate_only_within_one_column_and_never_turn_the_page() {
    for reduced in [false, true] {
        let mut h = open(reduced);
        let left = column(&h, "left").0.midpoint();
        let right = column(&h, "right").0.midpoint();
        let wheel = |point, delta| Input::Wheel { point, delta };
        h.input(wheel(left, -60));
        h.input(wheel(right, -60));
        assert!(commits(&mut h, "right").is_empty());
        h.input(wheel(right, -60));
        h.input(wheel(right, -240));
        h.input(wheel(right, -120));
        h.input(wheel(right, 120));
        assert_eq!(commits(&mut h, "right"), [1, 3, 0, 3]);
        h.input(wheel(left, 120));
        h.input(wheel(left, -480));
        h.input(wheel(left, -120));
        assert_eq!(commits(&mut h, "left"), [3]);
        h.ticks(180);
        assert_eq!(column(&h, "left").1, 3.);
        h.upsert(columns("A", 0));
        h.ticks(180);
        assert_eq!(column(&h, "left").1, 0.);
        assert_eq!(column(&h, "right").1, 0.);
        assert_eq!(h.ticks(144), 0);
        assert_eq!(h.stage.next_deadline(), None);
    }
}

#[test]
fn a_long_jump_keeps_the_requested_index_and_animates_only_the_last_viewport() {
    let mut h = Host::new(false);
    let mut a = snapshot("picker", 1);
    a.views.expanded.bottom = Some(
        View::wheel_picker(WheelPicker {
            items: (0..1000).map(|n| n.to_string().into()).collect(),
            index: 0,
            wrap: false,
        })
        .key("long"),
    );
    h.upsert(a.clone());
    h.input(Input::OpenActivity(id("picker"), false));
    h.ticks(180);
    let point = column(&h, "long").0.midpoint();
    h.input(Input::Wheel {
        point,
        delta: -999 * 120,
    });
    assert_eq!(commits(&mut h, "long"), [999]);
    assert_eq!(column(&h, "long").1, 996.);
    assert!(h.ticks(180) < 180);
    assert_eq!(column(&h, "long").1, 999.);

    // 插件回传原值拒绝选择，回程也只播放最后一屏，且不重复提交。
    h.upsert(a);
    assert_eq!(column(&h, "long").1, 3.);
    assert!(h.ticks(180) < 180);
    assert_eq!(column(&h, "long").1, 0.);
    assert!(commits(&mut h, "long").is_empty());
}

#[test]
fn drag_previews_locally_and_snaps_once_while_taps_select_visible_neighbors() {
    for reduced in [false, true] {
        let mut h = open(reduced);
        let rect = column(&h, "left").0;
        let mid = rect.midpoint();
        let row = |dy: f32| Point::new(mid.x, mid.y + dy * rect.height / 3.);
        h.click(mid);
        h.click(row(-1.));
        h.click(row(1.));
        assert_eq!(commits(&mut h, "left"), [1]);
        h.ticks(180);
        h.input(left_down(mid));
        h.input(Input::Move(row(-1.3)));
        h.tick();
        near(column(&h, "left").1, 2.3);
        assert!(h.stage.pointer_captured());
        assert!(commits(&mut h, "left").is_empty());
        h.input(Input::Up(row(-1.6)));
        assert!(!h.stage.pointer_captured());
        assert_eq!(commits(&mut h, "left"), [3]);
        h.ticks(180);
        assert_eq!(column(&h, "left").1, 3.);
        h.click(row(-1.));
        assert_eq!(commits(&mut h, "left"), [2]);
    }
}

#[test]
fn changing_items_reloading_and_losing_capture_cancel_the_preview() {
    for cancel in [
        Input::Command(HostCommand::Upsert(Box::new(columns("Z", 0)))),
        Input::Reload("test".into()),
        Input::CaptureLost,
        Input::Key(NavigationKey::Escape),
    ] {
        let mut h = open(false);
        let rect = column(&h, "right").0;
        let p = rect.midpoint();
        let drag = Point::new(p.x, p.y + rect.height / 3.);
        h.input(left_down(p));
        h.input(Input::Move(drag));
        h.ticks(180);
        near(column(&h, "right").1, -1.);
        let reload = matches!(cancel, Input::Reload(_));
        h.input(cancel);
        assert!(!h.stage.pointer_captured());
        if reload {
            h.upsert(columns("A", 0));
        }
        h.input(Input::Up(drag));
        assert!(commits(&mut h, "right").is_empty());
        h.ticks(180);
        assert_eq!(column(&h, "right").1, 0.);
    }
}

#[test]
fn releasing_on_the_start_after_a_new_publication_commits_the_visible_item() {
    let mut h = open(false);
    let rect = column(&h, "left").0;
    let mid = rect.midpoint();
    h.input(left_down(mid));
    h.input(Input::Move(Point::new(mid.x, mid.y - rect.height / 3.)));
    h.upsert(columns("A", 2));
    h.tick();
    near(column(&h, "left").1, 1.);
    h.input(Input::Up(mid));
    assert_eq!(commits(&mut h, "left"), [0]);
    h.upsert(columns("A", 0));
    h.ticks(180);
    assert_eq!(column(&h, "left").1, 0.);
}

#[test]
fn two_item_wrap_keeps_input_direction_when_confirmed_before_the_first_frame() {
    let binary = |index| {
        let mut a = snapshot("picker", 1);
        a.views.expanded.bottom = Some(
            View::wheel_picker(WheelPicker {
                items: ["A".into(), "B".into()].into(),
                index,
                wrap: true,
            })
            .key("binary"),
        );
        a
    };
    for delta in [-120, 120] {
        let mut h = Host::new(false);
        h.upsert(binary(0));
        h.input(Input::OpenActivity(id("picker"), false));
        h.ticks(180);
        let point = column(&h, "binary").0.midpoint();
        h.input(Input::Wheel { point, delta });
        assert_eq!(commits(&mut h, "binary"), [1]);
        h.upsert(binary(1));
        h.tick();
        let progress = column(&h, "binary").1;
        let distance = (progress * -delta.signum() as f32).rem_euclid(2.);
        assert!(
            distance > 0. && distance < 1.,
            "delta={delta} progress={progress}"
        );
    }
}

#[test]
fn wrapping_continues_one_row_across_publication_and_returns_to_idle() {
    for reduced in [false, true] {
        let mut h = open(reduced);
        let point = column(&h, "right").0.midpoint();
        h.input(Input::Move(point));
        h.ticks(180);
        h.input(Input::Wheel { point, delta: 120 });
        assert_eq!(commits(&mut h, "right"), [3]);
        assert!(h.tick());
        let preview = column(&h, "right").1;
        if reduced {
            assert_eq!(preview, -1.);
        } else {
            assert!((-1. ..0.).contains(&preview));
        }
        h.upsert(columns("A", 3));
        near(column(&h, "right").1, preview + 4.);
        let frames = 1 + h.ticks(180);
        println!("滚轮选择器 144 Hz，减少动态效果 {reduced}，共 {frames} 帧");
        assert!(frames < 180);
        assert_eq!(column(&h, "right").1, 3.);
        assert_eq!(h.ticks(144), 0);
        assert_eq!(h.stage.next_deadline(), None);
    }
}

#[test]
fn keyboard_moves_between_columns_and_reports_the_target_before_the_spring_settles() {
    use NavigationKey::*;
    let mut h = open(false);
    h.input(Input::BeginNavigation);
    h.input(Input::Key(Up));
    h.input(Input::Key(Down));
    assert_eq!(commits(&mut h, "left"), [1]);
    h.input(Input::Key(Right));
    h.input(Input::Key(Up));
    assert_eq!(commits(&mut h, "right"), [3]);
    let (_, Paint::WheelPicker(picker)) = h.stage.focused_control().unwrap() else {
        panic!("expected picker");
    };
    assert_eq!(picker.index, 3);
    h.input(Input::Key(Left));
    h.input(Input::Key(Up));
    assert_eq!(commits(&mut h, "left"), [0]);
}
