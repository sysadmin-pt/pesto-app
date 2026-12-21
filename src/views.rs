//! Workspace chrome and list pages: title bar, navigation, catalog, cloud, tables.
use super::*;
use eframe::egui::{FontId, RichText};

/// Three-line list icon, drawn rather than using a font glyph that may be missing.
fn history_icon(ui: &mut egui::Ui) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(20.), egui::Sense::click());
    let color = if response.hovered() { ACCENT } else { MUTED };
    let painter = ui.painter();
    if response.hovered() {
        painter.rect_filled(rect, 3., BUTTON);
    }
    for i in 0..3 {
        let y = rect.center().y + (i as f32 - 1.) * 4.5;
        painter.line_segment(
            [
                egui::Pos2::new(rect.left() + 4., y),
                egui::Pos2::new(rect.right() - 4., y),
            ],
            egui::Stroke::new(1.2_f32, color),
        );
    }
    response
}
/// Square icon button drawn with the painter, because glyphs such as arrows and clipboards
/// are missing from the bundled font. `label` is the tooltip and the accessible name.
fn icon_button(
    ui: &mut egui::Ui,
    label: &str,
    draw: impl FnOnce(&egui::Painter, egui::Rect, Color32),
) -> egui::Response {
    icon(ui, label, false, draw)
}
fn icon(
    ui: &mut egui::Ui,
    label: &str,
    framed: bool,
    draw: impl FnOnce(&egui::Painter, egui::Rect, Color32),
) -> egui::Response {
    let size = if framed {
        ui.spacing().interact_size.y
    } else {
        24.
    };
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(size), egui::Sense::click());
    let color = if response.hovered() { ACCENT } else { MUTED };
    if framed {
        let fill = if response.hovered() {
            BUTTON_HOVER
        } else {
            BUTTON
        };
        ui.painter().rect_filled(rect, 4., fill);
    } else if response.hovered() {
        ui.painter().rect_filled(rect, 4., BUTTON);
    }
    draw(ui.painter(), rect.shrink(6.), color);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, label));
    response
        .on_hover_text(label)
        .on_hover_cursor(egui::CursorIcon::PointingHand)
}
/// Two overlapping sheets.
fn paint_copy(painter: &egui::Painter, rect: egui::Rect, color: Color32) {
    let stroke = egui::Stroke::new(1.3_f32, color);
    let side = rect.width() * 0.72;
    let back = egui::Rect::from_min_size(rect.min, Vec2::splat(side));
    let front = egui::Rect::from_min_size(rect.max - Vec2::splat(side), Vec2::splat(side));
    painter.rect_stroke(back, 1.5, stroke, egui::StrokeKind::Inside);
    painter.rect_filled(front, 1.5, PANEL);
    painter.rect_stroke(front, 1.5, stroke, egui::StrokeKind::Inside);
}
/// Ghost button labelled "AWS" in plain text, like the other card icons but wider. Plain text
/// only: the AWS logo and its smile are Amazon trademarks and are not reproduced.
fn aws_button(ui: &mut egui::Ui, label: &str) -> egui::Response {
    let height = ui.spacing().interact_size.y;
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(height * 1.5, height), egui::Sense::click());
    let painter = ui.painter();
    if response.hovered() {
        painter.rect_filled(rect, 6., FLOAT);
    }
    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        "AWS",
        egui::FontId::proportional(12.),
        INK,
    );
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, label));
    response
        .on_hover_text(label)
        .on_hover_cursor(egui::CursorIcon::PointingHand)
}
/// A small bin: lid, handle and a tapering body.
fn paint_bin(painter: &egui::Painter, rect: egui::Rect, color: Color32) {
    let stroke = egui::Stroke::new(1.3_f32, color);
    let (l, r, t, b) = (rect.left(), rect.right(), rect.top(), rect.bottom());
    let lid = t + 2.;
    let x = rect.center().x;
    painter.line_segment(
        [egui::Pos2::new(l - 1., lid), egui::Pos2::new(r + 1., lid)],
        stroke,
    );
    painter.line_segment(
        [egui::Pos2::new(x - 2., lid), egui::Pos2::new(x - 2., t)],
        stroke,
    );
    painter.line_segment(
        [egui::Pos2::new(x + 2., lid), egui::Pos2::new(x + 2., t)],
        stroke,
    );
    painter.line_segment(
        [egui::Pos2::new(x - 2., t), egui::Pos2::new(x + 2., t)],
        stroke,
    );
    painter.add(egui::Shape::line(
        vec![
            egui::Pos2::new(l + 1., lid),
            egui::Pos2::new(l + 2., b),
            egui::Pos2::new(r - 2., b),
            egui::Pos2::new(r - 1., lid),
        ],
        stroke,
    ));
}
/// A pencil drawn diagonally, tip at the bottom left.
fn paint_pencil(painter: &egui::Painter, rect: egui::Rect, color: Color32) {
    let stroke = egui::Stroke::new(1.4_f32, color);
    let tip = rect.left_bottom();
    let end = rect.right_top();
    let along = (end - tip).normalized();
    let across = egui::vec2(-along.y, along.x) * 1.8;
    let neck = tip + along * 3.5;
    let body = [neck + across, end + across, end - across, neck - across];
    painter.add(egui::Shape::closed_line(body.to_vec(), stroke));
    painter.add(egui::Shape::closed_line(
        vec![tip, neck + across, neck - across],
        stroke,
    ));
}
/// A vertical arrow: down for newest first, up for oldest first.
fn paint_order(painter: &egui::Painter, rect: egui::Rect, color: Color32, newest_first: bool) {
    let stroke = egui::Stroke::new(1.5_f32, color);
    let (x, top, bottom) = (rect.center().x, rect.top(), rect.bottom());
    let (tip, tail) = if newest_first {
        (bottom, top)
    } else {
        (top, bottom)
    };
    let back = if newest_first { -4. } else { 4. };
    painter.line_segment([egui::Pos2::new(x, tail), egui::Pos2::new(x, tip)], stroke);
    for dx in [-4., 4.] {
        painter.line_segment(
            [egui::Pos2::new(x + dx, tip + back), egui::Pos2::new(x, tip)],
            stroke,
        );
    }
}
fn age_text(started: std::time::Instant) -> String {
    let seconds = started.elapsed().as_secs();
    if seconds < 60 {
        format!("{seconds}s ago")
    } else if seconds < 3600 {
        format!("{}m ago", seconds / 60)
    } else {
        format!("{}h ago", seconds / 3600)
    }
}

// ---- Shell widgets: context bar chips, menus, rail items -------------------------------

/// Context-bar chip: a leading mark, a truncated label and a chevron. Quiet SURFACE fill,
/// lifting on hover; `open` keeps it lifted while its menu is showing.
fn bar_chip(
    ui: &mut egui::Ui,
    max_text: f32,
    text: &str,
    open: bool,
    lead: impl FnOnce(&egui::Painter, egui::Rect),
) -> egui::Response {
    let font = display(13.);
    let job = egui::text::LayoutJob {
        wrap: egui::text::TextWrapping {
            max_width: max_text,
            max_rows: 1,
            break_anywhere: true,
            overflow_character: Some('…'),
        },
        ..egui::text::LayoutJob::simple_singleline(text.to_owned(), font, INK)
    };
    let galley = ui.fonts(|f| f.layout_job(job));
    let size = egui::vec2(10. + 14. + 8. + galley.size().x + 8. + 10. + 8., 32.);
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    let hovered = response.hovered();
    let fill = if open {
        FLOAT
    } else if hovered {
        RAISED
    } else {
        SURFACE
    };
    let painter = ui.painter();
    painter.rect_filled(rect, 8., fill);
    if open {
        painter.rect_stroke(
            rect,
            8.,
            egui::Stroke::new(1.0_f32, STROKE),
            egui::StrokeKind::Inside,
        );
    }
    let lead_rect = egui::Rect::from_center_size(
        egui::pos2(rect.left() + 17., rect.center().y),
        egui::vec2(14., 14.),
    );
    lead(painter, lead_rect);
    painter.galley(
        egui::pos2(rect.left() + 32., rect.center().y - galley.size().y / 2.),
        galley,
        INK,
    );
    let chevron = egui::Rect::from_center_size(
        egui::pos2(rect.right() - 13., rect.center().y + 0.5),
        egui::vec2(11., 11.),
    );
    icons::paint(
        painter,
        chevron,
        icons::Icon::ChevronDown,
        if hovered || open { INK_DIM } else { INK_FAINT },
    );
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Ghost square icon button for the context bar.
fn bar_icon_button(ui: &mut egui::Ui, icon: icons::Icon, label: &str) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(32., 32.), egui::Sense::click());
    if response.hovered() {
        ui.painter().rect_filled(rect, 8., RAISED);
    }
    let color = if response.hovered() { INK } else { INK_DIM };
    icons::paint(ui.painter(), rect.shrink(8.), icon, color);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, label));
    response
        .on_hover_text(label)
        .on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Small ghost icon button for toasts and dense rows.
fn small_icon_button(ui: &mut egui::Ui, icon: icons::Icon, label: &str) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(22., 22.), egui::Sense::click());
    if response.hovered() {
        ui.painter().rect_filled(rect, 6., RAISED);
    }
    let color = if response.hovered() { INK } else { INK_FAINT };
    icons::paint(ui.painter(), rect.shrink(6.), icon, color);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, label));
    response
        .on_hover_text(label)
        .on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Search-field look-alike that opens the command palette.
fn palette_trigger(ui: &mut egui::Ui, width: f32) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, 32.), egui::Sense::click());
    let hovered = response.hovered();
    let painter = ui.painter();
    painter.rect(
        rect,
        8.,
        if hovered { SURFACE } else { CANVAS },
        egui::Stroke::new(1.0_f32, if hovered { STROKE } else { LINE }),
        egui::StrokeKind::Inside,
    );
    let icon = egui::Rect::from_center_size(
        egui::pos2(rect.left() + 18., rect.center().y),
        egui::vec2(15., 15.),
    );
    icons::paint(
        painter,
        icon,
        icons::Icon::Search,
        if hovered { INK_DIM } else { INK_FAINT },
    );
    let key = format!("{}K", palette::cmd());
    let key_galley = painter.layout_no_wrap(key, egui::FontId::monospace(11.), INK_DIM);
    let key_rect = egui::Rect::from_min_size(
        egui::pos2(
            rect.right() - 8. - key_galley.size().x - 12.,
            rect.center().y - 10.,
        ),
        egui::vec2(key_galley.size().x + 12., 20.),
    );
    painter.rect(
        key_rect,
        5.,
        RAISED,
        egui::Stroke::new(1.0_f32, LINE),
        egui::StrokeKind::Inside,
    );
    painter.galley(
        key_rect.center() - key_galley.size() / 2.,
        key_galley,
        INK_DIM,
    );
    let space = key_rect.left() - icon.right() - 16.;
    let text = if space > 150. {
        "Search or jump to…"
    } else {
        "Jump to…"
    };
    if space > 50. {
        painter.text(
            egui::pos2(icon.right() + 9., rect.center().y),
            egui::Align2::LEFT_CENTER,
            text,
            egui::FontId::proportional(12.5),
            INK_FAINT,
        );
    }
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "Command palette")
    });
    response
        .on_hover_text("Command palette: pages, resources, namespaces, clusters, actions")
        .on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Popup menu row: optional icon, label, and a check when it is the current choice.
fn menu_row(
    ui: &mut egui::Ui,
    icon: Option<(icons::Icon, Color32)>,
    text: &str,
    current: bool,
) -> egui::Response {
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 30.), egui::Sense::click());
    let painter = ui.painter();
    if current {
        painter.rect_filled(rect, 6., BASIL.gamma_multiply(0.09));
    } else if response.hovered() {
        painter.rect_filled(rect, 6., RAISED);
    }
    let mut x = rect.left() + 10.;
    if let Some((icon, color)) = icon {
        icons::paint(
            painter,
            egui::Rect::from_center_size(egui::pos2(x + 7., rect.center().y), egui::vec2(14., 14.)),
            icon,
            color,
        );
        x += 24.;
    }
    let right = rect.right() - if current { 30. } else { 10. };
    let job = egui::text::LayoutJob {
        wrap: egui::text::TextWrapping {
            max_width: (right - x).max(20.),
            max_rows: 1,
            break_anywhere: true,
            overflow_character: Some('…'),
        },
        ..egui::text::LayoutJob::simple_singleline(
            text.to_owned(),
            egui::FontId::proportional(13.),
            if current { INK } else { INK_DIM },
        )
    };
    let galley = ui.fonts(|f| f.layout_job(job));
    let truncated = galley.size().x >= right - x - 1.;
    ui.painter().galley(
        egui::pos2(x, rect.center().y - galley.size().y / 2.),
        galley,
        INK,
    );
    if current {
        icons::paint(
            ui.painter(),
            egui::Rect::from_center_size(
                egui::pos2(rect.right() - 16., rect.center().y),
                egui::vec2(14., 14.),
            ),
            icons::Icon::Check,
            BASIL,
        );
    }
    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    if truncated {
        response.on_hover_text(text)
    } else {
        response
    }
}

fn menu_divider(ui: &mut egui::Ui) {
    ui.add_space(3.);
    let (rect, _) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 1.), egui::Sense::hover());
    ui.painter().rect_filled(rect, 0., LINE);
    ui.add_space(3.);
}

/// One navigation entry. The icon centre stays put between rail and labelled modes, so
/// expanding only reveals labels. Active: basil edge on the panel side and a soft glow.
fn rail_item(
    ui: &mut egui::Ui,
    edge: f32,
    icon: icons::Icon,
    label: &str,
    hint: Option<String>,
    active: bool,
    labels: bool,
) -> egui::Response {
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 32.), egui::Sense::click());
    let hovered = response.hovered();
    let t = ui
        .ctx()
        .animate_bool_with_time(response.id.with("active"), active, 0.18);
    let painter = ui.painter();
    if t > 0. {
        painter.add(
            egui::Shadow {
                offset: [0, 0],
                blur: 16,
                spread: 0,
                color: BASIL.gamma_multiply(0.10 * t),
            }
            .as_shape(rect.shrink(3.), 8),
        );
        painter.rect_filled(rect, 8., BASIL.gamma_multiply(0.11 * t));
        let bar = egui::Rect::from_center_size(
            egui::pos2(edge + 1.5, rect.center().y),
            egui::vec2(3., 18. * t),
        );
        painter
            .with_clip_rect(ui.clip_rect().expand2(egui::vec2(8., 0.)))
            .rect_filled(bar, 2., BASIL);
    } else if hovered {
        painter.rect_filled(rect, 8., RAISED);
    }
    let color = if active {
        BASIL
    } else if hovered {
        INK
    } else {
        INK_DIM
    };
    let icon_rect = egui::Rect::from_center_size(
        egui::pos2(rect.left() + 22., rect.center().y),
        egui::vec2(18., 18.),
    );
    icons::paint(painter, icon_rect, icon, color);
    if labels {
        let text_color = if active || hovered { INK } else { INK_DIM };
        let font = if active {
            display(13.)
        } else {
            egui::FontId::proportional(13.)
        };
        painter.with_clip_rect(rect.intersect(ui.clip_rect())).text(
            egui::pos2(rect.left() + 42., rect.center().y),
            egui::Align2::LEFT_CENTER,
            label,
            font,
            text_color,
        );
    }
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel, true, active, label)
    });
    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    if labels && hint.is_none() {
        return response;
    }
    response.on_hover_ui(|ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.;
            ui.label(RichText::new(label).color(INK));
            if let Some(hint) = &hint {
                kbd(ui, hint);
            }
        });
    })
}

fn rail_divider(ui: &mut egui::Ui) {
    let (rect, _) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 11.), egui::Sense::hover());
    let x = rect.left() + 22.;
    ui.painter().hline(
        x - 11.0..=x + 11.,
        rect.center().y,
        egui::Stroke::new(1.0_f32, LINE),
    );
}

fn rail_eyebrow(ui: &mut egui::Ui, text: &str, first: bool) {
    if !first {
        ui.add_space(8.);
    }
    let (rect, _) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 18.), egui::Sense::hover());
    ui.painter().with_clip_rect(rect).text(
        egui::pos2(rect.left() + 12., rect.center().y),
        egui::Align2::LEFT_CENTER,
        text.to_uppercase(),
        egui::FontId::proportional(10.5),
        INK_FAINT,
    );
}

