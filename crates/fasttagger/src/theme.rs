//! How the window looks: the colours of the light and the dark look, the fonts, and the icons, which
//! are drawn and not taken from a font. Photos are the only strong colours in the window, so
//! everything around them is a neutral grey; one accent marks what can be done and what is
//! selected, amber is what is staged and not written, and green is what is written.

use eframe::egui::{
    self, Align, Color32, Context, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, IconData, Margin,
    Painter, Pos2, Rect, Response, RichText, Role, Sense, Shadow, Stroke, StrokeKind, TextStyle, Theme, Ui, Vec2,
    Visuals, WidgetInfo, WidgetText, pos2, vec2,
};
use std::sync::Arc;

/// The colours of one look. Every pair of text and ground that the window uses is checked by the
/// tests of this module.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Colors {
    /// Behind the photos.
    pub canvas: Color32,
    /// The bars and the keyword panel.
    pub panel: Color32,
    /// Entry boxes, and what stands out of a panel.
    pub field: Color32,
    /// A row or a button under the pointer.
    pub hover: Color32,
    /// Thin lines between areas.
    pub line: Color32,
    /// The outline of entry boxes and tick boxes.
    pub outline: Color32,
    pub text: Color32,
    /// Text that is read second.
    pub quiet: Color32,
    /// Text of what cannot be used now. It stays readable.
    pub disabled: Color32,
    pub accent: Color32,
    /// Text on the accent.
    pub on_accent: Color32,
    /// Behind what is selected.
    pub selected: Color32,
    /// Staged and not written: the text, and what is behind it.
    pub staged: Color32,
    pub staged_ground: Color32,
    /// Written.
    pub written: Color32,
    pub written_ground: Color32,
    /// What went wrong.
    pub problem: Color32,
    pub problem_ground: Color32,
    /// Behind what was searched for.
    pub found: Color32,
}

const LIGHT: Colors = Colors {
    canvas: Color32::from_rgb(0xEE, 0xEF, 0xF1),
    panel: Color32::from_rgb(0xFB, 0xFB, 0xFC),
    field: Color32::from_rgb(0xFF, 0xFF, 0xFF),
    hover: Color32::from_rgb(0xE8, 0xEA, 0xEE),
    line: Color32::from_rgb(0xDD, 0xDF, 0xE4),
    outline: Color32::from_rgb(0x85, 0x8B, 0x97),
    text: Color32::from_rgb(0x1B, 0x1D, 0x22),
    quiet: Color32::from_rgb(0x55, 0x5B, 0x66),
    disabled: Color32::from_rgb(0x6C, 0x72, 0x7D),
    accent: Color32::from_rgb(0x2B, 0x56, 0xC6),
    on_accent: Color32::from_rgb(0xFF, 0xFF, 0xFF),
    selected: Color32::from_rgb(0xD9, 0xE3, 0xFB),
    staged: Color32::from_rgb(0x7A, 0x4B, 0x00),
    staged_ground: Color32::from_rgb(0xFF, 0xEE, 0xCC),
    written: Color32::from_rgb(0x16, 0x62, 0x37),
    written_ground: Color32::from_rgb(0xDC, 0xF3, 0xE3),
    problem: Color32::from_rgb(0xA8, 0x1E, 0x17),
    problem_ground: Color32::from_rgb(0xFD, 0xE7, 0xE5),
    found: Color32::from_rgb(0xFF, 0xEE, 0x6B),
};

