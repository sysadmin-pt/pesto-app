//! Pesto design system, "Basil & Ink".
//!
//! One place for colour, type, spacing and the few signature widgets every surface shares.
//! Surfaces never invent colours: they pick a token from here.
//!
//! Depth comes from lightness steps, not borders: CANVAS < PANEL < SURFACE < RAISED < FLOAT.
//! Hairlines (LINE) are 1 px and nearly invisible; STROKE is for focus and emphasis only.
//! Colour carries meaning: BASIL means "this is yours / selected / go", the four status
//! colours mean state, and nothing else is saturated.
use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Response, RichText,
    Sense, Stroke, TextStyle, Ui, Vec2,
};

// ---- Surfaces (dark, forest-tinted ink) -------------------------------------------------
pub const CANVAS: Color32 = Color32::from_rgb(8, 13, 11);
pub const PANEL: Color32 = Color32::from_rgb(12, 19, 16);
pub const SURFACE: Color32 = Color32::from_rgb(17, 26, 22);
pub const RAISED: Color32 = Color32::from_rgb(24, 37, 31);
pub const FLOAT: Color32 = Color32::from_rgb(29, 44, 37);
pub const LINE: Color32 = Color32::from_rgb(28, 42, 35);
pub const STROKE: Color32 = Color32::from_rgb(52, 78, 66);

// ---- Text -------------------------------------------------------------------------------
pub const INK: Color32 = Color32::from_rgb(233, 241, 235);
pub const INK_DIM: Color32 = Color32::from_rgb(169, 187, 176);
pub const INK_FAINT: Color32 = Color32::from_rgb(111, 134, 122);

// ---- Brand and state --------------------------------------------------------------------
/// Luminous basil: selection, focus, primary action, the "live" pulse.
pub const BASIL: Color32 = Color32::from_rgb(110, 240, 160);
pub const OK: Color32 = Color32::from_rgb(74, 222, 128);
/// Pine-nut amber: pending, degraded, attention.
pub const WARN: Color32 = Color32::from_rgb(245, 196, 106);
/// Coral: failed, destructive.
pub const DANGER: Color32 = Color32::from_rgb(255, 107, 107);
/// Aqua: informational, read-only, metrics.
pub const INFO: Color32 = Color32::from_rgb(94, 214, 230);
/// Violet: Helm, CRDs and extensions, things that are not core Kubernetes.
pub const VIOLET: Color32 = Color32::from_rgb(177, 156, 255);

// ---- Legacy names (kept so unmigrated surfaces compile; migrate then delete) ------------
pub const BG: Color32 = CANVAS;
pub const MUTED: Color32 = INK_DIM;
pub const ACCENT: Color32 = BASIL;
pub const GREEN: Color32 = OK;
pub const AMBER: Color32 = WARN;
pub const BUTTON: Color32 = RAISED;
pub const BUTTON_HOVER: Color32 = FLOAT;
pub const BUTTON_ACTIVE: Color32 = Color32::from_rgb(38, 62, 50);

// ---- Metrics ----------------------------------------------------------------------------
pub const RADIUS: u8 = 8;
pub const RADIUS_SM: u8 = 6;
/// Row height for dense lists.
pub const ROW_H: f32 = 34.;

/// Semibold family for headings and emphasis. Use `RichText::new(..).font(display(15.))`.
pub fn display(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("Display".into()))
}