impl App {
    pub(crate) fn command_history_window(&mut self, ctx: &egui::Context) {
        if !self.history_open {
            return;
        }
        let records = self.jobs.history().to_vec();
        let mut open = self.history_open;
        egui::Window::new("Command history")
            .id(egui::Id::new("command-history"))
            .open(&mut open)
            .anchor(egui::Align2::RIGHT_BOTTOM, [-12., -44.])
            .default_width(720.)
            .default_height(360.)
            .resizable(true)
            .collapsible(false)
            .frame(crate::dialogs::float_frame())
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(match records.len() {
                            1 => "1 command".to_owned(),
                            n => format!("Last {n} commands"),
                        })
                        .color(INK_DIM),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if theme::ghost_button(ui, "Clear").clicked() {
                            self.jobs.clear_history();
                        }
                        let newest = self.history_newest_first;
                        let label = if newest {
                            "Newest first (click for oldest first)"
                        } else {
                            "Oldest first (click for newest first)"
                        };
                        if icon_button(ui, label, |p, r, c| paint_order(p, r, c, newest)).clicked()
                        {
                            self.history_newest_first = !self.history_newest_first;
                        }
                    });
                });
                ui.add_space(4.);
                // Only the command itself is selectable; the other columns are plain text.
                ui.style_mut().interaction.selectable_labels = false;
                let ordered: Vec<_> = if self.history_newest_first {
                    records.iter().rev().collect()
                } else {
                    records.iter().collect()
                };
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if ordered.is_empty() {
                            ui.label(RichText::new("No commands yet.").color(INK_FAINT));
                        }
                        egui::Grid::new("history-grid")
                            .num_columns(6)
                            .spacing([14., 8.])
                            .striped(false)
                            .show(ui, |ui| {
                                if !ordered.is_empty() {
                                    for title in
                                        ["Status", "Type", "Started", "Took", "", "Command"]
                                    {
                                        theme::eyebrow(ui, title);
                                    }
                                    ui.end_row();
                                }
                                for record in ordered {
                                    let (label, color) = match record.status {
                                        crate::jobs::CommandStatus::Running => ("running", BASIL),
                                        crate::jobs::CommandStatus::Ok => ("ok", OK),
                                        crate::jobs::CommandStatus::Failed => ("failed", DANGER),
                                        crate::jobs::CommandStatus::Cancelled => {
                                            ("cancelled", INK_FAINT)
                                        }
                                    };
                                    theme::pill(ui, label, color);
                                    ui.horizontal(|ui| {
                                        ui.label(RichText::new(record.kind.label()).color(INK_DIM));
                                        if let Some(request) = &record.api {
                                            theme::pill(ui, "API", INFO).on_hover_text(format!(
                                                "Answered through the Kubernetes API ({request}). The kubectl command shown returns the same data."
                                            ));
                                        }
                                    });
                                    ui.label(
                                        RichText::new(age_text(record.started))
                                            .monospace()
                                            .size(12.)
                                            .color(INK_FAINT),
                                    );
                                    ui.label(
                                        RichText::new(
                                            record
                                                .duration
                                                .map(|d| format!("{:.1}s", d.as_secs_f32()))
                                                .unwrap_or_default(),
                                        )
                                        .monospace()
                                        .size(12.)
                                        .color(INK_FAINT),
                                    );
                                    let full = record.display();
                                    if icon_button(ui, "Copy the command", paint_copy).clicked() {
                                        ui.ctx().copy_text(full.clone());
                                    }
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(&full).monospace().size(12.).color(INK),
                                        )
                                        .wrap()
                                        .selectable(true),
                                    );
                                    ui.end_row();
                                }
                            });
                    });
            });
        self.history_open = open;
    }
    pub(crate) fn central(&mut self, ui: &mut egui::Ui) {
        match self.page {
            Page::Cloud => self.cloud_ui(ui),
            Page::Catalog => self.catalog(ui),
            page => {
                self.toolbar(ui);
                match page {
                    Page::Overview => self.overview(ui),
                    Page::Forwards => self.forwards_ui(ui),
                    Page::Helm => self.helm_ui(ui),
                    _ => self.resource_table(ui, None),
                }
            }
        }
    }
    pub(crate) fn top(&mut self, ctx: &egui::Context) {
        // With `fullsize_content_view` the app draws under the macOS titlebar. That strip
        // stays clear of controls (the traffic lights live there) and drags the window.
        const TITLEBAR_INSET: f32 = if cfg!(target_os = "macos") { 28. } else { 0. };
        const BAR: f32 = 48.;
        egui::TopBottomPanel::top("titlebar")
            .exact_height(BAR + TITLEBAR_INSET)
            .frame(egui::Frame::NONE.fill(PANEL))
            .show_separator_line(false)
            .show(ctx, |ui| {
                let full = ui.max_rect();
                ui.painter().hline(
                    full.x_range(),
                    full.bottom() - 0.5,
                    egui::Stroke::new(1.0_f32, LINE),
                );
                if TITLEBAR_INSET > 0. {
                    let strip = egui::Rect::from_min_size(
                        full.min,
                        egui::vec2(full.width(), TITLEBAR_INSET),
                    );
                    let drag = ui.interact(
                        strip,
                        egui::Id::new("titlebar-drag"),
                        egui::Sense::click_and_drag(),
                    );
                    if drag.drag_started() {
                        ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
                    }
                    if drag.double_clicked() {
                        let maximized = ui.ctx().input(|i| i.viewport().maximized.unwrap_or(false));
                        ui.ctx()
                            .send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
                    }
                    ui.painter().text(
                        strip.center() + egui::vec2(0., 1.),
                        egui::Align2::CENTER_CENTER,
                        "Pesto",
                        display(12.),
                        INK_FAINT,
                    );
                }
                if self.confirm.is_some() {
                    ui.disable();
                }
                let bar = egui::Rect::from_min_max(
                    egui::pos2(full.left() + 12., full.top() + TITLEBAR_INSET),
                    egui::pos2(full.right() - 12., full.bottom() - 1.),
                );
                ui.scope_builder(
                    egui::UiBuilder::new()
                        .max_rect(bar)
                        .layout(egui::Layout::left_to_right(egui::Align::Center)),
                    |ui| self.context_bar(ui),
                );
            });
        let active = self.jobs.active_commands();
        egui::TopBottomPanel::bottom("status")
            .exact_height(28.)
            .frame(
                egui::Frame::NONE
                    .fill(PANEL)
                    .inner_margin(egui::Margin::symmetric(12, 0)),
            )
            .show_separator_line(false)
            .show(ctx, |ui| {
                let full = ui.max_rect().expand2(egui::vec2(12., 0.));
                ui.painter().hline(
                    full.x_range(),
                    full.top() + 0.5,
                    egui::Stroke::new(1.0_f32, LINE),
                );
                ui.spacing_mut().item_spacing.x = 8.;
                ui.horizontal_centered(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if history_icon(ui).on_hover_text("Command history").clicked() {
                            self.history_open = !self.history_open;
                        }
                        self.aws_session_label(ui);
                        self.tools_status(ui);
                        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            if let Some(first) = active.first() {
                                ui.add(egui::Spinner::new().size(11.).color(BASIL));
                                ui.label(RichText::new(first.kind.label()).color(BASIL).size(11.));
                                let full = first.display();
                                let elapsed = format!("{:.0}s", first.elapsed.as_secs_f32());
                                let more = active.len() - 1;
                                // Leave room for the elapsed time and the "+N" counter.
                                ui.add_sized(
                                    [(ui.available_width() - 70.).max(40.), 18.],
                                    egui::Label::new(
                                        RichText::new(&full).monospace().size(11.).color(INK_DIM),
                                    )
                                    .truncate(),
                                )
                                .on_hover_text(&full);
                                ui.label(
                                    RichText::new(elapsed)
                                        .monospace()
                                        .size(11.)
                                        .color(INK_FAINT),
                                );
                                if more > 0 {
                                    let all = active
                                        .iter()
                                        .map(|c| c.display())
                                        .collect::<Vec<_>>()
                                        .join("\n");
                                    ui.label(
                                        RichText::new(format!("+{more}")).size(11.).color(INK_DIM),
                                    )
                                    .on_hover_text(all);
                                }
                            } else {
                                let text = if self.demo {
                                    "Sample data · read only".to_owned()
                                } else if self.settings.context.is_empty() {
                                    "No cluster connected".to_owned()
                                } else {
                                    format!("Synced {}", age_text(self.last_refresh))
                                };
                                ui.label(RichText::new(text).size(11.).color(INK_FAINT));
                            }
                        });
                    });
                });
            });
    }

    /// Context bar: brand, cluster switcher, namespace, breadcrumb, palette trigger, tools.
    fn context_bar(&mut self, ui: &mut egui::Ui) {
        ui.spacing_mut().item_spacing.x = 6.;
        if let Some(mark) = &self.mark {
            let brand = ui
                .add(
                    egui::Image::new(mark)
                        .fit_to_exact_size(egui::vec2(26., 26.))
                        .sense(egui::Sense::click()),
                )
                .on_hover_text("All clusters")
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            if brand.clicked() {
                self.select_page(Page::Catalog);
            }
            ui.add_space(4.);
        }
        let wide = ui.available_width() > 860.;
        self.cluster_menu(ui, if wide { 220. } else { 150. });
        let lists = !matches!(self.page, Page::Catalog | Page::Cloud);
        if lists {
            self.namespace_menu(ui, if wide { 170. } else { 120. });
        }
        // Everything right of here is laid out from the right edge in.
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 6.;
            if bar_icon_button(
                ui,
                icons::Icon::Gear,
                &format!("Settings  {},", palette::cmd()),
            )
            .clicked()
            {
                self.open_settings();
            }
            if let Some(profile) = self.console_profile() {
                if aws_button(ui, &format!("Open the web console for profile {profile}")).clicked()
                {
                    self.open_aws_console(self.settings.context.clone());
                }
            }
            let (tools_text, tools_good) = crate::tools::summary(&self.tools);
            if !tools_good && !self.jobs.running(JobKind::InstallTools) {
                let chip = bar_chip(ui, 180., &tools_text, false, |p, r| {
                    icons::status_dot(p, r.center(), 3.5, WARN, 1.);
                });
                if chip.on_hover_text("Set up kubectl and helm").clicked() {
                    self.tools_open = !self.tools_open;
                }
            }
            let width = (ui.available_width() * 0.42).clamp(150., 300.);
            if palette_trigger(ui, width).clicked() {
                self.toggle_palette();
            }
            ui.add_space(6.);
            // Breadcrumb fills what is left, from the left.
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.add_space(10.);
                let (group, page) = self.breadcrumb();
                ui.spacing_mut().item_spacing.x = 7.;
                if ui.available_width() > 190. {
                    ui.label(RichText::new(group).size(12.5).color(INK_FAINT));
                    ui.label(RichText::new("/").size(12.5).color(STROKE));
                }
                ui.add(
                    egui::Label::new(RichText::new(page).font(display(13.)).color(INK)).truncate(),
                );
            });
        });
    }

    /// (group, page) names for the breadcrumb.
    fn breadcrumb(&self) -> (String, String) {
        for (group, items) in CATEGORIES {
            for (label, key) in *items {
                if Page::from_key(key) == self.page {
                    return (group_title(group), (*label).into());
                }
            }
        }
        let page = match self.page {
            Page::Cloud => "Cloud connections",
            _ => "All clusters",
        };
        ("Workspace".into(), page.into())
    }

    /// Bottom-strip summary of kubectl and helm; clicking it opens the Tools window.
    fn tools_status(&mut self, ui: &mut egui::Ui) {
        let (text, good) = if self.jobs.running(JobKind::InstallTools) {
            ("Downloading tools…".to_owned(), true)
        } else {
            crate::tools::summary(&self.tools)
        };
        let color = if good { INK_FAINT } else { WARN };
        let galley = ui
            .painter()
            .layout_no_wrap(text, egui::FontId::proportional(11.), color);
        let size = egui::vec2(galley.size().x + 22., 20.);
        let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
        if response.hovered() {
            ui.painter().rect_filled(rect, 5., RAISED);
        }
        icons::status_dot(
            ui.painter(),
            egui::pos2(rect.left() + 9., rect.center().y),
            3.,
            if good { OK } else { WARN },
            0.,
        );
        ui.painter().galley(
            egui::pos2(rect.left() + 17., rect.center().y - galley.size().y / 2.),
            galley,
            color,
        );
        if response
            .on_hover_text("Show where each tool is")
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .clicked()
        {
            self.tools_open = !self.tools_open;
        }
    }
    pub(crate) fn tools_window(&mut self, ctx: &egui::Context) {
        if !self.tools_open {
            return;
        }
        let busy = self.jobs.running(JobKind::InstallTools);
        let checking = self.jobs.running(JobKind::CheckTools);
        // Look again when the window opens, the context changes, or tools were installed.
        if !busy
            && !checking
            && self.tool_check_for.as_deref() != Some(self.settings.context.as_str())
        {
            self.check_tools();
        }
        let mut open = self.tools_open;
        let missing = self.tools_missing();
        let mut download = false;
        let mut check = false;
        let mut replace: Option<(&'static str, crate::tools::Wanted)> = None;
        // The report only describes the open context once its check has answered.
        let report = self
            .tool_report
            .as_ref()
            .filter(|r| r.context == self.settings.context);
        egui::Window::new("Tools")
            .id(egui::Id::new("tools"))
            .open(&mut open)
            .anchor(egui::Align2::RIGHT_TOP, [-12., 96.])
            .default_width(620.)
            .resizable(true)
            .collapsible(false)
            .frame(crate::dialogs::float_frame())
            .show(ctx, |ui| {
                egui::Grid::new("tools-grid")
                    .num_columns(4)
                    .spacing([18., 8.])
                    .show(ui, |ui| {
                        for tool in &self.tools {
                            ui.label(RichText::new(tool.name).font(theme::display(13.)).color(INK));
                            let (status, color) = match &tool.path {
                                Some(_) if tool.downloaded() => ("Installed by Pesto", OK),
                                Some(_) => ("Found", OK),
                                None => ("Missing", WARN),
                            };
                            theme::pill(ui, status, color);
                            let version = report.and_then(|r| r.installed(tool.name));
                            match (version, report.and_then(|r| r.update(tool.name))) {
                                (Some(version), Some(newer)) => {
                                    ui.horizontal(|ui| {
                                        ui.label(RichText::new(version).monospace().size(12.).color(INK_DIM));
                                        ui.label(RichText::new(format!("{newer} available")).size(11.5).color(WARN));
                                        if tool.downloaded() {
                                            let update = egui::Button::new(RichText::new("Update").size(11.5));
                                            if ui.add_enabled(!busy, update).clicked() {
                                                replace = Some((tool.name, crate::tools::Wanted::Latest));
                                            }
                                        }
                                    });
                                }
                                (Some(version), None) => {
                                    ui.label(RichText::new(version).monospace().size(12.).color(INK_DIM));
                                }
                                (None, _) => {
                                    ui.label(RichText::new("—").color(INK_FAINT));
                                }
                            }
                            match &tool.path {
                                Some(path) => ui.add(
                                    egui::Label::new(
                                        RichText::new(path.display().to_string()).monospace().size(12.).color(INK_DIM),
                                    )
                                    .selectable(true),
                                ),
                                None => ui.label(RichText::new("—").color(INK_FAINT)),
                            };
                            ui.end_row();
                        }
                    });
                ui.add_space(10.);
                if let Some(report) = report {
                    if let Some((text, warning)) = crate::tools::skew_message(report) {
                        let color = if warning { WARN } else { INK_DIM };
                        ui.label(RichText::new(text).size(12.).color(color));
                        let kubectl_ours = self
                            .tools
                            .iter()
                            .find(|t| t.name == "kubectl")
                            .is_some_and(|t| t.downloaded());
                        if let (Some(_), Some((major, minor))) =
                            (report.kubectl_out_of_skew(), report.cluster_minor())
                        {
                            if kubectl_ours {
                                let label = format!("Download kubectl {major}.{minor} for this cluster");
                                if ui.add_enabled(!busy, egui::Button::new(label)).clicked() {
                                    replace = Some(("kubectl", crate::tools::Wanted::Minor(major, minor)));
                                }
                                ui.label(
                                    RichText::new("It replaces Pesto's copy of kubectl, which every cluster uses.")
                                        .size(11.5)
                                        .color(INK_FAINT),
                                );
                            } else {
                                ui.label(
                                    RichText::new(format!(
                                        "Your kubectl was installed outside Pesto. Install kubectl {major}.{minor} yourself and choose it in Settings, or leave it as is."
                                    ))
                                    .size(11.5)
                                    .color(INK_FAINT),
                                );
                            }
                        }
                        ui.add_space(6.);
                    }
                    for problem in &report.problems {
                        ui.label(RichText::new(problem).size(11.5).color(INK_FAINT));
                    }
                }
                ui.horizontal(|ui| {
                    if !missing.is_empty() {
                        let label = if busy {
                            "Downloading…".to_owned()
                        } else {
                            format!("Download {}", missing.join(" and "))
                        };
                        let button = egui::Button::new(RichText::new(label).font(theme::display(13.)).color(CANVAS))
                            .fill(BASIL)
                            .stroke(egui::Stroke::NONE);
                        if ui.add_enabled(!busy, button).clicked() {
                            download = true;
                        }
                    }
                    let label = if checking { "Checking…" } else { "Check for updates" };
                    if ui.add_enabled(!busy && !checking, egui::Button::new(label)).clicked() {
                        check = true;
                    }
                });
                ui.label(
                    RichText::new(
                        "Downloads come from the official sources and are checked against their published checksums. Pesto only updates the tools it downloaded.",
                    )
                    .size(11.5)
                    .color(INK_FAINT),
                );
            });
        self.tools_open = open;
        if download {
            self.install_tools();
        }
        if let Some((tool, wanted)) = replace {
            self.replace_tool(tool, wanted);
        }
        if check {
            self.check_tools();
        }
    }
    /// Health of the open cluster, for the switcher dot: colour, and whether it is live.
    fn cluster_health(&self) -> (Color32, &'static str, bool) {
        if self.demo {
            return (INFO, "Demo workspace: sample data, read only", false);
        }
        if self.settings.context.is_empty() {
            return (INK_FAINT, "No cluster connected", false);
        }
        if self.jobs.busy() {
            return (BASIL, "Talking to the cluster…", true);
        }
        match &self.health {
            Some((context, true)) if *context == self.settings.context => (OK, "Reachable", false),
            Some((context, false)) if *context == self.settings.context => {
                (DANGER, "Last request failed", false)
            }
            _ => (WARN, "Not checked yet", false),
        }
    }
    /// Cluster switcher chip: health dot and context name, dropping down every context.
    fn cluster_menu(&mut self, ui: &mut egui::Ui, max_text: f32) {
        let (color, health, live) = self.cluster_health();
        let name = if self.demo {
            "Demo workspace".to_owned()
        } else if self.settings.context.is_empty() {
            "Choose a cluster".to_owned()
        } else {
            self.settings.context.clone()
        };
        let popup = egui::Id::new("cluster-switcher");
        let open = ui.memory(|m| m.is_popup_open(popup));
        let glow = if live {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(33));
            0.5 + 0.5 * (ui.input(|i| i.time) as f32 * 3.2).sin()
        } else if color == OK {
            0.6
        } else {
            0.
        };
        let chip = bar_chip(ui, max_text, &name, open, |p, r| {
            icons::status_dot(p, r.center(), 3.5, color, glow);
        });
        let chip = chip.on_hover_text(format!("{name}\n{health}"));
        if chip.clicked() {
            ui.memory_mut(|m| m.toggle_popup(popup));
        }
        let mut choice = None;
        let mut catalog = false;
        let mut settings = false;
        let mut cloud = false;
        egui::popup_below_widget(
            ui,
            popup,
            &chip,
            egui::PopupCloseBehavior::CloseOnClickOutside,
            |ui| {
                ui.set_width(300.);
                ui.spacing_mut().item_spacing.y = 2.;
                ui.add_space(2.);
                ui.horizontal(|ui| {
                    ui.add_space(8.);
                    eyebrow(ui, "Clusters in kubeconfig");
                });
                ui.add_space(2.);
                egui::ScrollArea::vertical()
                    .max_height(320.)
                    .show(ui, |ui| {
                        if self.contexts.is_empty() {
                            ui.horizontal(|ui| {
                                ui.add_space(8.);
                                ui.label(RichText::new("No contexts found.").color(INK_FAINT));
                            });
                        }
                        let mut contexts = self.contexts.clone();
                        contexts.sort_by_key(|c| !self.settings.favorites.contains(c));
                        for context in &contexts {
                            let current = self.settings.context == *context && !self.demo;
                            let icon = if self.settings.favorites.contains(context) {
                                (icons::Icon::Star, WARN)
                            } else {
                                (icons::Icon::Server, INK_FAINT)
                            };
                            if menu_row(ui, Some(icon), context, current).clicked() {
                                choice = Some(context.clone());
                            }
                        }
                    });
                menu_divider(ui);
                if menu_row(
                    ui,
                    Some((icons::Icon::Grid, INK_DIM)),
                    "All clusters",
                    false,
                )
                .clicked()
                {
                    catalog = true;
                }
                if menu_row(
                    ui,
                    Some((icons::Icon::Cloud, INK_DIM)),
                    "Cloud connections",
                    false,
                )
                .clicked()
                {
                    cloud = true;
                }
                if menu_row(
                    ui,
                    Some((icons::Icon::Plus, INK_DIM)),
                    "Add kubeconfig…",
                    false,
                )
                .clicked()
                {
                    settings = true;
                }
            },
        );
        if choice.is_some() || catalog || settings || cloud {
            ui.memory_mut(|m| m.close_popup());
        }
        if let Some(context) = choice {
            self.cluster_open(context);
        }
        if catalog {
            self.select_page(Page::Catalog);
        }
        if cloud {
            self.select_page(Page::Cloud);
        }
        if settings {
            self.open_settings();
        }
    }
    /// Namespace selector chip with the namespace's stable hue.
    fn namespace_menu(&mut self, ui: &mut egui::Ui, max_text: f32) {
        let popup = egui::Id::new("namespace-switcher");
        let open = ui.memory(|m| m.is_popup_open(popup));
        let tint = |ns: &str| {
            if ns == ALL_NAMESPACES {
                INK_DIM
            } else {
                hue_for(ns)
            }
        };
        let color = tint(&self.namespace);
        let chip = bar_chip(ui, max_text, &self.namespace, open, |p, r| {
            icons::paint(p, r.expand(1.), icons::Icon::Layers, color);
        })
        .on_hover_text("Namespace filter");
        if chip.clicked() {
            ui.memory_mut(|m| m.toggle_popup(popup));
        }
        let mut choice = None;
        egui::popup_below_widget(
            ui,
            popup,
            &chip,
            egui::PopupCloseBehavior::CloseOnClickOutside,
            |ui| {
                ui.set_width(240.);
                ui.spacing_mut().item_spacing.y = 2.;
                ui.add_space(2.);
                ui.horizontal(|ui| {
                    ui.add_space(8.);
                    eyebrow(ui, "Namespace");
                });
                ui.add_space(2.);
                egui::ScrollArea::vertical()
                    .max_height(340.)
                    .show(ui, |ui| {
                        for ns in &self.namespaces {
                            let current = *ns == self.namespace;
                            if menu_row(ui, Some((icons::Icon::Layers, tint(ns))), ns, current)
                                .clicked()
                            {
                                choice = Some(ns.clone());
                            }
                        }
                    });
            },
        );
        if let Some(ns) = choice {
            ui.memory_mut(|m| m.close_popup());
            self.set_namespace(ns);
        }
    }
    /// Slim icon rail, or a labelled column when expanded (`[` toggles).
    pub(crate) fn sidebar(&mut self, ctx: &egui::Context) {
        let target = if self.rail_expanded { 216. } else { 60. };
        let width = ctx.animate_value_with_time(egui::Id::new("rail-width"), target, 0.14);
        egui::SidePanel::left("navigation")
            .exact_width(width)
            .resizable(false)
            .frame(
                egui::Frame::NONE
                    .fill(PANEL)
                    .inner_margin(egui::Margin::symmetric(8, 10)),
            )
            .show_separator_line(false)
            .show(ctx, |ui| {
                let panel = ui.max_rect().expand2(egui::vec2(8., 10.));
                ui.painter().vline(
                    panel.right() - 0.5,
                    panel.y_range(),
                    egui::Stroke::new(1.0_f32, LINE),
                );
                if self.confirm.is_some() {
                    ui.disable();
                }
                let labels = width > 150.;
                let edge = panel.left();
                ui.spacing_mut().item_spacing.y = 2.;
                let full = ui.available_rect_before_wrap();
                let footer_h = 3. * 34. + 15.;
                let list = egui::Rect::from_min_max(
                    full.min,
                    egui::pos2(full.right(), full.bottom() - footer_h),
                );
                let footer =
                    egui::Rect::from_min_max(egui::pos2(full.left(), list.bottom()), full.max);
                let mut go = None;
                ui.scope_builder(egui::UiBuilder::new().max_rect(list), |ui| {
                    let scrolled = egui::ScrollArea::vertical()
                        .id_salt("rail")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            ui.spacing_mut().item_spacing.y = 2.;
                            for (n, (group, items)) in CATEGORIES.iter().enumerate() {
                                if labels {
                                    rail_eyebrow(ui, &group_title(group), n == 0);
                                } else if n > 0 {
                                    rail_divider(ui);
                                }
                                for (label, key) in *items {
                                    let page = Page::from_key(key);
                                    let hint = crate::QUICK_PAGES
                                        .iter()
                                        .position(|k| k == key)
                                        .map(|i| format!("{}{}", palette::cmd(), i + 1));
                                    let active = self.page == page;
                                    if rail_item(
                                        ui,
                                        edge,
                                        icons::for_page(key),
                                        label,
                                        hint,
                                        active,
                                        labels,
                                    )
                                    .clicked()
                                    {
                                        go = Some(page);
                                    }
                                }
                            }
                        });
                    // Fade the last visible row when more items sit below it.
                    let rest = scrolled.content_size.y
                        - scrolled.state.offset.y
                        - scrolled.inner_rect.height();
                    if rest > 1. {
                        let r = scrolled.inner_rect;
                        let fade = egui::Rect::from_min_max(
                            egui::pos2(r.left() - 8., r.bottom() - 28.),
                            egui::pos2(r.right() + 7., r.bottom()),
                        );
                        let mut mesh = egui::Mesh::default();
                        let clear = Color32::from_rgba_premultiplied(0, 0, 0, 0);
                        mesh.colored_vertex(fade.left_top(), clear);
                        mesh.colored_vertex(fade.right_top(), clear);
                        mesh.colored_vertex(fade.right_bottom(), PANEL);
                        mesh.colored_vertex(fade.left_bottom(), PANEL);
                        mesh.add_triangle(0, 1, 2);
                        mesh.add_triangle(0, 2, 3);
                        ui.painter().add(mesh);
                    }
                });
                ui.scope_builder(egui::UiBuilder::new().max_rect(footer), |ui| {
                    ui.spacing_mut().item_spacing.y = 2.;
                    rail_divider(ui);
                    for (icon, label, page) in [
                        (icons::Icon::Grid, "All clusters", Page::Catalog),
                        (icons::Icon::Cloud, "Cloud connections", Page::Cloud),
                    ] {
                        if rail_item(ui, edge, icon, label, None, self.page == page, labels)
                            .clicked()
                        {
                            go = Some(page);
                        }
                    }
                    let label = if self.rail_expanded {
                        "Collapse sidebar"
                    } else {
                        "Expand sidebar"
                    };
                    if rail_item(
                        ui,
                        edge,
                        icons::Icon::Rail,
                        label,
                        Some("[".into()),
                        false,
                        labels,
                    )
                    .clicked()
                    {
                        self.rail_expanded = !self.rail_expanded;
                    }
                });
                if let Some(page) = go {
                    if page != self.page {
                        self.select_page(page);
                    }
                }
            });
    }
    /// Floating messages, bottom-right above the status strip. Info fades; errors stay.
    pub(crate) fn toasts_ui(&mut self, ctx: &egui::Context) {
        if self.toasts.is_empty() {
            return;
        }
        let mut dismiss = None;
        let mut copy = None;
        let mut next_repaint: Option<f32> = None;
        let mut hovered_ids = Vec::new();
        egui::Area::new(egui::Id::new("toasts"))
            .order(egui::Order::Foreground)
            .anchor(egui::Align2::RIGHT_BOTTOM, [-16., -42.])
            .interactable(true)
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing.y = 8.;
                let width = (ctx.screen_rect().width() - 120.).clamp(220., 380.);
                for toast in &self.toasts {
                    let age = toast.born.elapsed().as_secs_f32();
                    let mut alpha = (age / 0.18).min(1.);
                    if !toast.error {
                        if age > TOAST_HOLD {
                            alpha *= (1. - (age - TOAST_HOLD) / TOAST_FADE).max(0.);
                            next_repaint = Some(0.016);
                        } else {
                            let wait = TOAST_HOLD - age;
                            next_repaint = Some(next_repaint.map_or(wait, |w| w.min(wait)));
                        }
                    }
                    if age < 0.18 {
                        next_repaint = Some(0.016);
                    }
                    let accent = if toast.error { DANGER } else { BASIL };
                    let inner = ui.scope(|ui| {
                        ui.multiply_opacity(alpha);
                        egui::Frame::NONE
                            .fill(FLOAT)
                            .stroke(egui::Stroke::new(
                                1.0_f32,
                                if toast.error {
                                    DANGER.gamma_multiply(0.35)
                                } else {
                                    STROKE.gamma_multiply(0.6)
                                },
                            ))
                            .corner_radius(10)
                            .shadow(egui::Shadow {
                                offset: [0, 10],
                                blur: 28,
                                spread: 0,
                                color: Color32::from_black_alpha(140),
                            })
                            .inner_margin(egui::Margin {
                                left: 12,
                                right: 8,
                                top: 10,
                                bottom: 10,
                            })
                            .show(ui, |ui| {
                                ui.set_width(width);
                                ui.horizontal_top(|ui| {
                                    ui.spacing_mut().item_spacing.x = 10.;
                                    let (dot, _) = ui.allocate_exact_size(
                                        egui::vec2(10., 18.),
                                        egui::Sense::hover(),
                                    );
                                    icons::status_dot(ui.painter(), dot.center(), 3.5, accent, 1.);
                                    let text_w =
                                        ui.available_width() - if toast.error { 58. } else { 26. };
                                    ui.allocate_ui_with_layout(
                                        egui::vec2(text_w, 18.),
                                        egui::Layout::top_down(egui::Align::Min),
                                        |ui| {
                                            ui.set_width(text_w);
                                            ui.add_space(1.);
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(&toast.text)
                                                        .size(12.5)
                                                        .color(INK),
                                                )
                                                .wrap(),
                                            );
                                        },
                                    );
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Min),
                                        |ui| {
                                            ui.spacing_mut().item_spacing.x = 2.;
                                            if small_icon_button(ui, icons::Icon::Close, "Dismiss")
                                                .clicked()
                                            {
                                                dismiss = Some(toast.id);
                                            }
                                            if toast.error
                                                && small_icon_button(
                                                    ui,
                                                    icons::Icon::Copy,
                                                    "Copy message",
                                                )
                                                .clicked()
                                            {
                                                copy = Some(toast.text.clone());
                                            }
                                        },
                                    );
                                });
                            })
                    });
                    if inner.response.hovered()
                        || ui.rect_contains_pointer(inner.inner.response.rect)
                    {
                        hovered_ids.push(toast.id);
                    }
                }
            });
        // Hovering an info toast keeps it from fading.
        for toast in &mut self.toasts {
            if !toast.error
                && hovered_ids.contains(&toast.id)
                && toast.born.elapsed().as_secs_f32() > 1.
            {
                toast.born = Instant::now() - Duration::from_secs(1);
            }
        }
        if let Some(text) = copy {
            ctx.copy_text(text);
        }
        if let Some(id) = dismiss {
            self.toasts.retain(|t| t.id != id);
        }
        if let Some(wait) = next_repaint {
            ctx.request_repaint_after(Duration::from_secs_f32(wait.max(0.016)));
        }
    }
    /// Signs in to the selected profile: SSO in the SSO browser the user picked, static keys,
    /// `credential_process`, and roles assumed from another profile, asking for an MFA code
    /// when one is needed. Clusters are listed once it succeeds.
    pub(crate) fn aws_sign_in(&mut self) {
        let profile = match crate::cloud::profile_name(&self.cloud.profile) {
            Ok(name) => name.to_owned(),
            Err(e) => {
                self.cloud.resume = None;
                self.fail(e);
                return;
            }
        };
        let config = crate::cloud::aws_config().unwrap_or_default();
        // The shared credentials file may hold secret keys.
        let credentials =
            zeroize::Zeroizing::new(crate::cloud::aws_credentials().unwrap_or_default());
        let files = crate::credentials::Files {
            config: &config,
            credentials: &credentials,
        };
        let resolved = crate::credentials::source(&files, &profile).and_then(|source| {
            let needs_mfa = source.mfa_serial()?.is_some();
            Ok((source, needs_mfa))
        });
        let (source, needs_mfa) = match resolved {
            Ok(resolved) => resolved,
            Err(e) => {
                self.cloud.resume = None;
                self.cloud.console_after = None;
                self.fail(e);
                return;
            }
        };
        let region =
            crate::cloud::aws_profile_value(&config, &profile, "region").filter(|r| !r.is_empty());
        let browser = match (source.sso(), &self.settings.sso_browser) {
            (Some(_), None) => {
                self.browser_prompt = Some(self.browser_prompt_for(crate::dialogs::PromptFor::Sso));
                self.say("Choose the browser for AWS sign-in in the window that opened.");
                return;
            }
            (_, browser) => browser.clone().unwrap_or_default(),
        };
        self.mfa_prompt = None;
        self.mfa_requests = None;
        let mfa = needs_mfa.then(|| {
            let (tx, rx) = std::sync::mpsc::channel();
            self.mfa_requests = Some(rx);
            tx
        });
        self.begin_aws_sign_in(&profile, needs_mfa);
        let flow = if self.settings.sso_device_code {
            crate::sso::Flow::DeviceCode
        } else {
            crate::sso::Flow::Browser
        };
        self.cloud.status = match (source.sso(), flow) {
            (Some(sso), _) if crate::sso::approved(sso) => "Signing in…",
            (None, _) => "Signing in…",
            (Some(_), crate::sso::Flow::Browser) => "Approve the sign-in in your browser…",
            (Some(_), crate::sso::Flow::DeviceCode) => {
                "Confirm the code shown in the status bar in your browser…"
            }
        }
        .into();
        // Shown off the Cloud page too, with the cluster waiting for this sign-in.
        self.say(match &self.cloud.resume {
            Some(context) => format!(
                "AWS profile {profile}: {} The cluster {context} opens after.",
                self.cloud.status
            ),
            None => format!("AWS profile {profile}: {}", self.cloud.status),
        });
        // What the history shows: the AWS CLI command that would do the same.
        let mut args: Vec<String> = match &source {
            crate::credentials::Source::Sso(_) => vec!["sso".into(), "login".into()],
            crate::credentials::Source::Role { .. } => vec!["sts".into(), "assume-role".into()],
            _ => vec!["configure".into(), "export-credentials".into()],
        };
        args.extend(["--profile".into(), profile]);
        if source.sso().is_some() && flow == crate::sso::Flow::DeviceCode {
            args.push("--use-device-code".into());
        }
        let approval = crate::credentials::Approval { flow, browser, mfa };
        self.jobs.start_task(
            &self.ctx,
            JobKind::AwsSignIn,
            NATIVE_AWS,
            args,
            false,
            move |cancel| {
                let files = crate::credentials::Files {
                    config: &config,
                    credentials: &credentials,
                };
                crate::credentials::sign_in(&files, &source, region.as_deref(), &approval, cancel)
                    .map(|lines| lines.as_str().to_owned())
            },
        );
    }
    pub(crate) fn begin_aws_sign_in(&mut self, profile: &str, needs_mfa: bool) {
        let previous = aws_session_profile();
        // An MFA challenge can be dismissed. Leave the old session bound to its
        // original profile until set_aws_session validates the replacement.
        if !needs_mfa {
            clear_aws_session();
        }
        if self.cloud.begin_sign_in(profile, &previous) {
            // The list (and any scan still running) belongs to the other account.
            self.jobs.cancel(|k| k == JobKind::CloudDiscover);
        }
    }
    /// Bottom-bar summary of the AWS session: profile and time left, coloured by urgency.
    /// Hidden when there is no session and no cluster that would need one.
    fn aws_session_label(&self, ui: &mut egui::Ui) {
        if let Some(code) = crate::sso::user_code() {
            ui.label(
                RichText::new(format!("AWS · confirm code {code} in your browser"))
                    .size(11.)
                    .color(AMBER),
            )
            .on_hover_text("The approval page shows the same code. Approve only if they match.");
            return;
        }
        let signed_in = aws_session_profile();
        let profile = if signed_in.is_empty() {
            "AWS"
        } else {
            &signed_in
        };
        let (text, color) = match aws_session_state() {
            AwsState::Active(Some(left)) => (
                format!("AWS {profile} · {} left", cloud::time_left(left)),
                if left < 600 { AMBER } else { GREEN },
            ),
            AwsState::Active(None) => (format!("AWS {profile} · no expiry reported"), GREEN),
            AwsState::Expired => (format!("AWS {profile} · expired"), Color32::LIGHT_RED),
            AwsState::None if self.settings.aws_profiles.is_empty() => return,
            AwsState::None => ("AWS · not signed in".to_owned(), MUTED),
        };
        let mut hover = if self.cloud.identity.is_empty() {
            format!("Profile {profile}")
        } else {
            format!("Profile {profile}\n{}", self.cloud.identity)
        };
        hover.push_str("\nCredentials are held in memory only.");
        ui.label(RichText::new(text).size(11.).color(color))
            .on_hover_text(hover);
    }
    /// AWS profile the open cluster was imported with; none for demo or non-EKS contexts.
    pub(crate) fn console_profile(&self) -> Option<String> {
        if self.demo {
            return None;
        }
        self.settings
            .aws_profiles
            .get(&self.settings.context)
            .cloned()
    }
    /// Opens the AWS web console on the page of `context`'s cluster, which need not be the
    /// open one, signed in with that context's profile, in the console browser the user picked.
    pub(crate) fn open_aws_console(&mut self, context: String) {
        let Some(profile) = self.settings.aws_profiles.get(&context) else {
            return self.fail(format!("{context} was not imported from an AWS profile."));
        };
        let profile = match crate::cloud::profile_name(profile) {
            Ok(name) => name.to_owned(),
            Err(e) => return self.fail(e),
        };
        let Some(bundle_id) = self.settings.console_browser.clone() else {
            self.browser_prompt =
                Some(self.browser_prompt_for(crate::dialogs::PromptFor::Console(context)));
            return;
        };
        if self.sign_in_for(&context, true) {
            self.cloud.console_after = Some(context);
            return;
        }
        let args = vec!["console".into(), "--profile".into(), profile.clone()];
        let Some(credentials) = crate::aws::Credentials::from_env(&aws_session_env()) else {
            return self.fail(format!(
                "No AWS session for profile {profile}. Sign in and retry."
            ));
        };
        let Some(cluster) = self
            .cloud
            .imported
            .iter()
            .find(|(_, c)| *c == context)
            .map(|(cluster, _)| cluster.clone())
        else {
            return self.fail(format!(
                "Cannot tell which EKS cluster {context} is; re-import it from the Cloud page."
            ));
        };
        // Granted's per-profile container look, when the user has set one.
        let config = crate::cloud::aws_config().unwrap_or_default();
        let look =
            |key| crate::cloud::aws_profile_value(&config, &profile, key).unwrap_or_default();
        let (color, icon) = (look("granted_color"), look("granted_icon"));
        let addon = (self.settings.console_containers && bundle_id == crate::browser::FIREFOX)
            .then_some(self.settings.container_addon);
        self.say(format!("Opening the AWS console for {profile}…"));
        self.jobs.start_task(
            &self.ctx,
            JobKind::AwsConsole,
            NATIVE_AWS,
            args,
            false,
            move |cancel| {
                let destination = crate::aws::console_destination(&cluster.region, &cluster.name);
                let login = crate::aws::console_login_url(
                    &credentials,
                    &profile,
                    &cluster.region,
                    &destination,
                    cancel,
                )?;
                let link = zeroize::Zeroizing::new(match addon {
                    Some(addon) => {
                        crate::browser::container_url(addon, &profile, &login, &color, &icon)
                    }
                    None => login.as_str().to_owned(),
                });
                crate::browser::open_in(&bundle_id, &link, "console browser", cancel)
            },
        );
    }
    /// Lists the EKS clusters of every region the current credentials can reach.
    pub(crate) fn discover_clusters(&mut self) {
        self.cloud.clusters.clear();
        let args = ["eks", "list-clusters", "--all-regions"]
            .map(String::from)
            .to_vec();
        // Every region is scanned with the session the scan started with.
        let Some(credentials) = crate::aws::Credentials::from_env(&aws_session_env()) else {
            self.cloud.status = "Sign in to list this account's clusters.".into();
            return;
        };
        self.jobs.start_task(
            &self.ctx,
            JobKind::CloudDiscover,
            NATIVE_AWS,
            args,
            false,
            move |cancel| backend::discover_eks(&credentials, cancel),
        );
    }
    /// Profiles come straight from ~/.aws/config. The list is wide and tall, with a filter
    /// box because SSO setups often have dozens of accounts.
    fn aws_profile_picker(&mut self, ui: &mut egui::Ui) {
        const WIDTH: f32 = 440.;
        let profiles = self.cloud.profiles.clone();
        if profiles.is_empty() {
            ui.label(
                RichText::new("No profiles found in ~/.aws/config. Type a profile name:")
                    .color(INK_DIM),
            );
            ui.text_edit_singleline(&mut self.cloud.profile);
            return;
        }
        let mut chosen = None;
        ui.horizontal(|ui| {
            ui.label("Profile");
            let shown = if self.cloud.profile.is_empty() {
                "Select a profile"
            } else {
                &self.cloud.profile
            };
            egui::ComboBox::from_id_salt("aws_profile")
                .selected_text(RichText::new(shown).size(15.))
                .width(WIDTH)
                .height(480.)
                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                .show_ui(ui, |ui| {
                    ui.set_min_width(WIDTH);
                    let filter = ui.add(
                        egui::TextEdit::singleline(&mut self.cloud.profile_filter)
                            .hint_text("Filter profiles…")
                            .desired_width(f32::INFINITY),
                    );
                    if self.cloud.profile_filter.is_empty() {
                        filter.request_focus();
                    }
                    ui.add_space(4.);
                    let needle = self.cloud.profile_filter.to_lowercase();
                    egui::ScrollArea::vertical()
                        .max_height(440.)
                        .show(ui, |ui| {
                            let mut shown_any = false;
                            for profile in profiles
                                .iter()
                                .filter(|p| p.to_lowercase().contains(&needle))
                            {
                                shown_any = true;
                                let selected = *profile == self.cloud.profile;
                                let label = RichText::new(profile).size(15.);
                                if ui.selectable_label(selected, label).clicked() {
                                    chosen = Some(profile.clone());
                                    ui.close_menu();
                                }
                            }
                            if !shown_any {
                                ui.label(RichText::new("No matching profiles").color(INK_DIM));
                            }
                        });
                });
            ui.label(RichText::new(format!("{} profiles", profiles.len())).color(INK_DIM));
        });
        if let Some(profile) = chosen {
            self.cloud.profile = profile;
            self.cloud.profile_filter.clear();
            self.aws_sign_in();
        }
    }
    fn catalog(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| page_body(ui, |ui| self.catalog_content(ui)));
    }
    fn catalog_content(&mut self, ui: &mut egui::Ui) {
        ui.add_space(26.);
        crate::theme::page_title(
            ui,
            "Clusters",
            "Every context in your kubeconfig, in one workspace.",
        );
        ui.add_space(10.);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 2.;
            let quiet = |text: &str| RichText::new(text).color(INK_DIM);
            if crate::theme::ghost_button(ui, quiet("Discover EKS clusters")).clicked() {
                self.select_page(Page::Cloud);
            }
            if crate::theme::ghost_button(ui, quiet("Add kubeconfig")).clicked() {
                self.open_settings()
            }
            if crate::theme::ghost_button(ui, quiet("Refresh contexts")).clicked() {
                self.load_contexts()
            }
            if crate::theme::ghost_button(ui, quiet("Explore demo")).clicked() {
                self.demo = true;
                self.select_page(Page::Overview)
            }
        });
        ui.add_space(18.);
        if self.contexts.is_empty() {
            crate::theme::card().show(ui, |ui| {
                ui.set_width(ui.available_width());
                if empty_state(
                    ui,
                    250.,
                    paint_stack,
                    "Connect your first cluster",
                    "Pesto reads your kubeconfig. No account is needed; your cluster permissions apply.",
                    Some("Choose kubeconfig"),
                ) {
                    self.open_settings()
                }
            });
        } else {
            let favourites = self
                .contexts
                .iter()
                .filter(|c| self.settings.favorites.contains(c))
                .count();
            ui.horizontal(|ui| {
                crate::theme::eyebrow(ui, &format!("{} contexts", self.contexts.len()));
                if favourites > 0 {
                    ui.label(
                        RichText::new("· favourites first")
                            .size(10.5)
                            .color(INK_FAINT),
                    );
                }
            });
            ui.add_space(4.);
        }
        // Favourites first, then the rest in kubeconfig order.
        let mut contexts = self.contexts.clone();
        contexts.sort_by_key(|c| !self.settings.favorites.contains(c));
        for c in contexts {
            // Each card's buttons repeat the same labels; an id scope per context keeps
            // their widget ids apart.
            ui.push_id(&c, |ui| self.context_card(ui, &c));
            ui.add_space(8.);
        }
        ui.add_space(22.);
        ui.label(
            RichText::new(
                "Browse, edit YAML, logs, shells, port forwards, Helm and metrics, all through your own kubeconfig. \
                 Independent implementation; no vendor accounts or extensions.",
            )
            .size(11.5)
            .color(INK_FAINT),
        );
        ui.add_space(20.);
    }
    /// One kubeconfig context: health dot, name, provider badge, favourite star and Connect.
    fn context_card(&mut self, ui: &mut egui::Ui, c: &String) {
        let editing = self.renaming.as_ref().is_some_and(|(ctx, _)| ctx == c);
        let deleting = self.deleting.as_deref() == Some(c.as_str());
        let current = !self.demo && self.settings.context == *c;
        let fav = self.settings.favorites.contains(c);
        let aws = self.settings.aws_profiles.get(c).cloned();
        let hover_id = egui::Id::new(("context-card", c));
        let hovered_before = ui.data(|d| d.get_temp::<bool>(hover_id).unwrap_or(false));
        let stroke = if deleting {
            DANGER.gamma_multiply(0.6)
        } else if hovered_before {
            STROKE
        } else {
            LINE
        };
        // Widths are worked out here, once, so a long context name can never widen the card.
        let inner = ui.available_width() - 34.;
        let response = egui::Frame::NONE
            .fill(if hovered_before { RAISED } else { SURFACE })
            .stroke(egui::Stroke::new(1.0_f32, stroke))
            .corner_radius(10)
            .inner_margin(egui::Margin::symmetric(16, 12))
            .show(ui, |ui| {
                ui.set_width(inner);
                ui.horizontal(|ui| {
                    health_dot(ui, current);
                    ui.add_space(4.);
                    let right = if aws.is_some() { 260. } else { 220. };
                    let width = (inner - 24. - right).max(150.);
                    ui.allocate_ui_with_layout(egui::vec2(width, 46.), egui::Layout::top_down(egui::Align::Min), |ui| {
                        ui.set_width(width);
                        ui.spacing_mut().item_spacing.y = 4.;
                        if let Some((_, draft)) = self.renaming.as_mut().filter(|_| editing) {
                            let edit = ui.add(
                                egui::TextEdit::singleline(draft).hint_text(c.as_str()).desired_width(width),
                            );
                            if edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                                self.commit_rename();
                            }
                        } else {
                            ui.label(RichText::new(fit_font(ui, c, &display(15.), width)).font(display(15.)).color(INK));
                        }
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.;
                            if deleting {
                                ui.label(
                                    RichText::new("Removes this context and its unused cluster and user from kubeconfig.")
                                        .size(11.5)
                                        .color(WARN),
                                );
                            } else {
                                crate::theme::chip(ui, provider(c, aws.is_some()), INK_DIM);
                                if current {
                                    crate::theme::chip(ui, "current", BASIL);
                                }
                                ui.label(RichText::new("kubeconfig").size(11.5).color(INK_FAINT));
                            }
                        });
                    });
                    let rest = ui.available_width();
                    ui.allocate_ui_with_layout(egui::vec2(rest, 46.), egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 4.;
                        if editing {
                            if crate::theme::primary_button(ui, "Save").clicked() {
                                self.commit_rename();
                            }
                            if crate::theme::ghost_button(ui, "Cancel").clicked() {
                                self.renaming = None;
                            }
                        } else if deleting {
                            let delete = egui::Button::new(RichText::new("Delete").color(CANVAS).font(display(13.)))
                                .fill(DANGER)
                                .stroke(egui::Stroke::NONE);
                            if ui.add(delete).clicked() {
                                self.commit_delete();
                            }
                            if crate::theme::ghost_button(ui, "Cancel").clicked() {
                                self.deleting = None;
                            }
                        } else {
                            if crate::theme::primary_button(ui, "Connect").clicked() {
                                self.cluster_open(c.clone())
                            }
                            ui.add_space(6.);
                            if ghost_icon_button(ui, "Delete this context from kubeconfig", true, paint_bin).clicked() {
                                self.deleting = Some(c.clone());
                            }
                            if ghost_icon_button(
                                ui,
                                "Rename this context, with its cluster and user, in kubeconfig",
                                false,
                                paint_pencil,
                            )
                            .clicked()
                            {
                                self.renaming = Some((c.clone(), c.clone()));
                            }
                            if let Some(profile) = aws.clone() {
                                if aws_button(ui, &format!("Open the AWS console for profile {profile}")).clicked() {
                                    self.open_aws_console(c.clone());
                                }
                            }
                        }
                        let tip = if fav { "Remove from favourites" } else { "Add to favourites" };
                        if ghost_icon_button(ui, tip, false, move |p, r, color| {
                            paint_star(p, r, if fav { BASIL } else { color }, fav)
                        })
                        .clicked()
                        {
                            if fav {
                                self.settings.favorites.retain(|f| f != c)
                            } else {
                                self.settings.favorites.push(c.clone())
                            }
                            self.save();
                        }
                    });
                });
            })
            .response;
        let hovered = ui.rect_contains_pointer(response.rect);
        if hovered != hovered_before {
            ui.data_mut(|d| d.insert_temp(hover_id, hovered));
            ui.ctx().request_repaint();
        }
    }
    fn cloud_ui(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| page_body(ui, |ui| self.cloud_content(ui)));
    }
    fn cloud_content(&mut self, ui: &mut egui::Ui) {
        ui.add_space(26.);
        crate::theme::page_title(
            ui,
            "Cloud connections",
            "Sign in to list every EKS cluster in an AWS account, across all regions.",
        );
        ui.add_space(16.);
        let idle = !self.jobs.busy();
        crate::theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(RichText::new("AWS profile").font(display(14.)).color(INK));
                let (text, color) = match aws_session_state() {
                    AwsState::Active(Some(left)) => (
                        format!("Signed in as {} · {} min left", aws_session_profile(), left / 60),
                        if left < 600 { WARN } else { OK },
                    ),
                    AwsState::Active(None) => (format!("Signed in as {} · no expiry reported", aws_session_profile()), OK),
                    AwsState::Expired => ("Session expired · sign in again".to_owned(), DANGER),
                    AwsState::None => ("Not signed in".to_owned(), INK_FAINT),
                };
                crate::theme::pill(ui, &text, color);
            });
            ui.add_space(8.);
            ui.add_enabled_ui(idle, |ui| {
                self.aws_profile_picker(ui);
                ui.add_space(4.);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 2.;
                    let quiet = |text: &str| RichText::new(text).color(INK_DIM);
                    let ready = crate::cloud::profile_name(&self.cloud.profile).is_ok();
                    if ui
                        .add_enabled(ready, egui::Button::new(quiet("Sign in again")).fill(Color32::TRANSPARENT).stroke(egui::Stroke::NONE))
                        .on_hover_text("Renew the session, then list clusters")
                        .clicked()
                    {
                        self.aws_sign_in();
                    }
                    if crate::theme::ghost_button(ui, quiet("Refresh clusters")).clicked() {
                        self.discover_clusters();
                    }
                    if crate::theme::ghost_button(ui, quiet("Disconnect AWS session")).clicked() {
                        clear_aws_session();
                        crate::sso::forget();
                        self.cloud.status = "AWS session and SSO sign-in removed from this app.".into();
                    }
                });
                if ui
                        .checkbox(&mut self.settings.sso_device_code, RichText::new("Approve SSO sign-ins with a device code").color(INK_DIM))
                        .on_hover_text("Pesto shows a code that you confirm in your browser, instead of the browser returning to Pesto on 127.0.0.1. Use it when the browser cannot reach this Mac's loopback address.")
                        .changed()
                {
                    self.save();
                }
            });
            if !self.cloud.status.is_empty() {
                ui.add_space(4.);
                ui.label(RichText::new(&self.cloud.status).size(12.5).color(INK_DIM));
            }
            ui.add_space(4.);
            ui.label(
                RichText::new(
                    "Profiles sign in through Pesto: SSO in the SSO browser chosen in Settings, roles from source_profile (with an MFA code when asked), credential_process and access keys.",
                )
                    .size(11.5)
                    .color(INK_FAINT),
            );
        });
        ui.add_space(20.);
        ui.horizontal(|ui| {
            crate::theme::eyebrow(ui, "EKS clusters");
            if !self.cloud.clusters.is_empty() {
                crate::theme::chip(ui, &self.cloud.clusters.len().to_string(), INK_DIM);
            }
        });
        ui.label(
            RichText::new("Connect imports credentials and selects the context; existing Kubernetes permissions apply.")
                .size(12.)
                .color(INK_FAINT),
        );
        ui.add_space(6.);
        if self.cloud.clusters.is_empty() {
            let (text, loading) = if self.jobs.running(JobKind::CloudDiscover) {
                ("Listing clusters in every region…", true)
            } else {
                (
                    "No clusters listed yet. Pick a profile above to sign in.",
                    false,
                )
            };
            ui.horizontal(|ui| {
                if loading {
                    ui.spinner();
                }
                ui.label(RichText::new(text).color(INK_DIM));
            });
        }
        let profile = if matches!(aws_session_state(), AwsState::Active(_)) {
            aws_session_profile()
        } else {
            String::new()
        };
        for cluster in self.cloud.clusters.clone() {
            let imported = self
                .cloud
                .existing(&cluster, &profile, &self.settings.aws_profiles)
                .map(str::to_owned);
            crate::theme::card().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    health_dot(ui, imported.is_some());
                    ui.add_space(4.);
                    ui.vertical(|ui| {
                        ui.set_width((ui.available_width() - 120.).max(150.));
                        ui.spacing_mut().item_spacing.y = 4.;
                        ui.add(
                            egui::Label::new(
                                RichText::new(&cluster.name).font(display(15.)).color(INK),
                            )
                            .truncate(),
                        );
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.;
                            crate::theme::chip(ui, "EKS", INK_DIM);
                            crate::theme::chip(ui, &cluster.region, hue_for(&cluster.region));
                            if let Some(context) = &imported {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(format!("in kubeconfig as {context}"))
                                            .size(11.5)
                                            .color(INK_FAINT),
                                    )
                                    .truncate(),
                                );
                            }
                        });
                        // Imported by Pesto with the AWS CLI: offer to drop the CLI for it.
                        if let Some(context) = imported.as_ref().filter(|c| {
                            self.cloud.aws_cli_contexts.contains(c)
                                && self.settings.aws_profiles.contains_key(*c)
                        }) {
                            if crate::theme::ghost_button(ui, "Use Pesto credentials")
                                .on_hover_text(
                                    "Get this context's tokens from Pesto instead of the AWS CLI. Only its kubeconfig user entry changes; a backup is kept.",
                                )
                                .clicked()
                            {
                                self.use_pesto_credentials(context);
                            }
                        }
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let connect = egui::Button::new(
                            RichText::new("Connect").color(CANVAS).font(display(13.)),
                        )
                        .fill(BASIL)
                        .stroke(egui::Stroke::NONE);
                        if ui.add_enabled(idle, connect).clicked() {
                            let import =
                                self.cloud
                                    .import(&cluster, &profile, &self.settings.aws_profiles);
                            self.connect_cluster(import);
                        }
                    });
                });
            });
            ui.add_space(8.);
        }
    }
    /// Imports a cluster into kubeconfig: Pesto asks EKS for the endpoint and writes the
    /// entries itself, with `pesto eks get-token` as the credential plugin.
    fn connect_cluster(&mut self, import: crate::cloud::Import) {
        let args = match import.connect(&self.settings.config) {
            Ok(args) => args,
            Err(e) => return self.fail(e),
        };
        let Some(credentials) = crate::aws::Credentials::from_env(&aws_session_env()) else {
            return self.fail(format!(
                "No AWS session for profile {}. Sign in and retry.",
                import.profile
            ));
        };
        let command = match pesto_exe() {
            Ok(path) => path,
            Err(e) => return self.fail(e),
        };
        let (cluster, context) = (import.cluster.clone(), import.context.clone());
        let config = self.settings.config.clone();
        self.cloud.pending = Some(import);
        self.jobs.start_task(
            &self.ctx,
            JobKind::CloudConnect,
            NATIVE_AWS,
            args,
            false,
            move |cancel| {
                let access = crate::aws::describe_cluster(
                    &credentials,
                    &cluster.region,
                    &cluster.name,
                    cancel,
                )?;
                let entry = crate::kubeconfig::EksEntry {
                    context: &context,
                    cluster: &cluster.name,
                    region: &cluster.region,
                    server: &access.endpoint,
                    ca_data: &access.ca_data,
                    command: &command,
                };
                let path = crate::kubeconfig::write_eks_in_files(&config, &entry)?;
                Ok(format!("Wrote {context} to {}", path.display()))
            },
        );
    }
    /// True when list shortcuts may act: nothing is typing, no dialog or popup is up.
    fn list_keys_free(&self, ctx: &egui::Context) -> bool {
        self.confirm.is_none()
            && !self.create_open
            && !self.settings_open
            && !ctx.wants_keyboard_input()
            && !ctx.memory(|m| m.any_popup_open())
    }
    /// Opens a row in the inspector, on `tab` when given, through the same flows the
    /// inspector's own tabs use.
    fn open_row(&mut self, value: Value, tab: Option<Tab>) {
        self.open_detail(value);
        match tab {
            Some(Tab::Logs) => {
                self.detail_tab = Tab::Logs;
                self.fetch_logs();
            }
            Some(Tab::Yaml) => {
                self.detail_tab = Tab::Yaml;
                self.fetch_yaml();
            }
            Some(tab) => self.detail_tab = tab,
            None => {}
        }
    }
    fn toolbar(&mut self, ui: &mut egui::Ui) {
        let filter_id = egui::Id::new("list-filter");
        if self.list_keys_free(ui.ctx())
            && ui.input(|i| i.modifiers.is_none() && i.key_pressed(egui::Key::Slash))
        {
            // Swallow the typed "/" so it does not land in the field it focuses.
            ui.ctx().input_mut(|i| {
                i.events
                    .retain(|e| !matches!(e, egui::Event::Text(t) if t == "/"))
            });
            ui.memory_mut(|m| m.request_focus(filter_id));
        }
        ui.add_space(14.);
        ui.horizontal(|ui| {
            ui.label(RichText::new(self.title()).font(display(22.)).color(INK));
            let (shown, all) = if self.page == Page::Forwards {
                (self.forwards.len(), self.forwards.len())
            } else {
                (self.visible.len(), self.rows.len())
            };
            let count = if shown == all {
                all.to_string()
            } else {
                format!("{shown} of {all}")
            };
            if self.page != Page::Overview {
                crate::theme::chip(ui, &count, INK_DIM);
            }
            if self.demo {
                crate::theme::chip(ui, "Demo data", WARN);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if crate::theme::primary_button(ui, "New resource").clicked() {
                    self.create_open = true
                }
                if ghost_icon_button(ui, "Refresh", false, paint_refresh).clicked() {
                    self.refresh()
                }
                if toggle_chip(ui, "Auto", self.auto_refresh)
                    .on_hover_text("Refresh automatically")
                    .clicked()
                {
                    self.auto_refresh = !self.auto_refresh;
                }
            });
        });
        ui.add_space(10.);
        // Forwards are not a kubectl list: no filter, namespace or list keys there.
        if self.page == Page::Forwards {
            return;
        }
        ui.horizontal(|ui| {
            let width = (ui.available_width() * 0.46).clamp(220., 380.);
            if filter_field(ui, filter_id, &mut self.search, width) {
                self.refilter();
            }
            let old = self.namespace.clone();
            let shown = RichText::new(&self.namespace).color(if self.namespace == ALL_NAMESPACES {
                INK_DIM
            } else {
                hue_for(&self.namespace)
            });
            egui::ComboBox::from_id_salt("namespaces")
                .selected_text(shown)
                .width(150.)
                .show_ui(ui, |ui| {
                    for ns in &self.namespaces {
                        ui.selectable_value(&mut self.namespace, ns.clone(), ns);
                    }
                });
            if old != self.namespace {
                if self.namespace != ALL_NAMESPACES {
                    self.helm_namespace = self.namespace.clone();
                }
                self.refresh()
            };
            ui.add_space(12.);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                key_hints(ui, self.page.resource() == "pods");
            });
        });
        ui.add_space(12.);
    }
    fn overview(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .id_salt("overview")
            .auto_shrink([false, false])
            .show(ui, |ui| self.overview_content(ui));
    }
    /// "Cluster pulse": health first as big calm numbers, then usage, then the pods.
    fn overview_content(&mut self, ui: &mut egui::Ui) {
        let total = self.rows.len();
        let running = self.rows.iter().filter(|r| r.status == "Running").count();
        let failing = self.rows.iter().filter(|r| is_failure(&r.status)).count();
        let unhealthy = self.rows.iter().filter(|r| !r.healthy).count();
        let pending = unhealthy.saturating_sub(failing);
        let other = total.saturating_sub(running + unhealthy);
        let nodes = self.usage.nodes.len();
        let cpu = {
            let p: Vec<f32> = self.usage.nodes.iter().filter_map(|n| n.cpu_pct).collect();
            (!p.is_empty()).then(|| p.iter().sum::<f32>() / p.len() as f32)
        };
        let healthy_share = if total == 0 {
            None
        } else {
            Some((total - unhealthy) as f32 / total as f32)
        };
        let attention_color = if failing > 0 {
            DANGER
        } else if unhealthy > 0 {
            WARN
        } else {
            OK
        };
        ui.add_space(4.);
        ui.columns(4, |cols| {
            pulse_tile(&mut cols[0], "Nodes", &nodes.to_string(), INK, |ui| {
                let caption = match cpu {
                    Some(c) => format!("{c:.0}% avg CPU"),
                    None if self.usage.loaded => "no usage reported".into(),
                    None => "reading usage…".into(),
                };
                let color = cpu.map_or(INK_FAINT, |c| {
                    if c < 65. {
                        BASIL
                    } else if c < 85. {
                        WARN
                    } else {
                        DANGER
                    }
                });
                tile_gauge(ui, cpu.unwrap_or(0.) / 100., color);
                tile_caption(ui, &caption);
            });
            pulse_tile(&mut cols[1], "Pods", &total.to_string(), INK, |ui| {
                phase_bar(
                    ui,
                    &[
                        (running, OK),
                        (pending, WARN),
                        (failing, DANGER),
                        (other, INFO),
                    ],
                );
                let mut parts = vec![format!("{running} running")];
                if pending > 0 {
                    parts.push(format!("{pending} pending"));
                }
                if failing > 0 {
                    parts.push(format!("{failing} failing"));
                }
                tile_caption(ui, &parts.join(" · "));
            });
            let share_text =
                healthy_share.map_or("—".to_owned(), |s| format!("{:.0}%", s * 100.));
            pulse_tile(&mut cols[2], "Healthy", &share_text, INK, |ui| {
                let color = match healthy_share {
                    Some(s) if s >= 0.999 => OK,
                    Some(s) if s >= 0.8 => WARN,
                    Some(_) => DANGER,
                    None => INK_FAINT,
                };
                tile_gauge(ui, healthy_share.unwrap_or(0.), color);
                tile_caption(ui, &format!("{} of {total} ready", total - unhealthy));
            });
            pulse_tile(
                &mut cols[3],
                "Attention",
                &unhealthy.to_string(),
                attention_color,
                |ui| {
                    tile_gauge(
                        ui,
                        if total == 0 {
                            0.
                        } else {
                            unhealthy as f32 / total as f32
                        },
                        attention_color,
                    );
                    tile_caption(
                        ui,
                        if unhealthy == 0 {
                            "all clear"
                        } else {
                            "pods not ready"
                        },
                    );
                },
            );
        });
        ui.add_space(10.);
        // The pods that need a look, straight from the loaded list.
        let mut picked = None;
        crate::theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Needs attention")
                        .font(display(14.))
                        .color(INK),
                );
                if unhealthy > 0 {
                    crate::theme::chip(ui, &unhealthy.to_string(), attention_color);
                }
            });
            ui.add_space(4.);
            let now = backend::now_secs();
            let mut shown = 0;
            for row in self.rows.iter().filter(|r| !r.healthy).take(5) {
                shown += 1;
                let (rect, response) = ui
                    .allocate_exact_size(egui::vec2(ui.available_width(), 30.), egui::Sense::CLICK);
                if ui.rect_contains_pointer(rect) {
                    ui.painter().rect_filled(rect, 6., RAISED);
                }
                let color = status_color(false, is_failure(&row.status), row.status == "—");
                let w = rect.width();
                in_cell(ui, cell_rect(rect, 8., 130.), |ui| {
                    crate::theme::pill(ui, &fit(ui, &row.status, 11.5, 100.), color);
                });
                let name_w = (w - 130. - 210.).max(80.);
                paint_text(
                    ui,
                    cell_rect(rect, 126., name_w),
                    &row.name,
                    FontId::proportional(13.),
                    INK,
                );
                if !row.namespace.is_empty() && w > 420. {
                    in_cell(ui, cell_rect(rect, w - 200., 140.), |ui| {
                        crate::theme::chip(
                            ui,
                            &fit(ui, &row.namespace, 11.5, 120.),
                            hue_for(&row.namespace),
                        );
                    });
                }
                let age = row
                    .created
                    .map_or("—".to_owned(), |t| rows::age(now.saturating_sub(t)));
                paint_text(
                    ui,
                    cell_rect(rect, w - 52., 48.),
                    &age,
                    FontId::monospace(11.5),
                    INK_FAINT,
                );
                if response
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked()
                {
                    picked = Some(row.value.clone());
                }
            }
            if shown == 0 {
                ui.horizontal(|ui| {
                    let (dot, _) = ui.allocate_exact_size(Vec2::splat(12.), egui::Sense::hover());
                    ui.painter()
                        .circle_filled(dot.center(), 4., OK.gamma_multiply(0.25));
                    ui.painter().circle_filled(dot.center(), 2.5, OK);
                    let text = if total == 0 {
                        "No pods loaded yet."
                    } else {
                        "Every pod is running and ready."
                    };
                    ui.label(RichText::new(text).color(INK_DIM));
                });
            } else if unhealthy > shown {
                ui.label(
                    RichText::new(format!("and {} more in the list below", unhealthy - shown))
                        .size(11.5)
                        .color(INK_FAINT),
                );
            }
        });
        if let Some(value) = picked {
            self.open_detail(value);
        }
        ui.add_space(22.);
        crate::metrics::show(ui, &self.usage);
        ui.add_space(24.);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Workloads").font(display(17.)).color(INK));
            ui.label(
                RichText::new("Pod health across the selected namespace")
                    .size(12.5)
                    .color(INK_DIM),
            );
        });
        ui.add_space(4.);
        self.resource_table(ui, Some(320.));
        ui.add_space(20.);
    }
    /// Virtualised list: only the rows in view are laid out, so thousands of rows stay smooth.
    /// `list_height` fixes the list height; `None` fills the space that is left.
    fn resource_table(&mut self, ui: &mut egui::Ui, list_height: Option<f32>) {
        let pods = self.page.resource() == "pods";
        let helm = self.page == Page::Helm;
        let namespaced = self.rows.iter().any(|r| !r.namespace.is_empty());
        let cols = table_columns(pods, helm, namespaced, ui.available_width());
        let height = list_height
            .unwrap_or_else(|| ui.available_height())
            .max(160.);
        let loading = self.jobs.running(JobKind::Resources) || self.jobs.running(JobKind::Helm);
        let noun = if helm {
            "releases"
        } else {
            self.page.resource()
        };
        if self.rows.is_empty() {
            if loading {
                table_header(ui, &cols, helm, self.sort);
                skeleton_rows(ui, &cols, height - 30.);
            } else {
                let body = if self.demo {
                    "Demo mode has no sample data for this view. Connect a cluster to load real data."
                } else {
                    "Nothing loaded yet. Pick a cluster, check the connection, then refresh."
                };
                if empty_state(
                    ui,
                    height,
                    paint_stack,
                    &format!("No {noun} here"),
                    body,
                    Some("Refresh"),
                ) {
                    self.refresh();
                }
            }
            return;
        }
        if let Some(key) = table_header(ui, &cols, helm, self.sort) {
            self.toggle_sort(key);
        }
        let n = self.visible.len();
        if n == 0 {
            let title = format!("No {noun} match “{}”", self.search.trim());
            if empty_state(
                ui,
                height - 30.,
                paint_search,
                &title,
                "Try a shorter filter, or another namespace.",
                Some("Clear filter"),
            ) {
                self.search.clear();
                self.refilter();
            }
            return;
        }

        // Keyboard: a cursor row moves with j/k or the arrows; Enter, l, s and y act on it.
        let cursor_id = egui::Id::new("list-cursor");
        let view_id = egui::Id::new("list-view");
        let selected = self.selected_id();
        let is_selected = |row: &Row| {
            selected
                .as_ref()
                .is_some_and(|(n, ns)| *n == row.name && *ns == row.namespace)
        };
        let mut cursor: Option<usize> = ui
            .data(|d| d.get_temp::<usize>(cursor_id))
            .filter(|&c| c < n);
        let mut moved = false;
        let mut picked: Option<(Value, Option<Tab>)> = None;
        if self.list_keys_free(ui.ctx()) {
            let (down, up, enter, logs, shell, yaml) = ui.input(|i| {
                let k = |key| i.modifiers.is_none() && i.key_pressed(key);
                (
                    k(egui::Key::J) || k(egui::Key::ArrowDown),
                    k(egui::Key::K) || k(egui::Key::ArrowUp),
                    k(egui::Key::Enter),
                    k(egui::Key::L),
                    k(egui::Key::S),
                    k(egui::Key::Y),
                )
            });
            if (down || up) && cursor.is_none() {
                // Start from the selected row when there is one.
                cursor = self
                    .visible
                    .iter()
                    .position(|&i| is_selected(&self.rows[i]))
                    .or(Some(0));
                moved = true;
            } else if let Some(c) = cursor {
                if down {
                    cursor = Some((c + 1).min(n - 1));
                    moved = true;
                }
                if up {
                    cursor = Some(c.saturating_sub(1));
                    moved = true;
                }
            }
            if let Some(c) = cursor {
                let value = || self.rows[self.visible[c]].value.clone();
                if enter {
                    picked = Some((value(), None));
                } else if logs && pods {
                    picked = Some((value(), Some(Tab::Logs)));
                } else if shell && pods {
                    picked = Some((value(), Some(Tab::Shell)));
                } else if yaml && !helm {
                    picked = Some((value(), Some(Tab::Yaml)));
                }
            }
        }
        let mut scroll = egui::ScrollArea::vertical()
            .id_salt("resources")
            .auto_shrink([false, false])
            .max_height(height - 30.);
        if let (true, Some(c)) = (moved, cursor) {
            let (offset, view) = ui
                .data(|d| d.get_temp::<(f32, f32)>(view_id))
                .unwrap_or((0., height));
            let top = c as f32 * ROW_H;
            if top < offset {
                scroll = scroll.vertical_scroll_offset(top);
            } else if top + ROW_H > offset + view {
                scroll = scroll.vertical_scroll_offset(top + ROW_H - view);
            }
        }
        let now = backend::now_secs();
        let base = ui.visuals().panel_fill;
        let output = scroll.show_rows(ui, ROW_H, n, |ui, range| {
            ui.spacing_mut().item_spacing.y = 0.;
            for pos in range {
                let index = self.visible[pos];
                let row = &self.rows[index];
                let (rect, response) = ui.allocate_exact_size(
                    egui::vec2(ui.available_width(), ROW_H),
                    egui::Sense::CLICK,
                );
                let hovered = ui.rect_contains_pointer(rect);
                let selected_row = is_selected(row);
                let at_cursor = cursor == Some(pos);
                let lift = ui.ctx().animate_bool_with_time(
                    egui::Id::new(("row-hover", index)),
                    hovered,
                    0.12,
                );
                let mut fill = crate::metrics::mix(base, SURFACE, lift);
                if selected_row {
                    fill = crate::metrics::mix(fill, BASIL, 0.07);
                }
                let painter = ui.painter();
                let band = rect.shrink2(egui::vec2(4., 1.));
                painter.hline(
                    rect.x_range().shrink(12.),
                    rect.bottom() - 0.5,
                    egui::Stroke::new(1.0_f32, LINE.gamma_multiply(0.7)),
                );
                if lift > 0. || selected_row {
                    painter.rect_filled(band, 6., fill);
                }
                if selected_row {
                    glow(painter, band, BASIL);
                    let edge = egui::Rect::from_min_size(
                        egui::pos2(band.left(), band.top() + 7.),
                        egui::vec2(3., band.height() - 14.),
                    );
                    painter.rect_filled(edge, 2., BASIL);
                } else if at_cursor {
                    painter.rect_stroke(
                        band,
                        6.,
                        egui::Stroke::new(1.0_f32, STROKE),
                        egui::StrokeKind::Inside,
                    );
                }
                for &(col, x, w) in &cols {
                    let cell = cell_rect(rect, x, w);
                    match col {
                        Col::Name => {
                            let name = if row.name.is_empty() {
                                "—"
                            } else {
                                &row.name
                            };
                            paint_text(ui, cell, name, FontId::proportional(13.5), INK);
                        }
                        Col::Namespace => {
                            if row.namespace.is_empty() {
                                paint_text(ui, cell, "—", FontId::proportional(12.), INK_FAINT);
                            } else {
                                in_cell(ui, cell, |ui| {
                                    let text = fit(ui, &row.namespace, 11.5, w - 16.);
                                    crate::theme::chip(ui, &text, hue_for(&row.namespace));
                                });
                            }
                        }
                        Col::Status => {
                            let color = status_color(
                                row.healthy,
                                is_failure(&row.status),
                                row.status == "—",
                            );
                            in_cell(ui, cell, |ui| {
                                crate::theme::pill(ui, &fit(ui, &row.status, 11.5, w - 32.), color);
                            });
                        }
                        Col::Ready => {
                            let (text, color) = ready_text(&row.extra);
                            paint_text(ui, cell, &text, FontId::monospace(12.), color);
                        }
                        Col::Restarts => {
                            let count = restarts(&row.value);
                            let color = match count {
                                0 => INK_FAINT,
                                1..=4 => WARN,
                                _ => DANGER,
                            };
                            paint_text(ui, cell, &count.to_string(), FontId::monospace(12.), color);
                        }
                        Col::Node => {
                            let node = if row.node.is_empty() {
                                "—"
                            } else {
                                &row.node
                            };
                            paint_text(ui, cell, node, FontId::proportional(12.5), INK_DIM);
                        }
                        Col::Details => {
                            paint_text(ui, cell, &row.extra, FontId::proportional(12.5), INK_DIM);
                        }
                        Col::Age => {
                            let text = row
                                .created
                                .map_or("—".to_owned(), |t| rows::age(now.saturating_sub(t)));
                            paint_text(ui, cell, &text, FontId::monospace(12.), INK_DIM);
                        }
                    }
                }
                // Quick actions float over the right of the row while it is hovered.
                let mut acted = false;
                if hovered || at_cursor {
                    let mut actions: Vec<(&str, Option<Tab>, bool, IconPainter)> = Vec::new();
                    if pods {
                        actions.push(("Logs  (l)", Some(Tab::Logs), false, paint_logs));
                        actions.push(("Shell  (s)", Some(Tab::Shell), false, paint_shell));
                    }
                    if !helm {
                        actions.push(("YAML  (y)", Some(Tab::Yaml), false, paint_yaml));
                    }
                    let delete = if helm {
                        "Uninstall… (confirm in Actions)"
                    } else {
                        "Delete… (confirm in Actions)"
                    };
                    actions.push((delete, Some(Tab::Actions), true, paint_bin));
                    let size = 26.;
                    let span = actions.len() as f32 * (size + 2.) + 10.;
                    let backdrop = egui::Rect::from_min_max(
                        egui::pos2(rect.right() - span - 4., band.top()),
                        band.right_bottom(),
                    );
                    fade_left(ui.painter(), backdrop, fill, 28.);
                    let mut x = rect.right() - 10. - size;
                    for (label, tab, danger, draw) in actions.into_iter().rev() {
                        let r = egui::Rect::from_center_size(
                            egui::pos2(x + size / 2., rect.center().y),
                            Vec2::splat(size),
                        );
                        let id = egui::Id::new(("row-action", index, label));
                        if ghost_icon_at(ui, r, id, label, danger, draw).clicked() {
                            picked = Some((row.value.clone(), tab));
                            cursor = Some(pos);
                            acted = true;
                        }
                        x -= size + 2.;
                    }
                }
                if !acted
                    && response
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                {
                    picked = Some((row.value.clone(), None));
                    cursor = Some(pos);
                }
            }
        });
        ui.data_mut(|d| {
            d.insert_temp(view_id, (output.state.offset.y, output.inner_rect.height()));
            match cursor {
                Some(c) => d.insert_temp(cursor_id, c),
                None => d.remove::<usize>(cursor_id),
            }
        });
        if let Some((value, tab)) = picked {
            self.open_row(value, tab);
        }
    }
    fn helm_ui(&mut self, ui: &mut egui::Ui) {
        crate::theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Install or upgrade")
                        .font(display(14.))
                        .color(INK),
                );
                crate::theme::chip(ui, "Helm", VIOLET);
            });
            ui.add_space(6.);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 6.;
                field_caption(ui, "Release");
                ui.add(egui::TextEdit::singleline(&mut self.helm_release).desired_width(130.));
                ui.add_space(6.);
                field_caption(ui, "Chart");
                ui.add(
                    egui::TextEdit::singleline(&mut self.helm_chart)
                        .hint_text("repo/chart or path")
                        .desired_width(170.),
                );
                ui.add_space(6.);
                field_caption(ui, "Namespace");
                ui.add(
                    egui::TextEdit::singleline(&mut self.helm_namespace)
                        .hint_text("required")
                        .desired_width(110.),
                );
                ui.add_space(6.);
                if crate::theme::primary_button(ui, "Install / upgrade…").clicked() {
                    self.helm_action("upgrade")
                }
            });
            egui::CollapsingHeader::new(
                RichText::new("Custom values (YAML)")
                    .size(12.5)
                    .color(INK_DIM),
            )
            .show(ui, |ui| {
                ui.add(
                    egui::TextEdit::multiline(&mut self.helm_values)
                        .font(egui::TextStyle::Monospace)
                        .desired_rows(5)
                        .desired_width(f32::INFINITY),
                );
            });
        });
        ui.add_space(12.);
        self.resource_table(ui, None);
    }
    fn forwards_ui(&mut self, ui: &mut egui::Ui) {
        ui.label(
            RichText::new("Forwards bind to 127.0.0.1 and stop when this app closes.")
                .size(12.5)
                .color(INK_DIM),
        );
        ui.add_space(8.);
        if self.forwards.is_empty() {
            empty_state(
                ui,
                ui.available_height().max(200.),
                paint_forward,
                "No port forwards",
                "Select a pod or service, then open Actions to forward a port.",
                None,
            );
            return;
        }
        let width = ui.available_width();
        let cols = [
            (8., 110.),
            (130., (width - 130. - 400.).max(120.)),
            (width - 270., 120.),
            (width - 140., 110.),
        ];
        let (head, _) = ui.allocate_exact_size(egui::vec2(width, 30.), egui::Sense::hover());
        for ((x, w), title) in cols.iter().zip(["Status", "Name", "Context", "Address"]) {
            ui.painter().galley(
                egui::pos2(head.left() + x, head.center().y - 6.),
                caps(ui, title, INK_FAINT),
                INK_FAINT,
            );
            let _ = w;
        }
        ui.painter().hline(
            head.x_range(),
            head.bottom() - 0.5,
            egui::Stroke::new(1.0_f32, LINE),
        );
        let mut stop = None;
        for (i, f) in self.forwards.iter_mut().enumerate() {
            let running = f.stream.running();
            let (rect, _) = ui.allocate_exact_size(egui::vec2(width, ROW_H), egui::Sense::hover());
            if ui.rect_contains_pointer(rect) {
                ui.painter()
                    .rect_filled(rect.shrink2(egui::vec2(4., 1.)), 6., SURFACE);
            }
            ui.painter().hline(
                rect.x_range().shrink(12.),
                rect.bottom() - 0.5,
                egui::Stroke::new(1.0_f32, LINE.gamma_multiply(0.7)),
            );
            in_cell(ui, cell_rect(rect, cols[0].0, cols[0].1), |ui| {
                crate::theme::pill(
                    ui,
                    if running { "Running" } else { "Stopped" },
                    if running { OK } else { DANGER },
                );
            });
            paint_text(
                ui,
                cell_rect(rect, cols[1].0, cols[1].1),
                &f.name,
                FontId::proportional(13.5),
                INK,
            );
            in_cell(ui, cell_rect(rect, cols[2].0, cols[2].1), |ui| {
                crate::theme::chip(ui, &fit(ui, &f.context, 11.5, 104.), hue_for(&f.context));
            });
            in_cell(ui, cell_rect(rect, cols[3].0, cols[3].1 - 34.), |ui| {
                ui.hyperlink_to(
                    RichText::new(&f.address).monospace().size(12.).color(BASIL),
                    &f.address,
                );
            });
            let r = egui::Rect::from_center_size(
                egui::pos2(rect.right() - 23., rect.center().y),
                Vec2::splat(26.),
            );
            if ghost_icon_at(
                ui,
                r,
                egui::Id::new(("stop-forward", i)),
                "Stop and remove",
                true,
                paint_stop,
            )
            .clicked()
            {
                stop = Some(i)
            }
            if !running {
                ui.add(
                    egui::Label::new(
                        RichText::new(f.stream.tail())
                            .monospace()
                            .size(11.)
                            .color(DANGER),
                    )
                    .wrap(),
                );
            }
        }
        if let Some(i) = stop {
            self.forwards.remove(i);
        }
    }
}