const DARK: Colors = Colors {
    canvas: Color32::from_rgb(0x16, 0x17, 0x1A),
    panel: Color32::from_rgb(0x1F, 0x21, 0x25),
    field: Color32::from_rgb(0x2A, 0x2D, 0x33),
    hover: Color32::from_rgb(0x32, 0x35, 0x3C),
    line: Color32::from_rgb(0x34, 0x37, 0x3E),
    outline: Color32::from_rgb(0x7C, 0x82, 0x8E),
    text: Color32::from_rgb(0xEC, 0xED, 0xF0),
    quiet: Color32::from_rgb(0xAE, 0xB3, 0xBD),
    disabled: Color32::from_rgb(0x95, 0x9A, 0xA5),
    accent: Color32::from_rgb(0x8E, 0xAC, 0xFF),
    on_accent: Color32::from_rgb(0x0C, 0x14, 0x30),
    selected: Color32::from_rgb(0x2A, 0x37, 0x5C),
    staged: Color32::from_rgb(0xF6, 0xC3, 0x6B),
    staged_ground: Color32::from_rgb(0x43, 0x34, 0x17),
    written: Color32::from_rgb(0x86, 0xD9, 0xA4),
    written_ground: Color32::from_rgb(0x1D, 0x3B, 0x2A),
    problem: Color32::from_rgb(0xFF, 0xA8, 0x9E),
    problem_ground: Color32::from_rgb(0x4A, 0x23, 0x21),
    found: Color32::from_rgb(0x54, 0x4C, 0x00),
};

impl Colors {
    pub fn of(theme: Theme) -> &'static Colors {
        match theme {
            Theme::Light => &LIGHT,
            Theme::Dark => &DARK,
        }
    }
}

/// The colours of the look that the window has now.
pub fn colors(ui: &Ui) -> &'static Colors {
    Colors::of(if ui.visuals().dark_mode {
        Theme::Dark
    } else {
        Theme::Light
    })
}

/// The heavier weight of the font.
pub fn medium() -> FontFamily {
    FontFamily::Name("medium".into())
}

pub const SMALL: f32 = 12.0;
pub const BODY: f32 = 14.0;
pub const TITLE: f32 = 16.0;

/// Text in the heavier weight.
pub fn strong(text: impl Into<String>, size: f32) -> RichText {
    RichText::new(text).font(FontId::new(size, medium()))
}