/// Installs fonts, text styles, spacing and visuals. Call once from `App::new`.
pub fn install(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    for (name, bytes) in [
        (
            "Geist",
            &include_bytes!("../assets/fonts/Geist-Regular.ttf")[..],
        ),
        (
            "Geist-Semibold",
            &include_bytes!("../assets/fonts/Geist-SemiBold.ttf")[..],
        ),
        (
            "Geist-Mono",
            &include_bytes!("../assets/fonts/GeistMono-Regular.ttf")[..],
        ),
    ] {
        fonts.font_data.insert(
            name.into(),
            std::sync::Arc::new(FontData::from_static(bytes)),
        );
    }
    // Geist first, egui's bundled faces behind it for symbols and emoji coverage.
    fonts
        .families
        .entry(FontFamily::Proportional)
        .or_default()
        .insert(0, "Geist".into());
    fonts
        .families
        .entry(FontFamily::Monospace)
        .or_default()
        .insert(0, "Geist-Mono".into());
    let mut display_stack = vec!["Geist-Semibold".to_owned()];
    display_stack.extend(fonts.families[&FontFamily::Proportional].iter().cloned());
    fonts
        .families
        .insert(FontFamily::Name("Display".into()), display_stack);
    ctx.set_fonts(fonts);

    ctx.style_mut(|s| {
        s.text_styles = [
            (TextStyle::Heading, display(22.)),
            (TextStyle::Body, FontId::proportional(13.5)),
            (TextStyle::Button, FontId::proportional(13.)),
            (TextStyle::Small, FontId::proportional(11.5)),
            (TextStyle::Monospace, FontId::monospace(12.5)),
        ]
        .into();
        s.spacing.item_spacing = Vec2::new(8., 6.);
        s.spacing.button_padding = Vec2::new(11., 5.);
        s.spacing.interact_size.y = 28.;
        s.spacing.menu_margin = egui::Margin::same(6);
        s.spacing.window_margin = egui::Margin::same(14);
        s.spacing.scroll = egui::style::ScrollStyle::floating();
        s.interaction.tooltip_delay = 0.35;
    });

    let mut v = egui::Visuals::dark();
    v.panel_fill = PANEL;
    v.window_fill = FLOAT;
    v.extreme_bg_color = CANVAS;
    v.faint_bg_color = SURFACE;
    v.code_bg_color = CANVAS;
    v.hyperlink_color = BASIL;
    v.warn_fg_color = WARN;
    v.error_fg_color = DANGER;
    v.selection.bg_fill = BASIL.gamma_multiply(0.22);
    v.selection.stroke = Stroke::new(1.0_f32, BASIL);
    v.window_corner_radius = CornerRadius::same(12);
    v.menu_corner_radius = CornerRadius::same(10);
    v.window_stroke = Stroke::new(1.0_f32, STROKE.gamma_multiply(0.6));
    v.window_shadow = egui::Shadow {
        offset: [0, 18],
        blur: 48,
        spread: 0,
        color: Color32::from_black_alpha(170),
    };
    v.popup_shadow = v.window_shadow;
    v.indent_has_left_vline = false;
    let r = CornerRadius::same(RADIUS_SM);
    let w = &mut v.widgets;
    w.noninteractive.bg_fill = SURFACE;
    w.noninteractive.weak_bg_fill = SURFACE;
    w.noninteractive.bg_stroke = Stroke::new(1.0_f32, LINE);
    w.noninteractive.fg_stroke = Stroke::new(1.0_f32, INK);
    w.noninteractive.corner_radius = r;
    // Controls rest flat and quiet; the lift happens on hover, the glow on press.
    for (state, fill, stroke) in [
        (&mut w.inactive, RAISED, Stroke::NONE),
        (&mut w.hovered, FLOAT, Stroke::new(1.0_f32, STROKE)),
        (
            &mut w.active,
            BUTTON_ACTIVE,
            Stroke::new(1.0_f32, BASIL.gamma_multiply(0.8)),
        ),
        (&mut w.open, FLOAT, Stroke::new(1.0_f32, STROKE)),
    ] {
        state.bg_fill = fill;
        state.weak_bg_fill = fill;
        state.bg_stroke = stroke;
        state.fg_stroke = Stroke::new(1.0_f32, INK);
        state.corner_radius = r;
        state.expansion = 0.;
    }
    ctx.set_visuals(v);
}

// ---- Signature widgets ------------------------------------------------------------------

/// Status colour for a resource: healthy, failing, or in between.
pub fn status_color(healthy: bool, failing: bool, unknown: bool) -> Color32 {
    if unknown {
        INK_FAINT
    } else if healthy {
        OK
    } else if failing {
        DANGER
    } else {
        WARN
    }
}

