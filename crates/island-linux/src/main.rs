mod render;
mod x11;

use std::time::{Duration, Instant};

use island_core::geometry::Viewport;
use island_core::stage::Stage;
use island_core::view::Rect;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let x11 = x11::X11::connect()?;
    let (width, height, scale) = {
        let s = x11.surface();
        (s.width, s.height, s.scale)
    };
    let mut renderer = render::Renderer::new(width, height, scale)?;
    let measurer = render::Measurer::load()?;
    let dip = Rect {
        x: 0.0,
        y: 0.0,
        width: f32::from(width) / scale,
        height: f32::from(height) / scale,
    };
    let viewport = Viewport {
        monitor: dip,
        work: dip,
    };
    let mut stage = Stage::new(viewport, false, measurer);
    // Content-driven click-through shaping is refined per frame; the initial
    // region is the whole surface so the window can receive input.
    x11.set_input(&[(0, 0, width, height)])?;

    let start = Instant::now();
    let mut prev = start;
    let render_once = std::env::args().any(|a| a == "--render-once");
    loop {
        let now = Instant::now();
        let dt = (now - prev).as_secs_f32().clamp(1.0 / 120.0, 0.1);
        prev = now;
        let at = now - start;
        // Pump animation frames while the stage has work; idle at 0 fps.
        let mut dirty = false;
        for _ in 0..4 {
            if !stage.advance(dt, at) {
                break;
            }
            dirty = true;
        }
        if render_once {
            prev = start + render::settle(&mut stage, at, at + Duration::from_millis(500));
        }
        if dirty || render_once {
            let bytes = renderer.render(&stage);
            x11.put_bgra(0, 0, width, height, bytes)?;
        }
        if render_once {
            return Ok(());
        }
        let timeout = stage
            .next_deadline()
            .map(|d| d.saturating_sub(at).min(Duration::from_millis(250)));
        let _ = x11.wait(timeout);
        for _ in x11.take_events() {}
    }
}