fn fonts() -> FontDefinitions {
    let mut fonts = FontDefinitions::empty();
    let data: [(&str, &'static [u8]); 2] = [
        ("Roboto", include_bytes!("../fonts/Roboto-Regular.ttf")),
        ("Roboto Medium", include_bytes!("../fonts/Roboto-Medium.ttf")),
    ];
    for (name, bytes) in data {
        fonts
            .font_data
            .insert(name.to_string(), Arc::new(FontData::from_static(bytes)));
    }
    // What Roboto has no sign for comes from the fonts of the system, which the window's backend
    // adds at the end of each family.
    let regular = vec!["Roboto".to_string()];
    fonts.families.insert(FontFamily::Proportional, regular.clone());
    fonts.families.insert(FontFamily::Monospace, regular);
    fonts.families.insert(medium(), vec!["Roboto Medium".to_string()]);
    fonts
}

fn visuals(theme: Theme) -> Visuals {
    let c = Colors::of(theme);
    let mut v = match theme {
        Theme::Light => Visuals::light(),
        Theme::Dark => Visuals::dark(),
    };
    let radius = CornerRadius::same(6);
    v.override_text_color = None;
    v.weak_text_color = Some(c.quiet);
    // What is off stays readable.
    v.disabled_alpha = 0.8;
    v.faint_bg_color = c.hover;
    v.extreme_bg_color = c.field;
    v.text_edit_bg_color = Some(c.field);
    v.warn_fg_color = c.staged;
    v.error_fg_color = c.problem;
    v.window_fill = c.panel;
    v.window_stroke = Stroke::new(1.0, c.line);
    v.window_corner_radius = CornerRadius::same(10);
    v.menu_corner_radius = CornerRadius::same(8);
    v.panel_fill = c.panel;
    let shadow = Shadow {
        offset: [0, 4],
        blur: 18,
        spread: 0,
        color: Color32::from_black_alpha(if theme == Theme::Dark { 110 } else { 40 }),
    };
    v.popup_shadow = shadow;
    v.window_shadow = shadow;
    v.selection.bg_fill = c.accent.gamma_multiply(0.35);
    v.selection.stroke = Stroke::new(1.0, c.accent);
    let quiet = &mut v.widgets.noninteractive;
    (quiet.bg_fill, quiet.weak_bg_fill) = (c.panel, c.panel);
    quiet.bg_stroke = Stroke::new(1.0, c.line);
    quiet.fg_stroke = Stroke::new(1.0, c.text);
    quiet.corner_radius = radius;
    let rest = &mut v.widgets.inactive;
    // What has a ground of its own, like the circle of a choice or the rail of a slider, is seen on
    // every ground.
    (rest.bg_fill, rest.weak_bg_fill) = (c.line, c.field);
    rest.bg_stroke = Stroke::new(1.0, c.line);
    rest.fg_stroke = Stroke::new(1.0, c.text);
    rest.corner_radius = radius;
    for lit in [&mut v.widgets.hovered, &mut v.widgets.open] {
        (lit.bg_fill, lit.weak_bg_fill) = (c.hover, c.hover);
        lit.bg_stroke = Stroke::new(1.0, c.outline);
        lit.fg_stroke = Stroke::new(1.0, c.text);
        lit.corner_radius = radius;
        lit.expansion = 0.0;
    }
    let pressed = &mut v.widgets.active;
    (pressed.bg_fill, pressed.weak_bg_fill) = (c.selected, c.selected);
    pressed.bg_stroke = Stroke::new(1.5, c.accent);
    pressed.fg_stroke = Stroke::new(1.0, c.text);
    pressed.corner_radius = radius;
    pressed.expansion = 0.0;
    v
}

/// Gives the window its fonts and both looks.
pub fn install(ctx: &Context) {
    ctx.set_fonts(fonts());
    for theme in [Theme::Light, Theme::Dark] {
        ctx.style_mut_of(theme, |style| {
            style.visuals = visuals(theme);
            let proportional = |size| FontId::new(size, FontFamily::Proportional);
            style.text_styles = [
                (TextStyle::Small, proportional(SMALL)),
                (TextStyle::Body, proportional(BODY)),
                (TextStyle::Button, proportional(BODY)),
                (TextStyle::Monospace, proportional(BODY)),
                (TextStyle::Heading, FontId::new(TITLE, medium())),
            ]
            .into();
            style.spacing.item_spacing = vec2(8.0, 6.0);
            style.spacing.button_padding = vec2(12.0, 5.0);
            style.spacing.interact_size = vec2(32.0, 30.0);
            style.spacing.menu_margin = Margin::same(6);
            style.spacing.icon_width = 18.0;
            style.spacing.icon_width_inner = 10.0;
            style.interaction.selectable_labels = false;
            style.interaction.tooltip_delay = 0.6;
        });
    }
}

// -------------------------------------------------------------------------------------------------
// Widgets

/// The one button of a place that does what the place is for.
pub fn primary(ui: &mut Ui, text: &str, enabled: bool) -> Response {
    let c = colors(ui);
    ui.scope(|ui| {
        let look = ui.visuals_mut();
        let lighter = |by: f32| c.accent.lerp_to_gamma(c.text, by);
        for (widget, fill) in [
            (&mut look.widgets.inactive, c.accent),
            (&mut look.widgets.hovered, lighter(0.14)),
            (&mut look.widgets.active, lighter(0.26)),
        ] {
            (widget.bg_fill, widget.weak_bg_fill) = (fill, fill);
            widget.bg_stroke = Stroke::new(1.0, fill);
            widget.fg_stroke = Stroke::new(1.0, c.on_accent);
        }
        if enabled {
            return ui.add(egui::Button::new(strong(text, BODY)).min_size(vec2(0.0, 32.0)));
        }
        // Faded colours would not be readable: a button that is off has a text of its own.
        off(ui, strong(text, BODY).color(c.disabled), 32.0)
    })
    .inner
}

/// An ordinary button. One that is off stays readable.
pub fn button(ui: &mut Ui, text: &str, enabled: bool) -> Response {
    if enabled {
        ui.add(egui::Button::new(text))
    } else {
        let c = colors(ui);
        off(ui, RichText::new(text).color(c.disabled), 0.0)
    }
}

fn off(ui: &mut Ui, text: RichText, height: f32) -> Response {
    let c = colors(ui);
    let name = text.text().to_string();
    // The entries of a menu have no frame, also when they are off.
    let edge = if egui::containers::menu::is_in_menu(ui) {
        Stroke::NONE
    } else {
        Stroke::new(1.0, c.line)
    };
    let response = ui.add(
        egui::Button::new(text)
            .fill(c.panel)
            .stroke(edge)
            .min_size(vec2(0.0, height))
            .sense(Sense::hover()),
    );
    response.widget_info(|| WidgetInfo::labeled(Role::Button, false, name.as_str()));
    response
}

/// A button that is an icon. `name` is what a screen reader says and what the pointer is told.
pub fn icon_button(ui: &mut Ui, icon: Icon, name: &str, enabled: bool) -> Response {
    let c = colors(ui);
    let size = Vec2::splat(30.0);
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, response) = ui.allocate_exact_size(size, sense);
    response.widget_info(|| WidgetInfo::labeled(Role::Button, enabled, name));
    if ui.is_rect_visible(rect) {
        if enabled && (response.hovered() || response.has_focus()) {
            ui.painter().rect_filled(rect, 6.0, c.hover);
        }
        if response.has_focus() {
            ui.painter()
                .rect_stroke(rect, 6.0, Stroke::new(1.5, c.accent), StrokeKind::Inside);
        }
        let ink = if enabled {
            c.text
        } else {
            c.outline.gamma_multiply(0.55)
        };
        paint_icon(ui.painter(), icon, rect.shrink(7.0), ink);
    }
    response.on_hover_text(name)
}