/// A stable, soft colour for a namespace (or any name), so it is recognisable at a glance.
pub fn hue_for(name: &str) -> Color32 {
    let mut h: u32 = 2166136261;
    for b in name.bytes() {
        h = (h ^ b as u32).wrapping_mul(16777619);
    }
    let hue = (h % 360) as f32 / 360.;
    egui::ecolor::Hsva::new(hue, 0.42, 0.95, 1.).into()
}

/// Rounded tinted label: `● Running`. Fill is the colour at low alpha, text is the colour.
pub fn pill(ui: &mut Ui, text: &str, color: Color32) -> Response {
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), FontId::proportional(11.5), color);
    let (dot, pad) = (6., Vec2::new(9., 3.));
    let size = Vec2::new(dot + 6. + galley.size().x, galley.size().y) + pad * 2.;
    let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(255), color.gamma_multiply(0.14));
    p.circle_filled(
        egui::pos2(rect.left() + pad.x + dot / 2., rect.center().y),
        dot / 2.,
        color,
    );
    p.galley(
        egui::pos2(rect.left() + pad.x + dot + 6., rect.top() + pad.y),
        galley,
        color,
    );
    response
}

/// Small neutral tag: namespace, label, count.
pub fn chip(ui: &mut Ui, text: &str, color: Color32) -> Response {
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), FontId::proportional(11.5), color);
    let pad = Vec2::new(8., 2.);
    let (rect, response) = ui.allocate_exact_size(galley.size() + pad * 2., Sense::hover());
    ui.painter()
        .rect_filled(rect, CornerRadius::same(5), color.gamma_multiply(0.12));
    ui.painter().galley(rect.min + pad, galley, color);
    response
}

/// Keyboard hint cap: `⌘K`.
pub fn kbd(ui: &mut Ui, text: &str) {
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), FontId::monospace(11.), INK_DIM);
    let pad = Vec2::new(6., 2.);
    let (rect, _) = ui.allocate_exact_size(galley.size() + pad * 2., Sense::hover());
    ui.painter().rect(
        rect,
        CornerRadius::same(4),
        RAISED,
        Stroke::new(1.0_f32, LINE),
        egui::StrokeKind::Inside,
    );
    ui.painter().galley(rect.min + pad, galley, INK_DIM);
}

/// Section label: small, dim, widely spaced capitals.
pub fn eyebrow(ui: &mut Ui, text: &str) {
    ui.label(
        RichText::new(text.to_uppercase())
            .size(10.5)
            .color(INK_FAINT)
            .extra_letter_spacing(1.2),
    );
}

/// Large page title with an optional dim subtitle.
pub fn page_title(ui: &mut Ui, title: &str, subtitle: &str) {
    ui.label(RichText::new(title).font(display(24.)).color(INK));
    if !subtitle.is_empty() {
        ui.label(RichText::new(subtitle).color(INK_DIM));
    }
}

/// Surface card frame: SURFACE fill, hairline, generous padding.
pub fn card() -> egui::Frame {
    egui::Frame::NONE
        .fill(SURFACE)
        .stroke(Stroke::new(1.0_f32, LINE))
        .corner_radius(CornerRadius::same(RADIUS))
        .inner_margin(egui::Margin::same(14))
}

/// Primary button: basil fill, ink-dark text. One per view.
pub fn primary_button(ui: &mut Ui, text: &str) -> Response {
    ui.add(
        egui::Button::new(RichText::new(text).color(CANVAS).font(display(13.)))
            .fill(BASIL)
            .stroke(Stroke::NONE),
    )
}

/// Ghost button: no fill until hovered. For toolbars and row actions.
pub fn ghost_button(ui: &mut Ui, text: impl Into<egui::WidgetText>) -> Response {
    ui.add(
        egui::Button::new(text)
            .fill(Color32::TRANSPARENT)
            .stroke(Stroke::NONE),
    )
}