fn field_label(key: &str) -> String {
    let mut label = String::new();
    for (i, ch) in key.chars().enumerate() {
        if ch == '_' || ch == '-' {
            label.push(' ');
        } else {
            if ch.is_uppercase() && i > 0 {
                label.push(' ');
            }
            label.push(if i == 0 { ch.to_ascii_uppercase() } else { ch });
        }
    }
    label
}
pub(crate) fn resource_fields(ui: &mut egui::Ui, value: &Value) {
    match value {
        Value::Object(fields) => {
            for (key, value) in fields {
                ui.push_id(key, |ui| {
                    resource_field(ui, &field_label(key), value);
                });
            }
        }
        Value::Array(items) => {
            for (i, value) in items.iter().enumerate() {
                let title = value
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("Item {}", i + 1));
                ui.push_id(i, |ui| {
                    resource_field(ui, &title, value);
                });
            }
        }
        _ => {
            ui.label(
                value
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| value.to_string()),
            );
        }
    }
}
fn resource_field(ui: &mut egui::Ui, label: &str, value: &Value) {
    if value.is_object() || value.is_array() {
        let count = value
            .as_object()
            .map(|v| v.len())
            .or_else(|| value.as_array().map(|v| v.len()))
            .unwrap_or(0);
        egui::CollapsingHeader::new(format!("{label}  ·  {count}"))
            .default_open(count <= 50)
            .show(ui, |ui| resource_fields(ui, value));
    } else {
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(format!("{label}: ")).color(MUTED));
            let text = match value {
                Value::Bool(true) => "Yes".into(),
                Value::Bool(false) => "No".into(),
                Value::Null => "—".into(),
                Value::String(s) if s.is_empty() => "(empty)".into(),
                Value::String(s) => s.clone(),
                _ => value.to_string(),
            };
            ui.label(text);
        });
    }
}