/// The way back from a view that fills the window: an arrow and a text on the accent, at the start of
/// its bar, so that a user of the mouse sees it before the close button of the window.
pub fn back_button(ui: &mut Ui, text: &str) -> Response {
    let c = colors(ui);
    let galley = WidgetText::from(strong(text, BODY)).into_galley(ui, None, f32::INFINITY, TextStyle::Button);
    let arrow = 14.0;
    let size = vec2(12.0 + arrow + 8.0 + galley.size().x + 14.0, 32.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    response.widget_info(|| WidgetInfo::labeled(Role::Button, true, text));
    if ui.is_rect_visible(rect) {
        let lighter = |by: f32| c.accent.lerp_to_gamma(c.text, by);
        let fill = if response.is_pointer_button_down_on() {
            lighter(0.26)
        } else if response.hovered() {
            lighter(0.14)
        } else {
            c.accent
        };
        let painter = ui.painter();
        painter.rect_filled(rect, 6.0, fill);
        if response.has_focus() {
            painter.rect_stroke(rect, 6.0, Stroke::new(2.0, c.text), StrokeKind::Outside);
        }
        let icon = Rect::from_center_size(
            pos2(rect.left() + 12.0 + arrow / 2.0, rect.center().y),
            Vec2::splat(arrow),
        );
        paint_icon(painter, Icon::Back, icon, c.on_accent);
        let at = pos2(icon.right() + 8.0, rect.center().y - galley.size().y / 2.0);
        painter.galley(at, galley, c.on_accent);
    }
    response
}

/// A short word on a coloured ground: a state.
pub fn pill(ui: &mut Ui, text: &str, ink: Color32, ground: Color32) -> Response {
    let galley = WidgetText::from(strong(text, SMALL)).into_galley(ui, None, f32::INFINITY, TextStyle::Small);
    let (rect, response) = ui.allocate_exact_size(galley.size() + vec2(16.0, 6.0), Sense::hover());
    ui.painter().rect_filled(rect, rect.height() / 2.0, ground);
    ui.painter().galley(rect.min + vec2(8.0, 3.0), galley, ink);
    response.widget_info(|| WidgetInfo::labeled(Role::Label, true, text));
    response
}

/// Says of a photo or a row what it is and whether it is selected.
pub fn say_option(response: &Response, name: &str, selected: bool) {
    response.widget_info(|| WidgetInfo::labeled(Role::ListBoxOption, true, name));
    let node = |node: &mut egui::accesskit::Node| node.set_selected(selected);
    response.ctx.accesskit_node_builder(response.id, node);
}

/// A line of text that ends with "…" where there is no more room.
pub fn elided(ui: &mut Ui, text: impl Into<WidgetText>) -> Response {
    ui.add(egui::Label::new(text).truncate())
}

/// A thin line across.
pub fn rule(ui: &mut Ui) {
    let c = colors(ui);
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
    ui.painter().rect_filled(rect, 0.0, c.line);
}

/// The box of a tick: empty, ticked, or with something ticked below it.
pub fn paint_tick(painter: &Painter, rect: Rect, ticked: bool, partly: bool, enabled: bool, c: &Colors) {
    let edge = if enabled { c.outline } else { c.line };
    if ticked && enabled {
        painter.rect_filled(rect, 4.0, c.accent);
        paint_icon(painter, Icon::Check, rect.shrink(3.0), c.on_accent);
        return;
    }
    let ground = if enabled { c.field } else { c.panel };
    painter.rect(rect, 4.0, ground, Stroke::new(1.5, edge), StrokeKind::Inside);
    if ticked {
        paint_icon(painter, Icon::Check, rect.shrink(3.0), c.disabled);
    } else if partly {
        let dash = Rect::from_center_size(rect.center(), vec2(rect.width() * 0.5, 2.5));
        painter.rect_filled(dash, 1.0, c.accent);
    }
}

// -------------------------------------------------------------------------------------------------
// Icons

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    Folder,
    /// A folder in front of another: several folders.
    Folders,
    /// An arrow to the left: back.
    Back,
    Left,
    Right,
    Up,
    Down,
    /// An arrow down: Up is one up.
    ArrowDown,
    Search,
    Close,
    Check,
    More,
    Pencil,
    Alert,
    Lock,
    Attached,
    Sliders,
}

