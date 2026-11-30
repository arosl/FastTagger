//! The window without a display (`--headless`, a `ui-test` build only): the same [`App`] in the same
//! egui, with nothing around it. There is no native window, no OpenGL and no native dialog; what would
//! be drawn becomes a picture when one is asked for ([`Painter`]). So it runs where no desktop is, as in
//! an automated test run and in a Windows session over SSH.

use crate::app::App;
use crate::raster::Painter;
use eframe::egui::{Context, Event, OutputCommand, RawInput, Rect, Vec2, ViewportCommand, ViewportId, pos2};
use std::sync::Arc;
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::time::{Duration, Instant};

/// The least time from a frame to the next.
const FRAME: Duration = Duration::from_millis(8);

/// Runs the window until the process ends.
pub fn run(ctx: &Context, app: &mut App, size: Vec2) {
    let started = Instant::now();
    let (wake, woken) = channel();
    ctx.set_request_repaint_callback(move |info| {
        // A delay without an end is no request.
        if let Some(at) = Instant::now().checked_add(info.delay) {
            let _ = wake.send(at);
        }
    });
    let mut painter = Painter::default();
    let mut events = Vec::new();
    let mut clipboard = String::new();
    loop {
        let mut input = RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), size / ctx.zoom_factor())),
            time: Some(started.elapsed().as_secs_f64()),
            max_texture_side: Some(8192),
            events: std::mem::take(&mut events),
            ..RawInput::default()
        };
        if let Some(viewport) = input.viewports.get_mut(&ViewportId::ROOT) {
            viewport.native_pixels_per_point = Some(1.0);
            viewport.focused = Some(true);
        }
        let mut output = ctx.run_ui(input, |ui| {
            app.before_it_is_drawn(ui.ctx());
            app.show_window(ui);
        });
        painter.set(&output.textures_delta);
        for command in output.platform_output.commands {
            if let OutputCommand::CopyText(text) = command {
                clipboard = text;
            }
        }
        let mut next = None;
        let mut pictures = Vec::new();
        for (_, viewport) in output.viewport_output {
            next = next
                .into_iter()
                .chain(Instant::now().checked_add(viewport.repaint_delay))
                .min();
            for command in viewport.commands {
                match command {
                    ViewportCommand::Screenshot(callback) => pictures.push(callback),
                    ViewportCommand::RequestCopy => events.push(Event::Copy),
                    ViewportCommand::RequestCut => events.push(Event::Cut),
                    ViewportCommand::RequestPaste => events.push(Event::Paste(clipboard.clone())),
                    _ => {}
                }
            }
        }
        if !pictures.is_empty() {
            let ground = ctx.global_style().visuals.panel_fill;
            let shapes = ctx.tessellate(output.shapes, output.pixels_per_point);
            let picture = Arc::new(painter.paint(&shapes, output.pixels_per_point, size, ground));
            for callback in pictures {
                callback.complete(Arc::clone(&picture));
            }
        }
        painter.free(&output.textures_delta);
        output.textures_delta.clear();

        // Until the next frame that somebody asked for, in it or meanwhile.
        std::thread::sleep(FRAME);
        if !events.is_empty() {
            next = Some(Instant::now());
        }
        loop {
            while let Ok(at) = woken.try_recv() {
                next = next.into_iter().chain([at]).min();
            }
            let left = next.map(|at| at.saturating_duration_since(Instant::now()));
            let more = match left {
                Some(Duration::ZERO) => break,
                Some(left) => woken.recv_timeout(left),
                None => woken.recv().map_err(|_| RecvTimeoutError::Disconnected),
            };
            match more {
                Ok(at) => next = next.into_iter().chain([at]).min(),
                Err(RecvTimeoutError::Timeout) => break,
                // The callback is in the context, which is here.
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }
}