/// Folder titles are stored in capitals; show them in sentence case.
pub(crate) fn group_title(group: &str) -> String {
    let mut chars = group.chars();
    match chars.next() {
        Some(first) => first.to_string() + &chars.as_str().to_lowercase(),
        None => String::new(),
    }
}

// ---- List language: table layout, cells, states ------------------------------------------

/// A column of the resource table.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Col {
    Name,
    Namespace,
    Status,
    Ready,
    Restarts,
    Node,
    Details,
    Age,
}
impl Col {
    fn title(self, helm: bool) -> &'static str {
        match self {
            Col::Name => "Name",
            Col::Namespace => "Namespace",
            Col::Status => "Status",
            Col::Ready => "Ready",
            Col::Restarts => "Restarts",
            Col::Node => "Node",
            Col::Details if helm => "Chart",
            Col::Details => "Kind",
            Col::Age => "Age",
        }
    }
    fn sort_key(self) -> Option<SortKey> {
        match self {
            Col::Name => Some(SortKey::Name),
            Col::Namespace => Some(SortKey::Namespace),
            Col::Status => Some(SortKey::Status),
            Col::Ready | Col::Details => Some(SortKey::Details),
            Col::Node => Some(SortKey::Node),
            Col::Age => Some(SortKey::Age),
            Col::Restarts => None,
        }
    }
}
const TABLE_PAD: f32 = 18.;
const TABLE_GAP: f32 = 14.;
/// Columns as (column, x from the row's left, width). The name takes what is left; the
/// least important columns go first when the window is narrow.
fn table_columns(pods: bool, helm: bool, namespaced: bool, width: f32) -> Vec<(Col, f32, f32)> {
    let mut fixed: Vec<(Col, f32)> = Vec::new();
    if namespaced {
        fixed.push((Col::Namespace, 128.));
    }
    fixed.push((Col::Status, 124.));
    if pods {
        fixed.extend([(Col::Ready, 50.), (Col::Restarts, 64.), (Col::Node, 128.)]);
    } else {
        fixed.push((Col::Details, 140.));
    }
    if !helm {
        fixed.push((Col::Age, 52.));
    }
    let used =
        |f: &[(Col, f32)]| TABLE_PAD * 2. + f.iter().map(|(_, w)| w + TABLE_GAP).sum::<f32>();
    for drop in [Col::Node, Col::Restarts, Col::Details, Col::Namespace] {
        if used(&fixed) + 180. > width {
            fixed.retain(|(c, _)| *c != drop);
        }
    }
    let name = (width - used(&fixed)).max(120.);
    let mut x = TABLE_PAD;
    let mut out = vec![(Col::Name, x, name)];
    x += name + TABLE_GAP;
    for (col, w) in fixed {
        out.push((col, x, w));
        x += w + TABLE_GAP;
    }
    out
}
/// Small widely spaced capitals, for column heads.
fn caps(ui: &egui::Ui, text: &str, color: Color32) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::default();
    job.append(
        &text.to_uppercase(),
        0.,
        egui::TextFormat {
            font_id: FontId::proportional(10.),
            color,
            extra_letter_spacing: 1.,
            ..Default::default()
        },
    );
    ui.fonts(|f| f.layout_job(job))
}
/// The sticky head of the table. Returns the column clicked to sort by.
fn table_header(
    ui: &mut egui::Ui,
    cols: &[(Col, f32, f32)],
    helm: bool,
    sort: Option<(SortKey, bool)>,
) -> Option<SortKey> {
    let (rect, _) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 30.), egui::Sense::hover());
    ui.painter().hline(
        rect.x_range(),
        rect.bottom() - 0.5,
        egui::Stroke::new(1.0_f32, LINE),
    );
    let mut clicked = None;
    for &(col, x, w) in cols {
        let cell = cell_rect(rect, x, w);
        let title = col.title(helm);
        let Some(key) = col.sort_key() else {
            let galley = caps(ui, title, INK_FAINT);
            let pos = egui::pos2(cell.left(), cell.center().y - galley.size().y / 2.);
            ui.painter().galley(pos, galley, INK_FAINT);
            continue;
        };
        let active = sort.filter(|(k, _)| *k == key);
        let response = ui
            .interact(
                cell,
                egui::Id::new(("sort-head", title)),
                egui::Sense::CLICK,
            )
            .on_hover_text("Sort")
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        let color = if active.is_some() {
            INK
        } else if response.hovered() {
            INK_DIM
        } else {
            INK_FAINT
        };
        let galley = caps(ui, title, color);
        let size = galley.size();
        let pos = egui::pos2(cell.left(), cell.center().y - size.y / 2.);
        ui.painter().galley(pos, galley, color);
        if let Some((_, ascending)) = active {
            let c = egui::pos2(pos.x + size.x + 8., cell.center().y);
            paint_chevron(ui.painter(), c, ascending, BASIL);
        }
        if response.clicked() {
            clicked = Some(key);
        }
    }
    clicked
}
/// Placeholder rows while the first answer is on its way.
fn skeleton_rows(ui: &mut egui::Ui, cols: &[(Col, f32, f32)], height: f32) {
    let count = ((height / ROW_H) as usize).clamp(3, 9);
    for i in 0..count {
        let (rect, _) = ui.allocate_exact_size(
            egui::vec2(ui.available_width(), ROW_H),
            egui::Sense::hover(),
        );
        let fade = 1. - i as f32 / count as f32;
        let color = crate::metrics::mix(ui.visuals().panel_fill, RAISED, 0.35 + 0.65 * fade);
        for (j, &(_, x, w)) in cols.iter().enumerate() {
            let share = [0.62, 0.8, 0.7, 0.5, 0.9][(i + j) % 5];
            let bar = egui::Rect::from_min_size(
                egui::pos2(rect.left() + x, rect.center().y - 4.),
                egui::vec2((w * share).max(18.), 8.),
            );
            ui.painter().rect_filled(bar, 4., color);
        }
        ui.painter().hline(
            rect.x_range().shrink(12.),
            rect.bottom() - 0.5,
            egui::Stroke::new(1.0_f32, LINE.gamma_multiply(0.5)),
        );
    }
}
/// A calm, centred placeholder: rings around an icon, a title and one line of help.
/// Returns true when its optional button was clicked.
fn empty_state(
    ui: &mut egui::Ui,
    height: f32,
    icon: IconPainter,
    title: &str,
    body: &str,
    button: Option<&str>,
) -> bool {
    let (rect, _) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), height.max(200.)),
        egui::Sense::hover(),
    );
    let center = egui::pos2(
        rect.center().x,
        rect.top() + (rect.height() * 0.36).clamp(70., 150.),
    );
    let p = ui.painter();
    p.circle_stroke(
        center,
        58.,
        egui::Stroke::new(1.0_f32, LINE.gamma_multiply(0.6)),
    );
    p.circle_stroke(center, 44., egui::Stroke::new(1.0_f32, LINE));
    p.circle_filled(center, 31., SURFACE);
    p.circle_filled(center, 31., BASIL.gamma_multiply(0.04));
    icon(
        p,
        egui::Rect::from_center_size(center, Vec2::splat(24.)),
        INK_DIM,
    );
    p.text(
        center + egui::vec2(0., 78.),
        egui::Align2::CENTER_CENTER,
        title,
        display(16.),
        INK,
    );
    let mut job = egui::text::LayoutJob::simple(
        body.to_owned(),
        FontId::proportional(12.5),
        INK_DIM,
        (rect.width() - 48.).min(400.),
    );
    job.halign = egui::Align::Center;
    let galley = p.layout_job(job);
    let top = center + egui::vec2(0., 94.);
    let bottom = top.y + galley.size().y;
    p.galley(top, galley, INK_DIM);
    let Some(label) = button else { return false };
    let area =
        egui::Rect::from_center_size(egui::pos2(center.x, bottom + 26.), egui::vec2(220., 30.));
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(area)
            .layout(egui::Layout::top_down(egui::Align::Center)),
    );
    crate::theme::ghost_button(&mut child, RichText::new(label).color(BASIL)).clicked()
}
fn cell_rect(row: egui::Rect, x: f32, w: f32) -> egui::Rect {
    egui::Rect::from_min_size(
        egui::pos2(row.left() + x, row.top()),
        egui::vec2(w.max(0.), row.height()),
    )
}
/// Lays a widget out inside `cell`, clipped to it, without taking space in `ui`.
fn in_cell(ui: &mut egui::Ui, cell: egui::Rect, add: impl FnOnce(&mut egui::Ui)) {
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(cell)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    child.set_clip_rect(cell.intersect(ui.clip_rect()));
    add(&mut child);
}
/// One line of text, vertically centred in `cell` and cut with an ellipsis to fit.
fn paint_text(ui: &egui::Ui, cell: egui::Rect, text: &str, font: FontId, color: Color32) {
    let text = fit_font(ui, text, &font, cell.width());
    ui.painter().text(
        cell.left_center(),
        egui::Align2::LEFT_CENTER,
        text,
        font,
        color,
    );
}
fn fit(ui: &egui::Ui, text: &str, size: f32, width: f32) -> String {
    fit_font(ui, text, &FontId::proportional(size), width)
}
/// `text`, or as much of it as fits `width` followed by "…".
fn fit_font(ui: &egui::Ui, text: &str, font: &FontId, width: f32) -> String {
    let measure =
        |s: &str| ui.fonts(|f| f.layout_no_wrap(s.to_owned(), font.clone(), INK).size().x);
    if measure(text) <= width {
        return text.to_owned();
    }
    let chars: Vec<char> = text.chars().collect();
    let (mut lo, mut hi) = (0, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let candidate: String = chars[..mid].iter().collect::<String>() + "…";
        if measure(&candidate) <= width {
            lo = mid
        } else {
            hi = mid - 1
        }
    }
    chars[..lo].iter().collect::<String>() + "…"
}
/// `2 / 3 ready` as `2/3`, amber while not every container is ready.
fn ready_text(extra: &str) -> (String, Color32) {
    let mut parts = extra.trim_end_matches(" ready").split(" / ");
    match (
        parts.next().and_then(|a| a.parse::<u32>().ok()),
        parts.next().and_then(|b| b.parse::<u32>().ok()),
    ) {
        (Some(a), Some(b)) => (format!("{a}/{b}"), if a < b { WARN } else { INK_DIM }),
        _ => ("—".into(), INK_FAINT),
    }
}
/// Restarts summed over a pod's containers.
fn restarts(pod: &Value) -> u64 {
    pod.pointer("/status/containerStatuses")
        .and_then(Value::as_array)
        .map_or(0, |items| {
            items
                .iter()
                .filter_map(|c| c["restartCount"].as_u64())
                .sum()
        })
}
/// A soft wash of `color` from the left edge of `rect`, fading out to the right.
fn glow(painter: &egui::Painter, rect: egui::Rect, color: Color32) {
    let right = (rect.left() + 140.).min(rect.right());
    let mut mesh = egui::Mesh::default();
    let strong = color.gamma_multiply(0.10);
    mesh.colored_vertex(rect.left_top(), strong);
    mesh.colored_vertex(egui::pos2(right, rect.top()), Color32::TRANSPARENT);
    mesh.colored_vertex(egui::pos2(right, rect.bottom()), Color32::TRANSPARENT);
    mesh.colored_vertex(rect.left_bottom(), strong);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    painter.add(mesh);
}
/// Fills `rect` with `color`, fading in over its first `fade` points, so row actions can sit
/// over the row's text without a hard edge.
fn fade_left(painter: &egui::Painter, rect: egui::Rect, color: Color32, fade: f32) {
    let solid = egui::Rect::from_min_max(egui::pos2(rect.left() + fade, rect.top()), rect.max);
    painter.rect_filled(
        solid,
        egui::CornerRadius {
            nw: 0,
            sw: 0,
            ne: 6,
            se: 6,
        },
        color,
    );
    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(rect.left_top(), Color32::TRANSPARENT);
    mesh.colored_vertex(solid.left_top(), color);
    mesh.colored_vertex(solid.left_bottom(), color);
    mesh.colored_vertex(rect.left_bottom(), Color32::TRANSPARENT);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    painter.add(mesh);
}
type IconPainter = fn(&egui::Painter, egui::Rect, Color32);
/// A ghost icon button at a fixed place: no fill until hovered.
fn ghost_icon_at(
    ui: &mut egui::Ui,
    rect: egui::Rect,
    id: egui::Id,
    label: &str,
    danger: bool,
    draw: impl FnOnce(&egui::Painter, egui::Rect, Color32),
) -> egui::Response {
    let response = ui.interact(rect, id, egui::Sense::click());
    let hot = response.hovered();
    let color = match (hot, danger) {
        (true, true) => DANGER,
        (true, false) => INK,
        _ => INK_DIM,
    };
    if hot {
        let fill = if danger {
            DANGER.gamma_multiply(0.14)
        } else {
            FLOAT
        };
        ui.painter().rect_filled(rect, 6., fill);
    }
    draw(ui.painter(), rect.shrink(rect.width() * 0.27), color);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, label));
    response
        .on_hover_text(label)
        .on_hover_cursor(egui::CursorIcon::PointingHand)
}
fn ghost_icon_button(
    ui: &mut egui::Ui,
    label: &str,
    danger: bool,
    draw: impl FnOnce(&egui::Painter, egui::Rect, Color32),
) -> egui::Response {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(28.), egui::Sense::hover());
    let id = ui.id().with(("ghost-icon", label));
    ghost_icon_at(ui, rect, id, label, danger, draw)
}
/// A quiet on/off chip: a dot that lights basil when on.
fn toggle_chip(ui: &mut egui::Ui, label: &str, on: bool) -> egui::Response {
    let galley = ui.painter().layout_no_wrap(
        label.to_owned(),
        FontId::proportional(12.5),
        if on { INK } else { INK_DIM },
    );
    let size = egui::vec2(galley.size().x + 30., 28.);
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    let p = ui.painter();
    if response.hovered() {
        p.rect_filled(rect, 6., FLOAT);
    }
    let dot = egui::pos2(rect.left() + 12., rect.center().y);
    if on {
        p.circle_filled(dot, 6., BASIL.gamma_multiply(0.18));
        p.circle_filled(dot, 3.5, BASIL);
    } else {
        p.circle_stroke(dot, 3.5, egui::Stroke::new(1.2_f32, INK_FAINT));
    }
    p.galley(
        egui::pos2(rect.left() + 22., rect.center().y - galley.size().y / 2.),
        galley,
        INK,
    );
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}
/// The list filter: a soft field with a search icon, a `/` hint and a clear button.
/// Returns true when the text changed.
fn filter_field(ui: &mut egui::Ui, id: egui::Id, text: &mut String, width: f32) -> bool {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 32.), egui::Sense::hover());
    let focused = ui.memory(|m| m.has_focus(id));
    let stroke = if focused {
        BASIL.gamma_multiply(0.55)
    } else {
        LINE
    };
    ui.painter().rect(
        rect,
        8.,
        SURFACE,
        egui::Stroke::new(1.0_f32, stroke),
        egui::StrokeKind::Inside,
    );
    paint_search(
        ui.painter(),
        egui::Rect::from_center_size(
            egui::pos2(rect.left() + 17., rect.center().y),
            Vec2::splat(13.),
        ),
        if focused { BASIL } else { INK_FAINT },
    );
    let field = egui::Rect::from_min_max(
        egui::pos2(rect.left() + 32., rect.top()),
        egui::pos2(rect.right() - 34., rect.bottom()),
    );
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(field)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    let response = child.add(
        egui::TextEdit::singleline(text)
            .id(id)
            .frame(false)
            .hint_text(RichText::new("Filter name, status, label").color(INK_FAINT))
            .desired_width(field.width()),
    );
    let mut changed = response.changed();
    // Leaving the field with Enter, Escape or ↓ hands the keys back to the list.
    if response.has_focus() && ui.input(|i| i.key_pressed(egui::Key::ArrowDown)) {
        response.surrender_focus();
    }
    let slot = egui::Rect::from_center_size(
        egui::pos2(rect.right() - 17., rect.center().y),
        Vec2::splat(22.),
    );
    if !text.is_empty() {
        if ghost_icon_at(
            ui,
            slot,
            id.with("clear"),
            "Clear filter",
            false,
            paint_close,
        )
        .clicked()
        {
            text.clear();
            changed = true;
        }
    } else if !focused {
        let mut hint = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(slot.expand2(egui::vec2(4., 0.)))
                .layout(egui::Layout::centered_and_justified(
                    egui::Direction::LeftToRight,
                )),
        );
        crate::theme::kbd(&mut hint, "/");
    }
    changed
}
/// Keyboard hints for the list, as many as fit, most useful first.
fn key_hints(ui: &mut egui::Ui, pods: bool) {
    let mut hints = vec![("j k", "move"), ("enter", "open")];
    if pods {
        hints.extend([("l", "logs"), ("s", "shell")]);
    }
    hints.push(("y", "yaml"));
    let mut room = ui.available_width() - 24.;
    let mut keep = Vec::new();
    for (key, what) in hints {
        let need = 22. + key.len() as f32 * 7. + what.len() as f32 * 6.;
        if need > room {
            break;
        }
        room -= need;
        keep.push((key, what));
    }
    // Laid out right to left, so the last kept hint is drawn first.
    for (key, what) in keep.into_iter().rev() {
        ui.label(RichText::new(what).size(11.).color(INK_FAINT));
        crate::theme::kbd(ui, key);
        ui.add_space(6.);
    }
}
/// A tile of the cluster pulse: a label, one big number, then `detail` (gauge and caption).
fn pulse_tile(
    ui: &mut egui::Ui,
    label: &str,
    value: &str,
    color: Color32,
    detail: impl FnOnce(&mut egui::Ui),
) {
    crate::theme::card().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 6.;
        crate::theme::eyebrow(ui, label);
        ui.label(RichText::new(value).font(display(30.)).color(color));
        detail(ui);
    });
}
fn tile_gauge(ui: &mut egui::Ui, fraction: f32, color: Color32) {
    let (rect, _) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 5.), egui::Sense::hover());
    crate::metrics::thin_gauge(ui.painter(), rect, fraction, color);
}
fn tile_caption(ui: &mut egui::Ui, text: &str) {
    ui.add(egui::Label::new(RichText::new(text).size(11.5).color(INK_DIM)).truncate());
}
/// Pods by phase as one thin bar of rounded segments.
fn phase_bar(ui: &mut egui::Ui, parts: &[(usize, Color32)]) {
    let (rect, _) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 5.), egui::Sense::hover());
    let total: usize = parts.iter().map(|(n, _)| n).sum();
    let p = ui.painter();
    if total == 0 {
        p.rect_filled(rect, 2.5, RAISED);
        return;
    }
    let shown: Vec<_> = parts.iter().filter(|(n, _)| *n > 0).collect();
    let gaps = (shown.len() - 1) as f32 * 3.;
    let mut x = rect.left();
    for (n, color) in shown {
        let w = ((rect.width() - gaps) * *n as f32 / total as f32).max(5.);
        p.rect_filled(
            egui::Rect::from_min_size(egui::pos2(x, rect.top()), egui::vec2(w, rect.height())),
            2.5,
            *color,
        );
        x += w + 3.;
    }
}
fn field_caption(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).size(12.).color(INK_FAINT));
}
/// Page content with side margins and a comfortable maximum width.
fn page_body(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    // Inside a scroll area the room to the right is unbounded; the visible width is what counts.
    let width = (ui.clip_rect().right() - ui.cursor().left() - 24.).clamp(320., 900.);
    egui::Frame::NONE
        .inner_margin(egui::Margin::symmetric(8, 0))
        .show(ui, |ui| {
            ui.set_width(width);
            add(ui);
        });
}
/// Live dot: basil with a halo when connected, a hollow ring otherwise.
fn health_dot(ui: &mut egui::Ui, live: bool) {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(16.), egui::Sense::hover());
    let p = ui.painter();
    if live {
        p.circle_filled(rect.center(), 7., BASIL.gamma_multiply(0.16));
        p.circle_filled(rect.center(), 4., BASIL);
    } else {
        p.circle_stroke(rect.center(), 4., egui::Stroke::new(1.3_f32, INK_FAINT));
    }
    response.on_hover_text(if live {
        "Current context"
    } else {
        "Not the current context"
    });
}
/// A short provider name guessed from the context name, for the cluster card badge.
fn provider(context: &str, aws: bool) -> &'static str {
    let c = context.to_lowercase();
    if aws || c.starts_with("arn:aws") || c.contains("eks") {
        "EKS"
    } else if c.starts_with("gke_") {
        "GKE"
    } else if c.contains("aks") || c.contains("azure") {
        "AKS"
    } else if [
        "kind-",
        "minikube",
        "docker-desktop",
        "k3d-",
        "orbstack",
        "rancher-desktop",
        "colima",
    ]
    .iter()
    .any(|local| c.starts_with(local))
    {
        "Local"
    } else if c.contains("openshift") {
        "OpenShift"
    } else {
        "Kubernetes"
    }
}