/// Draws an icon into a square, in lines of one weight.
pub fn paint_icon(painter: &Painter, icon: Icon, rect: Rect, ink: Color32) {
    let at = |x: f32, y: f32| pos2(rect.left() + rect.width() * x, rect.top() + rect.height() * y);
    let weight = (rect.width() / 10.0).clamp(1.3, 2.2);
    let stroke = Stroke::new(weight, ink);
    let line = |points: &[(f32, f32)]| {
        let points: Vec<Pos2> = points.iter().map(|(x, y)| at(*x, *y)).collect();
        painter.add(egui::Shape::line(points, stroke));
    };
    let dot = |x: f32, y: f32, r: f32| {
        painter.circle_filled(at(x, y), rect.width() * r, ink);
    };
    match icon {
        Icon::Folder => {
            let outline = [
                (0.02, 0.2),
                (0.36, 0.2),
                (0.48, 0.34),
                (0.98, 0.34),
                (0.98, 0.86),
                (0.02, 0.86),
            ];
            let points: Vec<Pos2> = outline.iter().map(|(x, y)| at(*x, *y)).collect();
            painter.add(egui::Shape::closed_line(points, stroke));
        }
        Icon::Folders => {
            let front = [
                (0.02, 0.34),
                (0.3, 0.34),
                (0.4, 0.46),
                (0.8, 0.46),
                (0.8, 0.94),
                (0.02, 0.94),
            ];
            let points: Vec<Pos2> = front.iter().map(|(x, y)| at(*x, *y)).collect();
            painter.add(egui::Shape::closed_line(points, stroke));
            line(&[
                (0.2, 0.34),
                (0.2, 0.1),
                (0.48, 0.1),
                (0.58, 0.22),
                (0.98, 0.22),
                (0.98, 0.72),
                (0.8, 0.72),
            ]);
        }
        Icon::Back => {
            line(&[(0.94, 0.5), (0.08, 0.5)]);
            line(&[(0.44, 0.14), (0.08, 0.5), (0.44, 0.86)]);
        }
        Icon::Left => line(&[(0.64, 0.14), (0.3, 0.5), (0.64, 0.86)]),
        Icon::Right => line(&[(0.36, 0.14), (0.7, 0.5), (0.36, 0.86)]),
        Icon::Up => {
            line(&[(0.5, 0.94), (0.5, 0.1)]);
            line(&[(0.18, 0.42), (0.5, 0.1), (0.82, 0.42)]);
        }
        Icon::Down => line(&[(0.14, 0.34), (0.5, 0.7), (0.86, 0.34)]),
        Icon::ArrowDown => {
            line(&[(0.5, 0.06), (0.5, 0.9)]);
            line(&[(0.18, 0.58), (0.5, 0.9), (0.82, 0.58)]);
        }
        Icon::Search => {
            painter.circle_stroke(at(0.42, 0.42), rect.width() * 0.34, stroke);
            line(&[(0.67, 0.67), (0.96, 0.96)]);
        }
        Icon::Close => {
            line(&[(0.16, 0.16), (0.84, 0.84)]);
            line(&[(0.84, 0.16), (0.16, 0.84)]);
        }
        Icon::Check => line(&[(0.06, 0.52), (0.38, 0.84), (0.96, 0.18)]),
        Icon::More => {
            for y in [0.14, 0.5, 0.86] {
                dot(0.5, y, 0.1);
            }
        }
        Icon::Pencil => {
            let outline = [(0.08, 0.92), (0.14, 0.66), (0.72, 0.08), (0.92, 0.28), (0.34, 0.86)];
            let points: Vec<Pos2> = outline.iter().map(|(x, y)| at(*x, *y)).collect();
            painter.add(egui::Shape::closed_line(points, stroke));
        }
        Icon::Alert => {
            line(&[(0.5, 0.06), (0.5, 0.62)]);
            dot(0.5, 0.88, 0.1);
        }
        Icon::Lock => {
            let body = Rect::from_min_max(at(0.14, 0.44), at(0.86, 0.96));
            painter.rect_filled(body, 2.0, ink);
            line(&[(0.28, 0.44), (0.28, 0.22), (0.5, 0.06), (0.72, 0.22), (0.72, 0.44)]);
        }
        Icon::Attached => {
            let back = Rect::from_min_max(at(0.06, 0.06), at(0.7, 0.7));
            painter.rect_stroke(back, 2.0, stroke, StrokeKind::Inside);
            painter.rect_filled(Rect::from_min_max(at(0.4, 0.4), at(0.96, 0.96)), 2.0, ink);
        }
        Icon::Sliders => {
            for (y, x) in [(0.2, 0.66), (0.5, 0.3), (0.8, 0.58)] {
                line(&[(0.02, y), (0.98, y)]);
                dot(x, y, 0.13);
            }
        }
    }
}

