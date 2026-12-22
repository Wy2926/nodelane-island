use super::*;
use island_core::view::{ScrollMode, TextScroll, TextSpan, Truncate, ViewKind};

fn title(style: TextStyle, width: f32) -> View {
    let mut v = View::text("城市漫游指南 · 冬季特别放送 · 海边的日落", style)
        .key("title")
        .frame(Some(width), None);
    let ViewKind::Text(t) = &mut v.kind else {
        unreachable!()
    };
    let end = t.content.encode_utf16().count() as u32;
    t.spans = [(0..6, 0xff6633), (end - 5..end, 0x30d158)]
        .map(|(range, color)| TextSpan {
            range,
            color: Some(Color::rgb(color)),
            highlight: true,
            progress: None,
        })
        .into();
    t.truncate = Truncate::Head;
    t.scroll = Some(TextScroll::Auto {
        mode: ScrollMode::Loop,
        speed: 64.,
        duration_ms: None,
        delay_ms: 0,
        end_delay_ms: 0,
        gap: 20.,
    });
    v
}

#[test]
fn text_scroll_static_preview_keeps_the_requested_truncation() -> TestResult {
    use island_core::{activity::Presentation, clock::ProgressBinding, prefs::PreviewResponse};
    let _apartment = Apartment::init()?;
    let mut renderer = PreviewRenderer::new()?;
    let mut render = |label| {
        let response = PreviewResponse {
            views: ActivityViews {
                compact_leading: Some(label),
                ..Default::default()
            },
            accent: None,
        };
        renderer.pixels(&response, Presentation::Compact, None, 2., f32::MAX)
    };
    let mut label = title(TextStyle::Label, 128.);
    let auto = render(label.clone())?;
    let ViewKind::Text(t) = &mut label.kind else {
        unreachable!()
    };
    t.scroll = None;
    let plain = render(label.clone())?;
    let ViewKind::Text(t) = &mut label.kind else {
        unreachable!()
    };
    t.scroll = Some(TextScroll::Progress(ProgressBinding::fixed(0.5)));
    assert!(auto.bgra == plain.bgra && render(label)?.bgra == plain.bgra);
    Ok(())
}

#[test]
fn text_scroll_clips_both_loop_copies_and_highlights_to_the_moving_viewport() -> TestResult {
    for scale in [1.25, 2.] {
        let mut d = Desktop::new(scale, true)?;
        d.activity(
            "scroll",
            1,
            ActivityViews {
                compact_leading: Some(title(TextStyle::Label, 128.)),
                expanded: ExpandedViews {
                    center: Some(title(TextStyle::Title, 192.)),
                    ..Default::default()
                },
                ..Default::default()
            },
        );
        d.settle();
        let before = d.capture(None)?;
        d.input(Input::ReducedMotion(false));
        d.advance(Duration::from_millis(1));
        let mut sample = None;
        d.stage.draw_commands(|c| {
            if let Paint::Text(run) = c.paint {
                sample = Some((c.rect, run.natural_width, c.text_offset.unwrap()));
            }
        });
        let (r, width, offset) = sample.unwrap();
        let start = d.capture(None)?;
        // 包括两端的浅底，任何有色像素都必须落在实时 View 内。
        let ends = |image: &Pixels, viewport: Rect| {
            let mut seen = (false, false);
            for (i, &[_, g, red, _]) in image.bgra.as_chunks::<4>().0.iter().enumerate() {
                if red.abs_diff(g) > 16 {
                    let x = image.left + (i as u32 % image.width) as i32;
                    let y = image.top + (i as u32 / image.width) as i32;
                    assert!(
                        viewport
                            .outset(1. / scale)
                            .contains(x as f32 / scale, y as f32 / scale)
                    );
                    seen.0 |= red > g;
                    seen.1 |= g > red;
                }
            }
            seen
        };
        assert_eq!(ends(&before, r), (false, true));
        assert_eq!(ends(&start, r), (true, false));
        // 末尾 54 DIP 和下一份开头 54 DIP 之间应留出完整的 20 DIP 间隔。
        d.advance(Duration::from_secs_f32((width - 54. - offset) / 64.));
        let seam = d.capture(None)?;
        assert_eq!(ends(&seam, r), (true, true));
        for dx in 56..72 {
            let p = Point::new(r.x + dx as f32, r.midpoint().y);
            assert_eq!(d.pixel(&seam, p), bgra(Color::ISLAND_BG));
        }
        d.open();
        for _ in 0..70 {
            d.advance(Duration::from_millis(8));
        }
        let moving = d.capture(None)?;
        let card = d.blob(BlobId::Expanded(Anchor::Dock)).contour;
        let mut checked = false;
        let mut seen = (false, false);
        d.stage.draw_commands(|c| {
            if matches!(c.blob, BlobId::Expanded(_))
                && matches!(c.paint, Paint::Text(_))
                && c.text_offset.is_some()
            {
                checked = true;
                for (i, &[_, g, red, _]) in moving.bgra.as_chunks::<4>().0.iter().enumerate() {
                    let x = moving.left + (i as u32 % moving.width) as i32;
                    let y = moving.top + (i as u32 / moving.width) as i32;
                    let p = Point::new((x as f32 + 0.5) / scale, (y as f32 + 0.5) / scale);
                    if card.sdf(p) >= 0. || red.abs_diff(g) <= 16 {
                        continue;
                    }
                    assert!(
                        c.rect.outset(1. / scale).contains(p.x, p.y),
                        "card text ink must clip to its moving viewport: {p:?} outside {:?}",
                        c.rect
                    );
                    seen.0 |= red > g;
                    seen.1 |= g > red;
                }
            }
        });
        assert!(checked, "detached card has its own scrolling title");
        assert!(
            seen != (false, false),
            "card title highlight must be visible"
        );
        export_dpi(
            "ISLAND_EXPORT_TEXT_SCROLL_FRAMES",
            scale,
            vec![
                ("before", before),
                ("start", start),
                ("loop", seam),
                ("moving", moving),
            ],
        )?;
    }
    Ok(())
}