// ---- Painted icons --------------------------------------------------------------------

fn stroke(color: Color32) -> egui::Stroke {
    egui::Stroke::new(1.4_f32, color)
}
/// A small upward or downward chevron centred on `c`.
fn paint_chevron(painter: &egui::Painter, c: egui::Pos2, up: bool, color: Color32) {
    let dy = if up { 1.8 } else { -1.8 };
    painter.add(egui::Shape::line(
        vec![
            c + egui::vec2(-3.5, dy),
            c + egui::vec2(0., -dy),
            c + egui::vec2(3.5, dy),
        ],
        egui::Stroke::new(1.5_f32, color),
    ));
}
/// A magnifier: lens and handle.
fn paint_search(painter: &egui::Painter, rect: egui::Rect, color: Color32) {
    let r = rect.width() * 0.34;
    let c = rect.left_top() + egui::vec2(r + 0.5, r + 0.5);
    painter.circle_stroke(c, r, stroke(color));
    let d = r * std::f32::consts::FRAC_1_SQRT_2;
    painter.line_segment(
        [c + egui::vec2(d, d), rect.right_bottom()],
        egui::Stroke::new(1.6_f32, color),
    );
}
/// Lines of text of varied length.
fn paint_logs(painter: &egui::Painter, rect: egui::Rect, color: Color32) {
    for (i, share) in [1., 0.62, 0.86, 0.48].into_iter().enumerate() {
        let y = rect.top() + 1. + i as f32 * (rect.height() - 2.) / 3.;
        painter.line_segment(
            [
                egui::pos2(rect.left(), y),
                egui::pos2(rect.left() + rect.width() * share, y),
            ],
            stroke(color),
        );
    }
}
/// A prompt: `>_`.
fn paint_shell(painter: &egui::Painter, rect: egui::Rect, color: Color32) {
    let (l, t, h) = (rect.left(), rect.top(), rect.height());
    painter.add(egui::Shape::line(
        vec![
            egui::pos2(l, t + 1.),
            egui::pos2(l + h * 0.42, t + h * 0.45),
            egui::pos2(l, t + h * 0.9 - 1.),
        ],
        stroke(color),
    ));
    painter.line_segment(
        [
            egui::pos2(l + h * 0.55, rect.bottom() - 0.5),
            egui::pos2(rect.right(), rect.bottom() - 0.5),
        ],
        stroke(color),
    );
}
/// Curly braces: `{ }`.
fn paint_yaml(painter: &egui::Painter, rect: egui::Rect, color: Color32) {
    let (t, b, m, h) = (rect.top(), rect.bottom(), rect.center().y, rect.height());
    for (edge, dir) in [
        (rect.left() + rect.width() * 0.3, -1.),
        (rect.right() - rect.width() * 0.3, 1.),
    ] {
        let x = edge;
        let points = vec![
            egui::pos2(x - dir * 1.5, t),
            egui::pos2(x, t + h * 0.12),
            egui::pos2(x, m - h * 0.12),
            egui::pos2(x + dir * 3., m),
            egui::pos2(x, m + h * 0.12),
            egui::pos2(x, b - h * 0.12),
            egui::pos2(x - dir * 1.5, b),
        ];
        painter.add(egui::Shape::line(points, stroke(color)));
    }
}
/// Two arrows chasing each other round a circle.
fn paint_refresh(painter: &egui::Painter, rect: egui::Rect, color: Color32) {
    let c = rect.center();
    let r = rect.width() * 0.46;
    for start in [200f32, 20.] {
        let points: Vec<egui::Pos2> = (0..=12)
            .map(|i| {
                let a = (start + 130. * i as f32 / 12.).to_radians();
                c + egui::vec2(a.cos(), a.sin()) * r
            })
            .collect();
        let tip = points[points.len() - 1];
        let a = (start + 130.).to_radians();
        let along = egui::vec2(-a.sin(), a.cos());
        let out = egui::vec2(a.cos(), a.sin());
        painter.add(egui::Shape::line(points, stroke(color)));
        painter.add(egui::Shape::line(
            vec![
                tip - along * 3. + out * 2.6,
                tip,
                tip - along * 3. - out * 2.6,
            ],
            stroke(color),
        ));
    }
}
/// Three stacked layers, for "nothing here yet".
fn paint_stack(painter: &egui::Painter, rect: egui::Rect, color: Color32) {
    let (c, w, h) = (rect.center(), rect.width() / 2., rect.height() * 0.22);
    for dy in [-h * 1.1, 0., h * 1.1] {
        let m = c + egui::vec2(0., dy);
        painter.add(egui::Shape::closed_line(
            vec![
                m + egui::vec2(0., -h),
                m + egui::vec2(w, 0.),
                m + egui::vec2(0., h),
                m + egui::vec2(-w, 0.),
            ],
            stroke(color),
        ));
    }
}
/// Two opposed arrows, for port forwards.
fn paint_forward(painter: &egui::Painter, rect: egui::Rect, color: Color32) {
    let (l, r) = (rect.left(), rect.right());
    for (y, from, to) in [
        (rect.top() + rect.height() * 0.3, l, r),
        (rect.bottom() - rect.height() * 0.3, r, l),
    ] {
        painter.line_segment([egui::pos2(from, y), egui::pos2(to, y)], stroke(color));
        let back = if to > from { -4. } else { 4. };
        painter.add(egui::Shape::line(
            vec![
                egui::pos2(to + back, y - 4.),
                egui::pos2(to, y),
                egui::pos2(to + back, y + 4.),
            ],
            stroke(color),
        ));
    }
}
/// A rounded square, for stop.
fn paint_stop(painter: &egui::Painter, rect: egui::Rect, color: Color32) {
    painter.rect_stroke(rect.shrink(1.), 2., stroke(color), egui::StrokeKind::Inside);
}
/// A small cross.
fn paint_close(painter: &egui::Painter, rect: egui::Rect, color: Color32) {
    let r = rect.shrink(rect.width() * 0.1);
    painter.line_segment([r.left_top(), r.right_bottom()], stroke(color));
    painter.line_segment([r.right_top(), r.left_bottom()], stroke(color));
}
/// A five-pointed star, filled for favourites.
fn paint_star(painter: &egui::Painter, rect: egui::Rect, color: Color32, filled: bool) {
    let c = rect.center() + egui::vec2(0., 0.5);
    let outer = rect.width() * 0.56;
    let points: Vec<egui::Pos2> = (0..10)
        .map(|i| {
            let r = if i % 2 == 0 { outer } else { outer * 0.45 };
            let a = (-90. + 36. * i as f32).to_radians();
            c + egui::vec2(a.cos(), a.sin()) * r
        })
        .collect();
    if filled {
        // The star is star-shaped around its centre, so a fan from there fills it.
        let mut mesh = egui::Mesh::default();
        mesh.colored_vertex(c, color);
        for &p in &points {
            mesh.colored_vertex(p, color);
        }
        for i in 0..10u32 {
            mesh.add_triangle(0, 1 + i, 1 + (i + 1) % 10);
        }
        painter.add(mesh);
    }
    painter.add(egui::Shape::closed_line(
        points,
        egui::Stroke::new(1.3_f32, color),
    ));
}