/// The icon of the window: a label with a hole, on the accent.
pub fn app_icon() -> IconData {
    const SIDE: usize = 64;
    let mut rgba = Vec::with_capacity(SIDE * SIDE * 4);
    let inside = |x: f32, y: f32| {
        // A rounded square.
        let (dx, dy) = ((x - 32.0).abs() - 20.0, (y - 32.0).abs() - 20.0);
        dx.max(0.0).hypot(dy.max(0.0)) <= 12.0
    };
    let label = |x: f32, y: f32| {
        // A square on its corner, longer at one side, with a hole.
        let (u, v) = ((x - y) / 1.414, (x + y - 64.0) / 1.414);
        u.abs() <= 13.0 && (-19.0..=19.0).contains(&v) && v >= -19.0 + (u.abs() - 5.0).max(0.0) && {
            (u).hypot(v + 11.0) > 3.4
        }
    };
    // Four samples per pixel are smooth enough.
    let share = |x: usize, y: usize, shape: &dyn Fn(f32, f32) -> bool| -> f32 {
        let steps = [0.125, 0.375, 0.625, 0.875];
        let hits = steps
            .iter()
            .flat_map(|dx| steps.iter().map(move |dy| (x as f32 + dx, y as f32 + dy)))
            .filter(|(x, y)| shape(*x, *y))
            .count();
        hits as f32 / 16.0
    };
    for y in 0..SIDE {
        for x in 0..SIDE {
            let ground = share(x, y, &inside);
            let white = share(x, y, &label);
            let ink = LIGHT.accent.lerp_to_gamma(Color32::WHITE, white);
            rgba.extend([ink.r(), ink.g(), ink.b(), (ground * 255.0).round() as u8]);
        }
    }
    IconData {
        rgba,
        width: SIDE as u32,
        height: SIDE as u32,
    }
}

/// Text in the middle of a rectangle.
pub fn centered(ui: &Ui, rect: Rect, text: impl Into<String>, size: f32, ink: Color32) {
    let font = FontId::new(size, FontFamily::Proportional);
    let job = egui::text::LayoutJob {
        halign: Align::Center,
        ..egui::text::LayoutJob::simple(text.into(), font, ink, rect.width())
    };
    let galley = ui.painter().layout_job(job);
    let top = rect.center().y - galley.size().y / 2.0;
    ui.painter().galley(pos2(rect.center().x, top), galley, ink);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The contrast of two colours (WCAG 2): 1 to 21.
    fn contrast(a: Color32, b: Color32) -> f32 {
        let light = |c: Color32| {
            let linear = |v: u8| {
                let v = f32::from(v) / 255.0;
                if v <= 0.040_45 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * linear(c.r()) + 0.7152 * linear(c.g()) + 0.0722 * linear(c.b())
        };
        let (a, b) = (light(a), light(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn every_text_is_readable_on_what_is_behind_it() {
        assert!((contrast(Color32::BLACK, Color32::WHITE) - 21.0).abs() < 0.1);
        for (theme, c) in [("light", &LIGHT), ("dark", &DARK)] {
            let grounds = [c.canvas, c.panel, c.field, c.hover, c.selected];
            for (place, ground) in grounds.into_iter().enumerate() {
                for (what, ink) in [("text", c.text), ("quiet", c.quiet)] {
                    let found = contrast(ink, ground);
                    assert!(found >= 4.5, "{theme}: {what} on ground {place}: {found:.2}");
                }
            }
            let pairs = [
                ("disabled on the panel", c.disabled, c.panel, 4.5),
                ("disabled in a field", c.disabled, c.field, 4.5),
                ("disabled on the canvas", c.disabled, c.canvas, 4.0),
                ("the accent on the panel", c.accent, c.panel, 4.5),
                ("the accent on the canvas", c.accent, c.canvas, 4.5),
                ("the accent on a selected row", c.accent, c.selected, 4.0),
                ("text on the accent", c.on_accent, c.accent, 4.5),
                ("staged", c.staged, c.staged_ground, 4.5),
                ("staged on the panel", c.staged, c.panel, 4.5),
                ("written", c.written, c.written_ground, 4.5),
                ("written on the panel", c.written, c.panel, 4.5),
                ("a problem", c.problem, c.problem_ground, 4.5),
                ("a problem on the panel", c.problem, c.panel, 4.5),
                // The edge of a tick box is seen, and the ring of a selected photo.
                ("the outline on the panel", c.outline, c.panel, 3.0),
                ("the outline in a field", c.outline, c.field, 3.0),
                ("the accent beside the canvas", c.accent, c.canvas, 3.0),
            ];
            for (what, ink, ground, least) in pairs {
                let found = contrast(ink, ground);
                assert!(found >= least, "{theme}: {what}: {found:.2}");
            }
            // The cells of Inspect and Compare: selected, changed, staged, found, or none of these.
            let cells = [c.panel, c.selected, c.line, c.staged_ground, c.found];
            for (place, ground) in cells.into_iter().enumerate() {
                for (what, ink) in [("text", c.text), ("staged", c.staged), ("differing", c.problem)] {
                    let found = contrast(ink, ground);
                    assert!(found >= 4.5, "{theme}: {what} in cell {place}: {found:.2}");
                }
            }
            // The lit shades of the primary button carry its text too.
            for by in [0.14, 0.26] {
                let found = contrast(c.on_accent, c.accent.lerp_to_gamma(c.text, by));
                assert!(found >= 4.5, "{theme}: a lit primary button: {found:.2}");
            }
        }
    }

    #[test]
    fn the_icon_of_the_window_is_a_square_of_its_size() {
        let icon = app_icon();
        assert_eq!(icon.rgba.len(), (icon.width * icon.height * 4) as usize);
        // Corners are clear, the ground is the accent, and the label is white.
        let pixel = |x: usize, y: usize| {
            let at = (y * 64 + x) * 4;
            [icon.rgba[at], icon.rgba[at + 1], icon.rgba[at + 2], icon.rgba[at + 3]]
        };
        assert_eq!(pixel(0, 0)[3], 0);
        assert_eq!(
            pixel(32, 4),
            [LIGHT.accent.r(), LIGHT.accent.g(), LIGHT.accent.b(), 255]
        );
        assert_eq!(pixel(36, 36), [255, 255, 255, 255]);
    }
}