#[cfg(test)]
mod tests {
    use super::*;
    fn key(key: egui::Key) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }
    }
    fn frame(ctx: &egui::Context, app: &mut App, events: Vec<egui::Event>) {
        let _ = ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(960., 640.),
                )),
                events,
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| app.central(ui));
            },
        );
    }
    #[test]
    fn list_keys_move_the_cursor_and_open_the_row_on_a_tab() {
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let mut app = App::default();
        app.demo = true;
        app.page = Page::Resource("pods");
        app.set_rows(demo("pods"), false);
        frame(&ctx, &mut app, vec![]);
        frame(&ctx, &mut app, vec![key(egui::Key::J)]);
        frame(&ctx, &mut app, vec![key(egui::Key::ArrowDown)]);
        frame(&ctx, &mut app, vec![key(egui::Key::Y)]);
        let second = app.rows[app.visible[1]].name.clone();
        assert_eq!(app.selected_id().map(|(name, _)| name), Some(second));
        assert!(app.detail_tab == Tab::Yaml);
        frame(&ctx, &mut app, vec![key(egui::Key::K), key(egui::Key::L)]);
        let first = app.rows[app.visible[0]].name.clone();
        assert_eq!(app.selected_id().map(|(name, _)| name), Some(first));
        assert!(app.detail_tab == Tab::Logs);
    }
    #[test]
    fn slash_focuses_the_filter_without_typing_into_it() {
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let mut app = App::default();
        app.demo = true;
        app.page = Page::Resource("pods");
        app.set_rows(demo("pods"), false);
        frame(&ctx, &mut app, vec![]);
        frame(
            &ctx,
            &mut app,
            vec![key(egui::Key::Slash), egui::Event::Text("/".into())],
        );
        assert!(ctx.memory(|m| m.has_focus(egui::Id::new("list-filter"))));
        assert!(app.search.is_empty());
        // While typing, list keys are text.
        frame(
            &ctx,
            &mut app,
            vec![key(egui::Key::J), egui::Event::Text("j".into())],
        );
        assert_eq!(app.search, "j");
        assert!(app.selected.is_none());
    }
    #[test]
    fn narrow_tables_drop_minor_columns_before_squeezing_the_name() {
        let wide = table_columns(true, false, true, 1200.);
        assert_eq!(wide.len(), 7);
        let narrow = table_columns(true, false, true, 560.);
        assert!(narrow.iter().all(|(c, _, _)| *c != Col::Node));
        assert!(narrow[0].2 >= 120.);
        let (_, x, w) = narrow[narrow.len() - 1];
        assert!(x + w + TABLE_PAD <= 560. + 0.5);
    }
    #[test]
    fn ready_and_restarts_read_container_status() {
        assert_eq!(ready_text("1 / 2 ready"), ("1/2".to_owned(), WARN));
        assert_eq!(ready_text("Deployment").0, "—");
        let pod = serde_json::json!({"status":{"containerStatuses":[{"restartCount":2},{"restartCount":3}]}});
        assert_eq!(restarts(&pod), 5);
    }
}
