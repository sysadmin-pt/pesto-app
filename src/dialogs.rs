//! The docked resource inspector and the small desktop dialogs (settings, create, confirm).
use super::*;
use crate::command::split_args;
use eframe::egui::{CornerRadius, Margin, RichText, Sense, Stroke};

fn container_picker(
    ui: &mut egui::Ui,
    id: &str,
    current: &mut String,
    names: &[String],
    allow_all: bool,
) {
    let shown = if current.is_empty() {
        "(default)"
    } else {
        current.as_str()
    };
    egui::ComboBox::from_id_salt(id)
        .selected_text(shown)
        .show_ui(ui, |ui| {
            if allow_all {
                ui.selectable_value(current, ALL_CONTAINERS.to_owned(), ALL_CONTAINERS);
            }
            for name in names {
                ui.selectable_value(current, name.clone(), name);
            }
        });
}

/// Short summary of the resources a manifest will apply, for the confirmation dialog.
fn manifest_note(list: &[String]) -> String {
    let shown: Vec<&str> = list.iter().take(4).map(String::as_str).collect();
    let more = list.len().saturating_sub(shown.len());
    if more == 0 {
        format!("Applies: {}", shown.join("; "))
    } else {
        format!("Applies: {} and {more} more", shown.join("; "))
    }
}

impl App {
    fn is_secret(&self) -> bool {
        self.page.resource() == "secrets"
            || self
                .selected
                .as_ref()
                .is_some_and(|v| v["kind"] == "Secret")
    }
    pub(crate) fn open_visual(&mut self) {
        self.detail_tab = Tab::Visual;
        self.visual_error.clear();
        if self.detail.trim().is_empty() {
            return;
        }
        match manifest::parse(&self.detail) {
            Ok(value) if value.is_object() => self.visual = Some(value),
            Ok(_) => self.visual_error = "The manifest must contain a resource object.".into(),
            Err(e) => self.visual_error = format!("Cannot display this YAML: {e}"),
        }
    }
    /// Runs a read-only kubectl command on the edited manifest and shows its output under the editor.
    /// With API changes on, the preview is the server-side one (`diff --server-side` or
    /// `apply --server-side --dry-run=server`), matching what Apply will do.
    fn preview_manifest(&mut self, extra: &[&str]) {
        self.invalidate_preview();
        if self.settings.api_writes {
            let target = self.selected_target();
            let manifest = self.detail.clone();
            let op = if extra.first() == Some(&"diff") {
                KubeWrite::Diff { target, manifest }
            } else {
                KubeWrite::Apply {
                    target,
                    manifest,
                    dry_run: true,
                }
            };
            match crate::kube_native::prepare_write(&op) {
                Ok(native) => self.start_write(JobKind::Diff, op.kubectl_args(), true, native),
                Err(reason) => {
                    self.note_write_fallback(&reason);
                    self.launch(
                        JobKind::Diff,
                        "kubectl",
                        op.kubectl_args(),
                        Some(self.detail.clone()),
                    );
                }
            }
            return;
        }
        let mut a = self.selected_base();
        a.extend(extra.iter().map(|s| s.to_string()));
        self.launch(JobKind::Diff, "kubectl", a, Some(self.detail.clone()));
    }
    /// Switches the inspector tab, loading what the tab shows the first time it is needed.
    pub(crate) fn select_tab(&mut self, tab: Tab) {
        self.detail_tab = tab;
        match tab {
            Tab::Visual => self.open_visual(),
            Tab::Logs => {
                if self.page.resource() == "pods"
                    && self.logs.is_empty()
                    && self.log_stream.is_none()
                {
                    self.fetch_logs()
                }
            }
            Tab::Yaml => {
                if self.detail.is_empty() {
                    self.fetch_yaml()
                }
            }
            Tab::Pods => {
                if self.pod_list.is_empty()
                    && !self.pod_list_loading
                    && self.pod_list_error.is_empty()
                {
                    self.fetch_pods()
                }
            }
            Tab::Shell | Tab::Actions => {}
        }
    }
    /// Tabs the inspector offers for the current page, with their keyboard hints.
    pub(crate) fn inspector_tabs(&self) -> Vec<(Tab, &'static str, &'static str)> {
        let resource = self.page.resource();
        let mut tabs = vec![(Tab::Visual, "Overview", "O")];
        // Logs and a shell need a pod (or, for a shell, a node to debug); the other kinds
        // list the pods that belong to them instead.
        if resource == "pods" {
            tabs.push((Tab::Logs, "Logs", "L"));
        }
        if resource == "pods" || resource == "nodes" {
            tabs.push((Tab::Shell, "Shell", "S"));
        }
        if has_pods(resource) {
            tabs.push((Tab::Pods, "Pods", "P"));
        }
        // A Helm release is not a kubectl resource, so there is no manifest to edit.
        if self.page != Page::Helm {
            tabs.push((Tab::Yaml, "YAML", "Y"));
        }
        tabs.push((Tab::Actions, "Actions", "A"));
        tabs
    }
    /// The docked inspector on the right. Must run before the CentralPanel so the list keeps
    /// the remaining width beside it.
    pub(crate) fn details(&mut self, ctx: &egui::Context) {
        let Some((name, ns)) = self.selected_id() else {
            return;
        };
        let scope = if ns.is_empty() {
            "cluster-wide"
        } else {
            ns.as_str()
        };
        // Keys act on the inspector only when no field, editor or terminal has the keyboard.
        let free_keys = self.confirm.is_none() && ctx.memory(|m| m.focused().is_none());
        if free_keys {
            if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
                self.close_detail();
                return;
            }
            let pressed = ctx.input(|i| {
                if i.modifiers.any() {
                    return None;
                }
                [
                    (egui::Key::O, Tab::Visual),
                    (egui::Key::L, Tab::Logs),
                    (egui::Key::S, Tab::Shell),
                    (egui::Key::P, Tab::Pods),
                    (egui::Key::Y, Tab::Yaml),
                    (egui::Key::A, Tab::Actions),
                ]
                .into_iter()
                .find(|(key, _)| i.key_pressed(*key))
                .map(|(_, tab)| tab)
            });
            if let Some(tab) = pressed {
                if self.inspector_tabs().iter().any(|(t, _, _)| *t == tab) && tab != self.detail_tab
                {
                    self.select_tab(tab);
                }
            }
        }
        let screen = ctx.screen_rect().width();
        let mut close = false;
        egui::SidePanel::right("inspector")
            .resizable(true)
            .default_width((screen * 0.38).clamp(340., 620.))
            .width_range(320.0..=(screen * 0.65).max(340.))
            .frame(egui::Frame::NONE.fill(PANEL))
            .show(ctx, |ui| {
                // Lay out in a fixed rect: the width is the user's to drag, and content that
                // overflows is clipped instead of widening the panel frame after frame.
                let rect = ui.available_rect_before_wrap();
                ui.advance_cursor_after_rect(rect);
                let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                ui.set_clip_rect(rect.intersect(ui.clip_rect()));
                let ui = &mut ui;
                if self.confirm.is_some() {
                    ui.disable();
                }
                egui::Frame::NONE
                    .inner_margin(Margin {
                        left: 20,
                        right: 14,
                        top: 16,
                        bottom: 10,
                    })
                    .show(ui, |ui| close = self.inspector_header(ui, &name, scope));
                egui::Frame::NONE
                    .inner_margin(Margin::symmetric(20, 0))
                    .show(ui, |ui| self.inspector_tab_bar(ui));
                egui::Frame::NONE
                    .inner_margin(Margin {
                        left: 20,
                        right: 20,
                        top: 14,
                        bottom: 14,
                    })
                    .show(ui, |ui| match self.detail_tab {
                        Tab::Visual => self.visual_tab(ui, &name, scope),
                        Tab::Yaml => self.yaml_tab(ui),
                        Tab::Logs => self.logs_tab(ui),
                        Tab::Shell => self.shell_tab(ui, &name),
                        Tab::Pods => self.pods_tab(ui),
                        Tab::Actions => self.actions_tab(ui, &name, &ns),
                    });
            });
        if close {
            self.close_detail();
        }
    }
    /// Name, kind, namespace and status. Returns true when the close button was pressed.
    fn inspector_header(&self, ui: &mut egui::Ui, name: &str, scope: &str) -> bool {
        let v = self.selected.as_ref().unwrap_or(&Value::Null);
        let mut close = false;
        ui.horizontal(|ui| {
            let close_w = 28.;
            ui.allocate_ui_with_layout(
                egui::vec2(ui.available_width() - close_w - 8., 28.),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.add(
                        egui::Label::new(RichText::new(name).font(display(18.)).color(INK))
                            .truncate(),
                    )
                    .on_hover_text(name);
                },
            );
            close = close_button(ui).clicked();
        });
        ui.add_space(6.);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 6.;
            if self.page == Page::Helm {
                chip(ui, "Helm release", VIOLET);
            } else if let Some(kind) = v["kind"].as_str() {
                chip(ui, kind, INK_DIM);
            } else {
                chip(ui, &self.title(), INK_DIM);
            }
            let ns_color = if scope == "cluster-wide" {
                INK_FAINT
            } else {
                hue_for(scope)
            };
            chip(ui, scope, ns_color);
            let state = status(v);
            if !state.is_empty() {
                pill(
                    ui,
                    &state,
                    status_color(is_healthy(&state), is_failure(&state), false),
                );
            }
        });
        close
    }
    /// Underlined segmented control. Keyboard hints are dropped when the panel is too narrow.
    fn inspector_tab_bar(&mut self, ui: &mut egui::Ui) {
        let tabs = self.inspector_tabs();
        let font = egui::FontId::proportional(13.);
        let hint_font = egui::FontId::monospace(10.);
        let pad = 10.;
        let widths: Vec<(f32, f32)> = tabs
            .iter()
            .map(|(_, label, hint)| {
                let text = ui.fonts(|f| {
                    f.layout_no_wrap(label.to_string(), font.clone(), INK)
                        .size()
                        .x
                });
                let hint = ui.fonts(|f| {
                    f.layout_no_wrap(hint.to_string(), hint_font.clone(), INK)
                        .size()
                        .x
                });
                (text, hint + 8.)
            })
            .collect();
        let full: f32 = widths.iter().map(|(t, h)| t + h + pad * 2.).sum();
        let hints = full <= ui.available_width();
        let (bar, _) =
            ui.allocate_exact_size(egui::vec2(ui.available_width(), 34.), Sense::hover());
        ui.painter().hline(
            bar.x_range(),
            bar.bottom() - 0.5,
            Stroke::new(1.0_f32, LINE),
        );
        let mut x = bar.left();
        let mut clicked = None;
        for ((tab, label, hint), (text_w, hint_w)) in tabs.iter().zip(widths) {
            let w = text_w + if hints { hint_w } else { 0. } + pad * 2.;
            let rect =
                egui::Rect::from_min_size(egui::pos2(x, bar.top()), egui::vec2(w, bar.height()));
            x += w;
            let response = ui
                .interact(
                    rect,
                    ui.id().with(("inspector-tab", *label)),
                    Sense::click(),
                )
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            response.widget_info(|| {
                egui::WidgetInfo::selected(
                    egui::WidgetType::SelectableLabel,
                    true,
                    *tab == self.detail_tab,
                    *label,
                )
            });
            let active = *tab == self.detail_tab;
            let color = if active {
                INK
            } else if response.hovered() {
                INK_DIM.lerp_to_gamma(INK, 0.5)
            } else {
                INK_DIM
            };
            let p = ui.painter();
            let text_pos = egui::pos2(rect.left() + pad, rect.center().y);
            p.text(
                text_pos,
                egui::Align2::LEFT_CENTER,
                label,
                font.clone(),
                color,
            );
            if hints {
                let cap = egui::Rect::from_min_size(
                    egui::pos2(text_pos.x + text_w + 6., rect.center().y - 8.),
                    egui::vec2(hint_w - 4., 16.),
                );
                p.rect(
                    cap,
                    CornerRadius::same(4),
                    if active { RAISED } else { SURFACE },
                    Stroke::NONE,
                    egui::StrokeKind::Inside,
                );
                p.text(
                    cap.center(),
                    egui::Align2::CENTER_CENTER,
                    hint,
                    hint_font.clone(),
                    INK_FAINT,
                );
            }
            if active {
                let line = egui::Rect::from_min_max(
                    egui::pos2(rect.left() + pad - 2., rect.bottom() - 2.),
                    egui::pos2(rect.right() - pad + 2., rect.bottom()),
                );
                p.rect_filled(line, CornerRadius::same(1), BASIL);
            }
            if response.clicked() && !active {
                clicked = Some(*tab);
            }
        }
        if let Some(tab) = clicked {
            self.select_tab(tab);
        }
    }
    fn visual_tab(&mut self, ui: &mut egui::Ui, name: &str, scope: &str) {
        let secret = self.is_secret();
        if secret {
            ui.checkbox(&mut self.reveal, "Reveal secret values");
            if self.reveal && self.detail.is_empty() && !self.detail_error.is_empty() {
                self.detail_fetch_failed(ui);
            } else if self.detail.is_empty() {
                let text = if self.reveal {
                    if self.detail_loading {
                        "Loading secret payloads…"
                    } else {
                        if self.secret_fetch_due() {
                            self.fetch_yaml();
                        }
                        "Payloads are fetched on demand; the list keeps only metadata."
                    }
                } else {
                    "Secret payloads are not loaded with the list. Tick Reveal to fetch them."
                };
                ui.label(RichText::new(text).color(INK_DIM).size(12.));
            }
            ui.add_space(6.);
        }
        let source = self.visual.as_ref().or(self.selected.as_ref());
        let null = Value::Null;
        let mut redacted_value = None;
        if secret && !self.reveal {
            let mut copy = source.cloned().unwrap_or(Value::Null);
            redact_secret(&mut copy);
            redacted_value = Some(copy);
        }
        let v: &Value = redacted_value.as_ref().or(source).unwrap_or(&null);
        if !self.visual_error.is_empty() {
            banner(ui, DANGER, &self.visual_error);
            ui.label(
                RichText::new("Return to YAML to fix it. Your edits are preserved.").color(INK_DIM),
            );
            return;
        }
        let events = resource_events(&self.rows, name);
        egui::ScrollArea::vertical()
            .id_salt("visual-resource")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 10.;
                section(ui, "Details", |ui| {
                    egui::Grid::new("overview-fields")
                        .num_columns(2)
                        .spacing([18., 9.])
                        .min_col_width(92.)
                        .show(ui, |ui| {
                            for (label, value, mono) in summary_fields(v, scope) {
                                field_row(ui, label, &value, mono);
                            }
                        });
                });
                if let Some(list) = v.pointer("/spec/containers").and_then(Value::as_array) {
                    let statuses = v
                        .pointer("/status/containerStatuses")
                        .and_then(Value::as_array);
                    section(ui, "Containers", |ui| {
                        for (i, c) in list.iter().enumerate() {
                            if i > 0 {
                                ui.add_space(2.);
                                ui.separator();
                            }
                            let cname = c["name"].as_str().unwrap_or("");
                            let state =
                                statuses.and_then(|s| s.iter().find(|s| s["name"] == cname));
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(cname).font(display(13.)).color(INK));
                                if let Some(s) = state {
                                    let ready = s["ready"] == true;
                                    pill(
                                        ui,
                                        if ready { "Ready" } else { "Not ready" },
                                        if ready { OK } else { WARN },
                                    );
                                    let restarts = s["restartCount"].as_u64().unwrap_or(0);
                                    let color = if restarts > 0 { WARN } else { INK_FAINT };
                                    ui.label(
                                        RichText::new(format!("{restarts} restarts"))
                                            .monospace()
                                            .size(11.5)
                                            .color(color),
                                    );
                                }
                            });
                            if let Some(image) = c["image"].as_str() {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(image).monospace().size(12.).color(INK_DIM),
                                    )
                                    .truncate(),
                                );
                            }
                        }
                    });
                }
                if let Some(conditions) = v.pointer("/status/conditions").and_then(Value::as_array)
                {
                    section(ui, "Conditions", |ui| {
                        ui.horizontal_wrapped(|ui| {
                            for c in conditions {
                                let kind = c["type"].as_str().unwrap_or("?");
                                let color = match c["status"].as_str() {
                                    Some("True") => OK,
                                    Some("False") => WARN,
                                    _ => INK_FAINT,
                                };
                                let r = pill(ui, kind, color);
                                if let Some(msg) = c["message"].as_str() {
                                    r.on_hover_text(msg);
                                }
                            }
                        });
                    });
                }
                if let Some(labels) = v.pointer("/metadata/labels").and_then(Value::as_object) {
                    if !labels.is_empty() {
                        section(ui, "Labels", |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = egui::vec2(6., 6.);
                                for (k, val) in labels {
                                    chip(
                                        ui,
                                        &format!("{k}={}", val.as_str().unwrap_or_default()),
                                        INK_DIM,
                                    );
                                }
                            });
                        });
                    }
                }
                if let Some(owners) = v
                    .pointer("/metadata/ownerReferences")
                    .and_then(Value::as_array)
                {
                    section(ui, "Owned by", |ui| {
                        for o in owners {
                            ui.horizontal(|ui| {
                                chip(ui, o["kind"].as_str().unwrap_or("?"), INK_DIM);
                                ui.label(
                                    RichText::new(o["name"].as_str().unwrap_or(""))
                                        .monospace()
                                        .color(INK),
                                );
                            });
                        }
                    });
                }
                if !events.is_empty() {
                    section(ui, "Recent events", |ui| {
                        for (warning, reason, message) in &events {
                            ui.horizontal_wrapped(|ui| {
                                pill(ui, reason, if *warning { WARN } else { INFO });
                                ui.label(RichText::new(message).color(INK_DIM));
                            });
                        }
                    });
                }
                card().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    egui::CollapsingHeader::new(
                        RichText::new("All fields")
                            .font(display(13.))
                            .color(INK_DIM),
                    )
                    .id_salt("overview-all-fields")
                    .default_open(false)
                    .show(ui, |ui| views::resource_fields(ui, v));
                });
            });
    }
    /// Shown instead of fetching again after a secret's payloads could not be loaded.
    fn detail_fetch_failed(&mut self, ui: &mut egui::Ui) {
        banner(
            ui,
            DANGER,
            &format!("Cannot load this secret: {}", self.detail_error),
        );
        if ghost_button(ui, "Reload").clicked() {
            self.fetch_yaml();
        }
    }
    fn yaml_tab(&mut self, ui: &mut egui::Ui) {
        if self.is_secret() && !self.reveal {
            banner(ui, WARN, "YAML may contain secret values.");
            ui.checkbox(&mut self.reveal, "Reveal secret YAML");
            return;
        }
        if self.is_secret() && self.detail.is_empty() {
            if !self.detail_error.is_empty() {
                self.detail_fetch_failed(ui);
            } else if self.detail_loading {
                ui.label("Loading secret YAML…");
            } else {
                ui.label("Payloads are fetched on demand; the list keeps only metadata.");
                if self.secret_fetch_due() {
                    self.fetch_yaml();
                }
            }
            return;
        }
        let spare = if self.diff.is_empty() {
            48.
        } else {
            ui.available_height() * 0.45
        };
        code_frame().show(ui, |ui| {
            egui::ScrollArea::both()
                .id_salt("yaml-resource")
                .auto_shrink([false, false])
                .max_height((ui.available_height() - spare).max(80.))
                .show(ui, |ui| {
                    let editor = ui.add(
                        egui::TextEdit::multiline(&mut self.detail)
                            .font(egui::TextStyle::Monospace)
                            .frame(false)
                            .desired_width(f32::INFINITY)
                            .desired_rows(20),
                    );
                    if editor.changed() {
                        self.invalidate_preview();
                    }
                });
        });
        ui.add_space(4.);
        ui.horizontal_wrapped(|ui| {
            if primary_button(ui, "Apply YAML…").clicked() {
                let mut a = self.selected_base();
                a.extend(["apply".into(), "-f".into(), "-".into()]);
                match manifest::targets(&self.detail) {
                    Ok(list) if !list.is_empty() => {
                        let op = KubeWrite::Apply {
                            target: self.selected_target(),
                            manifest: self.detail.clone(),
                            dry_run: false,
                        };
                        let pending = self.pending_write("Apply this edited manifest", &op, a);
                        self.confirm(pending.note(manifest_note(&list)));
                    }
                    Ok(_) => self.fail("The manifest contains no resources."),
                    Err(e) => self.fail(format!("Cannot apply this YAML: {e}")),
                }
            }
            if ghost_button(ui, "Diff").on_hover_text("Preview the changes against the live object").clicked() {
                self.preview_manifest(&["diff", "-f", "-"]);
            }
            if ghost_button(ui, "Dry-run")
                .on_hover_text("Server dry-run: ask the API server to validate the apply without changing anything")
                .clicked()
            {
                self.preview_manifest(&["apply", "-f", "-", "--dry-run=server"]);
            }
            if ghost_button(ui, "Reload").clicked() {
                self.fetch_yaml()
            }
        });
        if !self.diff.is_empty() {
            ui.add_space(4.);
            ui.horizontal(|ui| {
                eyebrow(ui, "Preview output");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ghost_button(ui, RichText::new("Copy").size(12.)).clicked() {
                        ui.ctx().copy_text(self.diff.clone());
                    }
                });
            });
            code_frame().show(ui, |ui| {
                egui::ScrollArea::both()
                    .id_salt("preview-output")
                    .auto_shrink([false, false])
                    .show(ui, |ui| diff_lines(ui, &self.diff));
            });
        }
    }
    fn logs_tab(&mut self, ui: &mut egui::Ui) {
        if self.page.resource() != "pods" {
            ui.label(RichText::new("Select a pod to inspect its container logs.").color(INK_DIM));
            return;
        }
        let names = self.selected.as_ref().map(containers).unwrap_or_default();
        ui.horizontal_wrapped(|ui| {
            container_picker(ui, "log-container", &mut self.container, &names, true);
            let previous = ui.toggle_value(&mut self.previous, "Previous").changed();
            let follow = ui
                .toggle_value(&mut self.follow, "Follow")
                .on_hover_text("Stream new lines and keep the view pinned to the bottom")
                .changed();
            if previous || follow {
                self.fetch_logs()
            }
        });
        ui.horizontal(|ui| {
            // Room for the two buttons, the gaps and the field's own frame margin.
            let copy_w = 150.;
            ui.add(
                egui::TextEdit::singleline(&mut self.log_filter)
                    .hint_text("Search log lines")
                    .desired_width((ui.available_width() - copy_w).max(120.)),
            );
            if ghost_button(ui, "Reload")
                .on_hover_text("Load logs again")
                .clicked()
            {
                self.fetch_logs()
            }
            if ghost_button(ui, "Copy").clicked() {
                ui.ctx().copy_text(self.logs.clone())
            }
        });
        let key = (self.log_revision, self.log_filter.clone());
        if key != self.log_cache_key {
            let needle = self.log_filter.to_lowercase();
            self.log_lines_cache = self
                .logs
                .lines()
                .filter(|l| needle.is_empty() || l.to_lowercase().contains(&needle))
                .map(str::to_owned)
                .collect();
            self.log_cache_key = key;
        }
        ui.horizontal(|ui| {
            if self.log_stream.is_some() {
                pill(ui, "streaming", BASIL);
            } else if self.log_stream_ended {
                pill(ui, "ended", INK_FAINT);
            }
            ui.label(
                RichText::new(format!(
                    "{} lines shown · last {LOG_LINES} fetched",
                    self.log_lines_cache.len()
                ))
                .size(11.5)
                .color(INK_FAINT),
            );
        });
        if self.logs_truncated {
            banner(
                ui,
                WARN,
                "Older lines were dropped to stay within the memory cap.",
            );
        }
        let lines = &self.log_lines_cache;
        let row = ui.text_style_height(&egui::TextStyle::Monospace) + 3.;
        code_frame().show(ui, |ui| {
            if lines.is_empty() {
                ui.label(RichText::new("No log lines.").monospace().color(INK_FAINT));
            }
            ui.spacing_mut().item_spacing.y = 3.;
            egui::ScrollArea::both()
                .stick_to_bottom(self.follow)
                .auto_shrink([false, false])
                .show_rows(ui, row, lines.len(), |ui, range| {
                    for line in &lines[range] {
                        ui.add(
                            egui::Label::new(
                                RichText::new(line).monospace().color(log_color(line)),
                            )
                            .extend(),
                        );
                    }
                });
        });
    }
    /// The pods that belong to the selected resource; clicking one opens it on the Pods page.
    fn pods_tab(&mut self, ui: &mut egui::Ui) {
        let across = self.page.resource() == "nodes";
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.pod_list_filter)
                    .hint_text("Search pods")
                    .desired_width((ui.available_width() - 80.).max(120.)),
            );
            if ghost_button(ui, "Reload").clicked() {
                self.fetch_pods()
            }
        });
        if !self.pod_list_error.is_empty() {
            banner(ui, DANGER, &self.pod_list_error.clone());
            return;
        }
        if self.pod_list_loading {
            ui.label(RichText::new("Loading pods…").color(INK_FAINT));
            return;
        }
        let needle = self.pod_list_filter.to_lowercase();
        let pods: Vec<&Value> = self
            .pod_list
            .iter()
            .filter(|p| {
                needle.is_empty()
                    || p["metadata"]["name"]
                        .as_str()
                        .is_some_and(|n| n.to_lowercase().contains(&needle))
            })
            .collect();
        ui.label(
            RichText::new(format!("{} of {} pods", pods.len(), self.pod_list.len()))
                .size(11.5)
                .color(INK_FAINT),
        );
        let mut open = None;
        let row = 30.;
        egui::ScrollArea::vertical()
            .id_salt("inspector-pods")
            .auto_shrink([false, false])
            .show_rows(ui, row, pods.len(), |ui, range| {
                for pod in &pods[range] {
                    let name = pod["metadata"]["name"].as_str().unwrap_or_default();
                    let ns = pod["metadata"]["namespace"].as_str().unwrap_or_default();
                    let (rect, response) = ui
                        .allocate_exact_size(egui::vec2(ui.available_width(), row), Sense::click());
                    let response = response
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .on_hover_text("Open on the Pods page");
                    if response.hovered() {
                        ui.painter()
                            .rect_filled(rect, CornerRadius::same(6), SURFACE);
                    }
                    let mut child = ui.new_child(
                        egui::UiBuilder::new()
                            .max_rect(rect.shrink2(egui::vec2(8., 0.)))
                            .layout(egui::Layout::left_to_right(egui::Align::Center)),
                    );
                    let state = status(pod);
                    child.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        pill(
                            ui,
                            &state,
                            status_color(is_healthy(&state), is_failure(&state), state.is_empty()),
                        );
                        if across {
                            chip(ui, ns, hue_for(ns));
                        }
                        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            ui.add(
                                egui::Label::new(RichText::new(name).monospace().color(INK))
                                    .truncate()
                                    .selectable(false),
                            );
                        });
                    });
                    if response.clicked() {
                        open = Some((*pod).clone());
                    }
                }
            });
        if let Some(pod) = open {
            self.open_pod(pod);
        }
    }
    fn shell_tab(&mut self, ui: &mut egui::Ui, name: &str) {
        let resource = self.page.resource();
        // One terminal at a time: while it runs, the open button becomes its stop button. An
        // ended session stays on screen for its output but no longer counts as running.
        let running = self.terminal.as_mut().is_some_and(|t| !t.finished());
        ui.label(
            RichText::new("Run kubectl here, or open an interactive shell.")
                .color(INK_DIM)
                .size(12.),
        );
        ui.horizontal(|ui| {
            ui.label(RichText::new("kubectl").monospace().color(INK_FAINT));
            let field = ui.add(
                egui::TextEdit::singleline(&mut self.terminal_input)
                    .font(egui::TextStyle::Monospace)
                    .desired_width((ui.available_width() - 72.).max(120.)),
            );
            let enter = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if ui.button("Run").clicked() || enter {
                match split_args(&self.terminal_input) {
                    Ok(tokens) => {
                        if let Some(flag) = target_flag(&tokens) {
                            self.fail(format!(
                                "{flag} would change the target; use the cluster and namespace selectors instead."
                            ));
                            return;
                        }
                        let mut a = self.selected_base();
                        a.extend(tokens);
                        self.confirm(
                            Pending::kubectl("Run this kubectl command in embedded terminal", a)
                                .terminal(),
                        );
                    }
                    Err(e) => self.fail(e),
                }
            }
        });
        if resource == "pods" {
            let names = self
                .selected
                .as_ref()
                .map(shell_containers)
                .unwrap_or_default();
            if self.container == ALL_CONTAINERS || !names.contains(&self.container) {
                self.container = names.first().cloned().unwrap_or_default();
            }
            ui.horizontal_wrapped(|ui| {
                container_picker(ui, "shell-container", &mut self.container, &names, false);
                if running {
                    if danger_button(ui, "Stop shell").clicked() {
                        self.stop_terminal();
                    }
                } else if primary_button(ui, "Open shell").clicked() {
                    let mut a = self.selected_base();
                    a.extend(interactive_shell_args(resource, name, &self.container));
                    self.open_shell(Pending::kubectl("Open container shell in embedded terminal", a).terminal());
                }
                if ghost_button(ui, "Debug…")
                    .on_hover_text("For images without a shell: attaches a BusyBox container to the running pod")
                    .clicked()
                {
                    let mut a = self.selected_base();
                    a.extend(ephemeral_shell_args(name, &self.container));
                    self.confirm(
                        Pending::kubectl(
                            "Attach an ephemeral debug container in embedded terminal (modifies the pod; it cannot be removed until the pod is recreated)",
                            a,
                        )
                        .terminal(),
                    );
                }
            });
        }
        if resource == "nodes" {
            if running {
                if danger_button(ui, "Stop node shell").clicked() {
                    self.stop_terminal();
                }
            } else if primary_button(ui, "Open node shell").clicked() {
                let mut a = kube_args(
                    &self.settings.context,
                    &self.settings.config,
                    DEBUG_NAMESPACE,
                );
                a.extend(interactive_shell_args(resource, name, ""));
                let mut pending = Pending::kubectl(
                    "Open node shell in embedded terminal (creates a debug pod on the node with its root filesystem mounted at /host, removed when the shell ends; requires node debug permissions)",
                    a,
                )
                .terminal();
                pending.debug_node = Some(name.to_owned());
                self.confirm(pending);
            }
            ui.label(RichText::new(format!(
                "Uses a {DEBUG_IMAGE} debug pod in the {DEBUG_NAMESPACE} namespace and /host. The pod is deleted when the shell ends. Restricted clusters may deny access."
            )).size(12.).color(INK_FAINT));
        }
        ui.add_space(4.);
        match &mut self.terminal {
            Some(terminal) => terminal.ui(ui),
            None => {
                code_frame().show(ui, |ui| {
                    let size =
                        egui::vec2(ui.available_width(), (ui.available_height() - 4.).max(80.));
                    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
                    ui.painter().text(
                        rect.center(),
                        egui::Align2::CENTER_CENTER,
                        "No terminal session",
                        egui::FontId::proportional(12.5),
                        INK_FAINT,
                    );
                });
            }
        }
    }
    fn actions_tab(&mut self, ui: &mut egui::Ui, name: &str, ns: &str) {
        let resource = self.page.resource();
        egui::ScrollArea::vertical()
            .id_salt("inspector-actions")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 10.;
                let scalable = ["deployments", "statefulsets", "replicasets"].contains(&resource);
                let restartable = ["deployments", "statefulsets", "daemonsets"].contains(&resource);
                if scalable || restartable {
                    section(ui, "Workload", |ui| {
                        if scalable {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("Replicas").color(INK_DIM));
                                ui.add(egui::DragValue::new(&mut self.replicas).range(0..=10000));
                                if ui.button("Scale").clicked() {
                                    let mut a = self.selected_base();
                                    a.extend([
                                        "scale".into(),
                                        format!("{resource}/{name}"),
                                        format!("--replicas={}", self.replicas),
                                    ]);
                                    self.confirm(Pending::kubectl("Scale this workload", a));
                                }
                            });
                        }
                        if restartable && ui.button("Restart workload").clicked() {
                            let mut a = self.selected_base();
                            a.extend([
                                "rollout".into(),
                                "restart".into(),
                                format!("{resource}/{name}"),
                            ]);
                            self.confirm(Pending::kubectl("Restart this workload", a));
                        }
                    });
                }
                if ["pods", "services", "deployments"].contains(&resource) {
                    section(ui, "Port forwarding", |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new("Local").color(INK_DIM));
                            ui.add(egui::TextEdit::singleline(&mut self.port_local).font(egui::TextStyle::Monospace).desired_width(64.));
                            ui.label(RichText::new("→ remote").color(INK_DIM));
                            ui.add(egui::TextEdit::singleline(&mut self.port_remote).font(egui::TextStyle::Monospace).desired_width(64.));
                            if ui.button("Start forward").clicked() {
                                self.start_forward()
                            }
                        });
                    });
                }
                danger_card().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new("DANGER ZONE").size(10.5).color(DANGER).extra_letter_spacing(1.2));
                    ui.add_space(4.);
                    let (label, note) = if self.page == Page::Helm {
                        ("Uninstall release…", "Removes the release and the resources it created.")
                    } else {
                        ("Delete resource…", "Deletion is permanent. You will be asked to type the name.")
                    };
                    ui.label(RichText::new(note).size(12.).color(INK_DIM));
                    ui.add_space(4.);
                    if !danger_outline_button(ui, label).clicked() {
                        return;
                    }
                    if self.page == Page::Helm {
                        self.helm_action("uninstall");
                        return;
                    }
                    // Some kinds (Role, Event…) allow names that start with `-`, which kubectl would
                    // read as a flag, so the name never travels as an argument of its own.
                    if name.starts_with('-') {
                        self.say("This name starts with “-”; delete it with kubectl in a terminal.");
                        return;
                    }
                    let mut a = self.selected_base();
                    a.extend([
                        "delete".into(),
                        "--wait=false".into(),
                        format!("{resource}/{name}"),
                    ]);
                    let label = match resource {
                        "namespaces" => "Delete this namespace and EVERYTHING inside it, permanently".to_owned(),
                        "customresourcedefinitions" => "Delete this definition and ALL custom resources of this type in every namespace, permanently".to_owned(),
                        _ if ns.is_empty() => "Delete this resource permanently".to_owned(),
                        _ => format!("Delete this resource permanently from namespace {ns}"),
                    };
                    let op = KubeWrite::Delete {
                        target: self.selected_target(),
                        resource: resource.to_owned(),
                        name: name.to_owned(),
                    };
                    let pending = self.pending_write(&label, &op, a);
                    self.confirm(pending.type_to_confirm(name));
                });
            });
    }
    pub(crate) fn helm_action(&mut self, action: &str) {
        if self.demo {
            self.say("Helm operations need a live cluster.");
            return;
        }
        let uninstall = action == "uninstall";
        // Uninstall acts on the release selected in the list, never on what is typed in the install form.
        let release = if uninstall {
            self.selected_id().map(|(name, _)| name).unwrap_or_default()
        } else {
            self.helm_release.trim().to_owned()
        };
        if release.is_empty() {
            self.fail("Enter a release name.");
            return;
        }
        if release.starts_with('-') || release.chars().any(char::is_whitespace) {
            self.fail("Release names cannot start with '-' or contain spaces.");
            return;
        }
        if !uninstall && self.helm_chart.trim().starts_with('-') {
            self.fail("The chart reference cannot start with '-'.");
            return;
        }
        if !uninstall && self.helm_chart.trim().is_empty() {
            self.fail("Enter a chart reference or local chart path.");
            return;
        }
        // The release's own namespace for uninstall; otherwise the explicit field, never a silent default.
        let namespace = if uninstall {
            self.selected_id().map(|(_, ns)| ns).unwrap_or_default()
        } else {
            self.helm_namespace.trim().to_owned()
        };
        if namespace.is_empty() {
            self.fail("Enter the namespace for this Helm release.");
            return;
        }
        if namespace.starts_with('-') || namespace.chars().any(char::is_whitespace) {
            self.fail("Namespace names cannot start with '-' or contain spaces.");
            return;
        }
        let mut a = if uninstall {
            vec!["uninstall".to_owned(), release.clone()]
        } else {
            vec![
                "upgrade".to_owned(),
                release.clone(),
                expand_path(self.helm_chart.trim()),
                "--install".to_owned(),
            ]
        };
        a.extend(["--kube-context".into(), self.settings.context.clone()]);
        if !self.settings.config.is_empty() {
            a.extend(["--kubeconfig".into(), expand_path(&self.settings.config)]);
        }
        a.extend(["-n".into(), namespace.clone()]);
        let mut input = None;
        if !uninstall && !self.helm_values.trim().is_empty() {
            a.extend(["--values".into(), "-".into()]);
            input = Some(self.helm_values.clone());
        }
        let label = if uninstall {
            format!("Helm uninstall release {release} from namespace {namespace}")
        } else {
            format!("Helm upgrade --install {release} in namespace {namespace}")
        };
        let mut pending = Pending::new(&label, "helm", a).input(input);
        if uninstall {
            pending = pending.type_to_confirm(&release);
        }
        self.confirm(pending);
    }
    pub(crate) fn windows(&mut self, ctx: &egui::Context) {
        if self.settings_open {
            let open = desktop_window(ctx, "Connection settings", "settings", [580., 530.], |ui| {
                if self.confirm.is_some() {
                    ui.disable();
                }
                dialog_title(ui, "Connection settings");
                ui.horizontal(|ui| {
                    for tab in [
                        SettingsTab::Connection,
                        SettingsTab::Eks,
                        SettingsTab::About,
                        SettingsTab::Licenses,
                    ] {
                        let text = RichText::new(tab.label()).size(13.);
                        if ui
                            .selectable_label(self.settings_tab == tab, text)
                            .clicked()
                        {
                            self.settings_tab = tab;
                        }
                    }
                });
                ui.separator();
                // The footer stays visible; the tab's contents scroll when the window is short.
                let footer = 44.;
                egui::ScrollArea::vertical()
                    .max_height((ui.available_height() - footer).max(60.))
                    .auto_shrink([false, false])
                    .show(ui, |ui| match self.settings_tab {
                        SettingsTab::Connection => {
                        eyebrow(ui, "Kubeconfig");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.settings_config_draft)
                                .font(egui::TextStyle::Monospace)
                                .hint_text("~/.kube/config")
                                .desired_width(f32::INFINITY),
                        );
                        ui.label(RichText::new("Leave blank to use KUBECONFIG or ~/.kube/config. Changing the connection closes open resources, shells, log streams and port forwards.").size(12.).color(INK_FAINT));
                        ui.add_space(12.);
                        eyebrow(ui, "Tools");
                        ui.label(RichText::new("The kubectl and Helm Pesto runs, with their authentication plugins. Leave a field blank to use the first one on PATH.").size(12.).color(INK_DIM));
                        for ((name, label), draft) in crate::tools::TOOLS
                            .iter()
                            .zip(["kubectl", "Helm"])
                            .zip(&mut self.settings_tool_drafts)
                        {
                            ui.add_space(4.);
                            ui.label(RichText::new(label).color(INK_DIM));
                            let found = crate::tools::on_path(name).map_or_else(
                                || "not found on PATH".to_owned(),
                                |p| p.display().to_string(),
                            );
                            ui.add(
                                egui::TextEdit::singleline(draft)
                                    .font(egui::TextStyle::Monospace)
                                    .hint_text(found)
                                    .desired_width(f32::INFINITY),
                            );
                            let chosen = crate::backend::expand_path(draft);
                            if !chosen.is_empty()
                                && !crate::tools::executable(std::path::Path::new(&chosen))
                            {
                                ui.label(RichText::new(format!("Not an executable file. Saved like this, Pesto treats {label} as missing.")).size(12.).color(WARN));
                            }
                        }
                        ui.add_space(8.);
                        if ui
                            .checkbox(
                                &mut self.settings.api_reads,
                                "Read resource lists and YAML through the Kubernetes API",
                            )
                            .changed()
                        {
                            self.api_fallback_noted.clear();
                            self.save();
                        }
                        ui.label(RichText::new("Overview charts use the Metrics API when this setting is enabled.").size(12.).color(INK_FAINT));
                        ui.label(RichText::new("Experimental. Resource pages, object YAML, the namespace list and the Pods tab are read directly, without starting kubectl for each refresh. Command history still shows the kubectl command for each read, marked API. Contexts the API path cannot handle the way kubectl does keep using kubectl.").size(12.).color(INK_FAINT));
                        ui.add_space(8.);
                        if ui
                            .checkbox(
                                &mut self.settings.api_writes,
                                "Apply, diff and delete through the Kubernetes API (server-side apply)",
                            )
                            .changed()
                        {
                            self.api_write_fallback_noted.clear();
                            self.save();
                        }
                        ui.label(RichText::new("Experimental. Apply, Diff and Dry-run use server-side apply (kubectl apply --server-side), which records field ownership on the server: teams that also run plain kubectl apply on the same objects may see conflicts. Conflicts are reported, never forced. Every change is still confirmed with its full kubectl command; manifests the API path cannot place the way kubectl does run that command with kubectl.").size(12.).color(INK_FAINT));
                        }
                        SettingsTab::Eks => {
                        eyebrow(ui, "Amazon EKS");
                        let (browsers, default) = self.known_browsers().clone();
                        ui.label(RichText::new("SSO sign-in browser").color(INK_DIM));
                        let settings = &mut self.settings;
                        let sso_changed = browser_picker(
                            ui,
                            "settings-sso-browser",
                            &mut settings.sso_browser,
                            None,
                            &browsers,
                            default.as_deref(),
                        );
                        ui.label(RichText::new("Where AWS SSO approval pages open. Your identity provider's session lives in this browser.").size(12.).color(INK_FAINT));
                        ui.add_space(6.);
                        ui.label(RichText::new("Web console browser").color(INK_DIM));
                        let console_changed = browser_picker(
                            ui,
                            "settings-console-browser",
                            &mut settings.console_browser,
                            Some((
                                &mut settings.console_containers,
                                &mut settings.container_addon,
                            )),
                            &browsers,
                            default.as_deref(),
                        );
                        if sso_changed || console_changed {
                            self.save();
                        }
                        }
                        SettingsTab::About => {
                        card().show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(RichText::new("Pesto, by Marco Garcês").font(display(15.)).color(INK));
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 0.;
                                ui.label(RichText::new("A ").size(12.).color(INK_DIM));
                                ui.hyperlink_to(RichText::new("sysadmin.pt").size(12.), "https://sysadmin.pt")
                                    .on_hover_text("https://sysadmin.pt");
                                ui.label(RichText::new(" project").size(12.).color(INK_DIM));
                            });
                            ui.add_space(8.);
                            for text in [
                                "I built Pesto for myself, out of frustration. Apart from plain kubectl, I could not find a Kubernetes client that was both good and affordable. If it works for you too, even better.",
                                "It is a side project, made with a passion for open source and built with the help of LLMs.",
                                "Pesto is free, and it always will be: I will never charge for it. Donations are welcome, never required. The MIT licence is very permissive, so use it, change it and share it.",
                            ] {
                                ui.add(egui::Label::new(RichText::new(text).size(12.5).color(INK_DIM)).wrap());
                                ui.add_space(6.);
                            }
                            ui.label(RichText::new("Everything runs on your machine. What you can see and do is decided by your own Kubernetes credentials and RBAC, never by a subscription.").size(12.).color(INK_FAINT));
                        });
                        ui.add_space(10.);
                        ui.hyperlink_to("Feature status", FEATURE_STATUS_URL)
                            .on_hover_text(FEATURE_STATUS_URL);
                        ui.label(RichText::new("What works today and what is not done yet, in the project repository on GitHub.").size(12.).color(INK_FAINT));
                        }
                        SettingsTab::Licenses => self.licences_tab(ui),
                    });
                ui.separator();
                ui.horizontal(|ui| {
                    if primary_button(ui, "Save and apply").clicked() {
                        self.apply_settings();
                        self.settings_open = false;
                    }
                });
            });
            self.settings_open &= open;
        }
        if self.create_open {
            let open = desktop_window(
                ctx,
                "Create resources from YAML",
                "create-resources",
                [640., 480.],
                |ui| {
                    if self.confirm.is_some() {
                        ui.disable();
                    }
                    dialog_title(ui, "Create resources");
                    ui.label(RichText::new("Paste one or more Kubernetes manifests. Review the active context before applying. Each resource goes to the namespace its manifest names, or to the context's default.").size(12.).color(INK_DIM));
                    ui.add_space(4.);
                    code_frame().show(ui, |ui| {
                        egui::ScrollArea::both()
                            .max_height((ui.available_height() - 48.).max(120.))
                            .show(ui, |ui| {
                                ui.add(
                                    egui::TextEdit::multiline(&mut self.draft)
                                        .font(egui::TextStyle::Monospace)
                                        .frame(false)
                                        .desired_width(f32::INFINITY)
                                        .desired_rows(18),
                                );
                            });
                    });
                    ui.add_space(6.);
                    if primary_button(ui, "Apply manifest…").clicked() {
                        let a = self.manifest_args();
                        match manifest::targets(&self.draft) {
                            Ok(list) if !list.is_empty() => {
                                let mut target = self.target();
                                // Like manifest_args: no -n, each document keeps its namespace.
                                target.namespace.clear();
                                let op = KubeWrite::Apply {
                                    target,
                                    manifest: self.draft.clone(),
                                    dry_run: false,
                                };
                                let pending =
                                    self.pending_write("Create or update these resources", &op, a);
                                self.confirm(pending.note(manifest_note(&list)));
                            }
                            Ok(_) => self.fail("The manifest contains no resources."),
                            Err(e) => self.fail(format!("Cannot apply this YAML: {e}")),
                        }
                    }
                },
            );
            self.create_open = open;
        }
        self.browser_prompt_window(ctx);
        self.mfa_prompt_window(ctx);
        self.confirm_window(ctx);
    }
    /// Browsers that open https links, found once per run.
    pub(crate) fn known_browsers(&mut self) -> &(Vec<browser::Browser>, Option<String>) {
        self.browsers.get_or_insert_with(browser::installed)
    }
    /// The first-use question for a browser setting, suggesting the browser Granted is set
    /// up with for that page, else the system default. The user confirms or changes it.
    pub(crate) fn browser_prompt_for(&mut self, purpose: PromptFor) -> BrowserPrompt {
        let (browsers, default) = self.known_browsers().clone();
        let sso = purpose == PromptFor::Sso;
        let granted = std::env::var_os("HOME")
            .and_then(|home| {
                std::fs::read_to_string(std::path::Path::new(&home).join(".granted/config")).ok()
            })
            .and_then(|config| browser::granted_choice(&config, &browsers, sso));
        let (browser, containers) = match granted {
            Some((id, containers)) => (Some(id), containers),
            None => (default, false),
        };
        BrowserPrompt {
            purpose,
            browser,
            containers,
            addon: browser::ContainerAddon::default(),
            focused: 0,
        }
    }
    fn browser_prompt_window(&mut self, ctx: &egui::Context) {
        let Some(mut prompt) = self.browser_prompt.take() else {
            return;
        };
        let (browsers, default) = self.known_browsers().clone();
        let sso = prompt.purpose == PromptFor::Sso;
        let (title, question, action) = if sso {
            (
                "AWS sign-in browser",
                "Which browser opens AWS SSO approval pages?",
                "Sign in",
            )
        } else {
            (
                "AWS console browser",
                "Which browser opens the AWS console?",
                "Open the console",
            )
        };
        let mut go = false;
        let open = desktop_window(ctx, title, "browser-prompt", [520., 300.], |ui| {
            dialog_title(ui, question);
            let note = if sso {
                "Use the browser where you sign in to your identity provider. Pesto remembers this; change it any time in Settings."
            } else {
                "Pesto remembers this; change it any time in Settings."
            };
            ui.label(RichText::new(note).size(12.).color(INK_DIM));
            ui.add_space(6.);
            let containers = (!sso).then_some((&mut prompt.containers, &mut prompt.addon));
            browser_picker(
                ui,
                "prompt-browser",
                &mut prompt.browser,
                containers,
                &browsers,
                default.as_deref(),
            );
            ui.add_space(12.);
            ui.add_enabled_ui(prompt.browser.is_some(), |ui| {
                go = primary_button(ui, action).clicked();
            });
        });
        // A new window can open behind the main one (always, at startup): bring it forward
        // over its first frames, until macOS has it on screen.
        if prompt.focused < 3 {
            prompt.focused += 1;
            ctx.send_viewport_cmd_to(
                egui::ViewportId::from_hash_of("browser-prompt"),
                egui::ViewportCommand::Focus,
            );
            ctx.request_repaint();
        }
        if go {
            match prompt.purpose {
                PromptFor::Sso => {
                    self.settings.sso_browser = prompt.browser.take();
                    self.save();
                    self.aws_sign_in();
                }
                PromptFor::Console(context) => {
                    self.settings.console_browser = prompt.browser.take();
                    self.settings.console_containers = prompt.containers;
                    self.settings.container_addon = prompt.addon;
                    self.save();
                    self.open_aws_console(context);
                }
            }
        } else if open {
            self.browser_prompt = Some(prompt);
        } else {
            // Closed without a choice: nothing waits for this sign-in or console any more.
            self.cloud.resume = None;
            self.cloud.console_after = None;
        }
    }
    fn mfa_prompt_window(&mut self, ctx: &egui::Context) {
        if let Some(requests) = &self.mfa_requests {
            match requests.try_recv() {
                Ok(request) => {
                    self.mfa_requests = None;
                    self.mfa_prompt = Some(MfaPrompt::new(&self.cloud.signing_in, request));
                    self.cloud.status = "Waiting for MFA code…".into();
                    self.say("Enter your MFA code in the window that opened.");
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => self.mfa_requests = None,
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        let Some(mut prompt) = self.mfa_prompt.take() else {
            return;
        };
        let mut go = false;
        let open = desktop_window(ctx, "AWS MFA code", "mfa-prompt", [480., 260.], |ui| {
            dialog_title(ui, &format!("MFA code for {}", prompt.profile));
            ui.label(
                RichText::new(
                    "The role this profile assumes asks for a code from your MFA device.",
                )
                .size(12.)
                .color(INK_DIM),
            );
            ui.label(
                RichText::new(&prompt.request.serial)
                    .monospace()
                    .size(11.)
                    .color(INK_FAINT),
            );
            ui.add_space(8.);
            let field = ui.add(
                egui::TextEdit::singleline(&mut *prompt.code)
                    .font(egui::TextStyle::Monospace)
                    .hint_text("123456")
                    .desired_width(160.),
            );
            if prompt.focused == 0 {
                field.request_focus();
            }
            let valid = mfa_code(&prompt.code).is_some();
            let entered = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            ui.add_space(12.);
            ui.add_enabled_ui(valid, |ui| {
                go = primary_button(ui, "Sign in").clicked() || (valid && entered);
            });
        });
        if prompt.focused < 3 {
            prompt.focused += 1;
            ctx.send_viewport_cmd_to(
                egui::ViewportId::from_hash_of("mfa-prompt"),
                egui::ViewportCommand::Focus,
            );
            ctx.request_repaint();
        }
        if let Some(code) = go.then(|| mfa_code(&prompt.code)).flatten() {
            let _ = prompt.request.reply.send(code);
            self.cloud.status = "Signing in…".into();
            self.note(self.cloud.status.clone());
        } else if open {
            self.mfa_prompt = Some(prompt);
        } else {
            self.cancel_mfa();
        }
    }
    fn cancel_mfa(&mut self) {
        self.jobs.cancel(JobKind::is_sign_in);
        self.cloud.signing_in.clear();
        self.cloud.resume = None;
        self.cloud.console_after = None;
        if matches!(aws_session_state(), AwsState::Active(_)) {
            self.cloud.profile = aws_session_profile();
        }
        self.cloud.status = "Sign-in cancelled.".into();
        self.note(self.cloud.status.clone());
    }
    fn confirm_window(&mut self, ctx: &egui::Context) {
        let Some(pending) = self.confirm.take() else {
            return;
        };
        let scope = scope_of(&pending.args);
        let production = scope.context.to_lowercase().contains("prod");
        let destructive = pending.confirm_word.is_some() || {
            let label = pending.label.to_lowercase();
            label.contains("delete") || label.contains("uninstall")
        };
        let mut decision = None;
        let open = desktop_window(
            ctx,
            "Confirm cluster operation",
            "confirm-operation",
            [570., 380.],
            |ui| {
                if production {
                    banner(ui, DANGER, "This looks like a production cluster.");
                    ui.add_space(4.);
                }
                ui.add(
                    egui::Label::new(RichText::new(&pending.label).font(display(17.)).color(INK))
                        .wrap(),
                );
                ui.add_space(6.);
                egui::Grid::new("confirm-scope")
                    .num_columns(2)
                    .spacing([14., 5.])
                    .show(ui, |ui| {
                        let mut row = |label: &str, value: &str| {
                            ui.label(RichText::new(label).color(INK_FAINT));
                            ui.label(RichText::new(value).monospace().color(INK));
                            ui.end_row();
                        };
                        row("Cluster", &scope.context);
                        row("Namespace", &scope.namespace);
                        if !scope.kubeconfig.is_empty() {
                            row("Kubeconfig", &scope.kubeconfig);
                        }
                    });
                if let Some(note) = &pending.note {
                    ui.add_space(4.);
                    banner(ui, WARN, note);
                }
                ui.add_space(8.);
                let command = pending
                    .args
                    .iter()
                    .map(|s| shell_quote(s))
                    .collect::<Vec<_>>()
                    .join(" ");
                code_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!("{} {command}", pending.program))
                                .monospace()
                                .color(INK_DIM),
                        )
                        .wrap(),
                    );
                });
                if pending.input.is_some() {
                    ui.label(
                        RichText::new("Includes the manifest or values shown in the editor.")
                            .size(12.)
                            .color(INK_FAINT),
                    );
                }
                if let Some(native) = &pending.native {
                    ui.add_space(4.);
                    ui.label(
                        RichText::new(
                            "Sent through the Kubernetes API instead of running kubectl, as:",
                        )
                        .size(12.)
                        .color(INK_FAINT),
                    );
                    code_frame().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.add(
                            egui::Label::new(
                                RichText::new(native.request_lines())
                                    .monospace()
                                    .color(INK_DIM),
                            )
                            .wrap(),
                        );
                    });
                }
                let mut allowed = true;
                if let Some(word) = &pending.confirm_word {
                    ui.add_space(8.);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.;
                        ui.label(RichText::new("Type").color(INK_DIM));
                        ui.label(RichText::new(word).monospace().color(DANGER));
                        ui.label(RichText::new("to confirm:").color(INK_DIM));
                    });
                    ui.add(
                        egui::TextEdit::singleline(&mut self.typed_confirmation)
                            .font(egui::TextStyle::Monospace)
                            .desired_width(f32::INFINITY),
                    );
                    allowed = self.typed_confirmation == *word;
                }
                ui.add_space(12.);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let (fill, text) = if destructive {
                        (DANGER, CANVAS)
                    } else {
                        (BASIL, CANVAS)
                    };
                    let confirm = egui::Button::new(
                        RichText::new("Confirm and run")
                            .font(display(13.))
                            .color(text),
                    )
                    .fill(fill)
                    .stroke(Stroke::NONE);
                    if ui.add_enabled(allowed, confirm).clicked() {
                        decision = Some(true);
                    }
                    if ghost_button(ui, "Cancel").clicked() {
                        decision = Some(false);
                    }
                });
            },
        );
        if self.focus_confirm {
            ctx.send_viewport_cmd_to(
                egui::ViewportId::from_hash_of("confirm-operation"),
                egui::ViewportCommand::Focus,
            );
            self.focus_confirm = false;
        }
        match decision {
            Some(true) => self.run_confirmed(pending),
            _ if open && decision.is_none() => self.confirm = Some(pending),
            _ => {}
        }
    }
}

// ---- Inspector building blocks ----------------------------------------------------------

/// The deep floating surface every dialog and tool window shares.
pub(crate) fn float_frame() -> egui::Frame {
    egui::Frame::NONE
        .fill(FLOAT)
        .stroke(Stroke::new(1.0_f32, STROKE.gamma_multiply(0.6)))
        .corner_radius(CornerRadius::same(12))
        .shadow(egui::Shadow {
            offset: [0, 18],
            blur: 48,
            spread: 0,
            color: Color32::from_black_alpha(170),
        })
        .inner_margin(Margin::same(20))
}
/// Sunken surface for code, logs and diffs.
fn code_frame() -> egui::Frame {
    egui::Frame::NONE
        .fill(CANVAS)
        .stroke(Stroke::new(1.0_f32, LINE))
        .corner_radius(CornerRadius::same(RADIUS))
        .inner_margin(Margin::same(10))
}
fn danger_card() -> egui::Frame {
    card()
        .fill(DANGER.gamma_multiply(0.06))
        .stroke(Stroke::new(1.0_f32, DANGER.gamma_multiply(0.35)))
}
/// Titled surface card that spans the panel width.
fn section(ui: &mut egui::Ui, title: &str, contents: impl FnOnce(&mut egui::Ui)) {
    card().show(ui, |ui| {
        ui.set_width(ui.available_width());
        eyebrow(ui, title);
        ui.add_space(2.);
        contents(ui);
    });
}
/// Tinted one-line message: errors, warnings, notes.
fn banner(ui: &mut egui::Ui, color: Color32, text: &str) {
    egui::Frame::NONE
        .fill(color.gamma_multiply(0.1))
        .corner_radius(CornerRadius::same(RADIUS_SM))
        .inner_margin(Margin::symmetric(10, 6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.add(egui::Label::new(RichText::new(text).color(color)).wrap());
        });
}
fn dialog_title(ui: &mut egui::Ui, title: &str) {
    ui.label(RichText::new(title).font(display(19.)).color(INK));
    ui.add_space(8.);
}
fn field_row(ui: &mut egui::Ui, label: &str, value: &str, mono: bool) {
    ui.label(RichText::new(label).color(INK_FAINT));
    let text = RichText::new(value).color(INK);
    ui.add(egui::Label::new(if mono { text.monospace() } else { text }).wrap());
    ui.end_row();
}
/// Filled red button for stopping what is running.
fn danger_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    ui.add(
        egui::Button::new(RichText::new(text).color(CANVAS).font(display(13.)))
            .fill(DANGER)
            .stroke(Stroke::NONE),
    )
}
fn danger_outline_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    ui.add(
        egui::Button::new(RichText::new(text).color(DANGER))
            .fill(DANGER.gamma_multiply(0.12))
            .stroke(Stroke::new(1.0_f32, DANGER.gamma_multiply(0.4))),
    )
}
/// Round ghost button with a painted ×.
fn close_button(ui: &mut egui::Ui) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(28., 28.), Sense::click());
    let hovered = response.hovered();
    if hovered {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(RADIUS_SM), RAISED);
    }
    let c = rect.center();
    let stroke = Stroke::new(1.5_f32, if hovered { INK } else { INK_DIM });
    let d = 4.5;
    ui.painter()
        .line_segment([c + egui::vec2(-d, -d), c + egui::vec2(d, d)], stroke);
    ui.painter()
        .line_segment([c + egui::vec2(-d, d), c + egui::vec2(d, -d)], stroke);
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "Close inspector")
    });
    response
        .on_hover_text("Close  (Esc)")
        .on_hover_cursor(egui::CursorIcon::PointingHand)
}
fn text_of(v: &Value) -> Option<String> {
    match v {
        Value::Null => None,
        Value::String(s) if s.is_empty() => None,
        Value::String(s) => Some(s.clone()),
        other => Some(other.to_string()),
    }
}
/// The handful of fields worth reading first, as (label, value, monospace).
fn summary_fields(v: &Value, scope: &str) -> Vec<(&'static str, String, bool)> {
    let mut out = vec![("Namespace", scope.to_owned(), false)];
    let created = v
        .pointer("/metadata/creationTimestamp")
        .and_then(Value::as_str);
    if let Some(at) = created {
        let age =
            parse_utc(at).map(|t| format!("  ·  {} ago", rows::age(now_secs().saturating_sub(t))));
        let day = at.get(..10).unwrap_or(at);
        out.push((
            "Created",
            format!("{day}{}", age.unwrap_or_default()),
            false,
        ));
    }
    if let Some(want) = v.pointer("/spec/replicas").and_then(Value::as_u64) {
        let ready = v
            .pointer("/status/readyReplicas")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        out.push(("Replicas", format!("{ready} / {want} ready"), false));
    }
    for (label, pointer, mono) in [
        ("Node", "/spec/nodeName", false),
        ("Pod IP", "/status/podIP", true),
        ("QoS", "/status/qosClass", false),
        ("Type", "/spec/type", false),
        ("Cluster IP", "/spec/clusterIP", true),
        ("Chart", "/chart", true),
        ("App version", "/app_version", true),
        ("Revision", "/revision", false),
        ("Updated", "/updated", false),
        ("API version", "/apiVersion", true),
        ("UID", "/metadata/uid", true),
    ] {
        if let Some(text) = v.pointer(pointer).and_then(text_of) {
            out.push((label, text, mono));
        }
    }
    let ports: Vec<String> = v
        .pointer("/spec/ports")
        .and_then(Value::as_array)
        .map(|ports| {
            ports
                .iter()
                .filter_map(|p| {
                    p["port"]
                        .as_u64()
                        .map(|n| format!("{n}/{}", p["protocol"].as_str().unwrap_or("TCP")))
                })
                .collect()
        })
        .unwrap_or_default();
    if !ports.is_empty() {
        out.push(("Ports", ports.join(", "), true));
    }
    out
}
/// Events among the loaded rows that concern `name`: (warning, reason, message), newest last.
fn resource_events(rows: &[Row], name: &str) -> Vec<(bool, String, String)> {
    let mut events: Vec<_> = rows
        .iter()
        .map(|r| &r.value)
        .filter(|v| {
            v["kind"] == "Event"
                && v.pointer("/involvedObject/name").and_then(Value::as_str) == Some(name)
        })
        .map(|v| {
            (
                v["type"] == "Warning",
                v["reason"].as_str().unwrap_or("Event").to_owned(),
                v["message"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect();
    let keep = events.len().saturating_sub(8);
    events.drain(..keep);
    events
}
fn contains_word(line: &str, word: &str) -> bool {
    line.as_bytes()
        .windows(word.len())
        .any(|w| w.eq_ignore_ascii_case(word.as_bytes()))
}
/// Colour of a log line by its level: errors coral, warnings amber, debug faint.
fn log_color(line: &str) -> Color32 {
    if ["error", "fatal", "panic"]
        .iter()
        .any(|w| contains_word(line, w))
    {
        DANGER
    } else if contains_word(line, "warn") {
        WARN
    } else if ["debug", "trace"].iter().any(|w| contains_word(line, w)) {
        INK_FAINT
    } else {
        INK_DIM
    }
}
/// Unified diff with calm gutters: additions green, removals coral, hunks aqua.
fn diff_lines(ui: &mut egui::Ui, text: &str) {
    ui.spacing_mut().item_spacing.y = 0.;
    let row = ui.text_style_height(&egui::TextStyle::Monospace) + 4.;
    for line in text.lines() {
        let tone =
            if line.starts_with("+++") || line.starts_with("---") || line.starts_with("diff ") {
                None
            } else if line.starts_with('+') {
                Some(OK)
            } else if line.starts_with('-') {
                Some(DANGER)
            } else if line.starts_with("@@") {
                Some(INFO)
            } else {
                None
            };
        let color = match tone {
            Some(c) => c.lerp_to_gamma(INK, 0.35),
            None if line.starts_with("+++")
                || line.starts_with("---")
                || line.starts_with("diff ") =>
            {
                INK_FAINT
            }
            None => INK_DIM,
        };
        let galley =
            ui.painter()
                .layout_no_wrap(line.to_owned(), egui::FontId::monospace(12.5), color);
        let width = (galley.size().x + 16.).max(ui.available_width());
        let (rect, _) = ui.allocate_exact_size(egui::vec2(width, row), Sense::hover());
        if let Some(c) = tone {
            ui.painter()
                .rect_filled(rect, CornerRadius::ZERO, c.gamma_multiply(0.08));
            ui.painter().rect_filled(
                egui::Rect::from_min_size(rect.min, egui::vec2(3., row)),
                CornerRadius::ZERO,
                c.gamma_multiply(0.8),
            );
        }
        ui.painter().galley(
            egui::pos2(rect.left() + 10., rect.center().y - galley.size().y / 2.),
            galley,
            color,
        );
    }
}

// Native viewports let dialogs move and grow beyond the workspace window.
// Keep an embedded fallback for headless tests and backends without multi-window support.
/// The active role request, shown only after its source credentials are ready.
pub(crate) struct MfaPrompt {
    profile: String,
    request: crate::credentials::MfaRequest,
    code: zeroize::Zeroizing<String>,
    /// Frames the window has been asked to come forward.
    focused: u8,
}
impl MfaPrompt {
    fn new(profile: &str, request: crate::credentials::MfaRequest) -> Self {
        Self {
            profile: profile.to_owned(),
            request,
            code: Default::default(),
            focused: 0,
        }
    }
}
/// An MFA one-time code: six digits, spaces ignored.
fn mfa_code(typed: &str) -> Option<zeroize::Zeroizing<String>> {
    let code: zeroize::Zeroizing<String> =
        zeroize::Zeroizing::new(typed.chars().filter(|c| !c.is_whitespace()).collect());
    (code.len() == 6 && code.chars().all(|c| c.is_ascii_digit())).then_some(code)
}
/// Which browser setting a first-use question is for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PromptFor {
    Sso,
    /// The console, for this context's cluster.
    Console(String),
}
/// The browser chosen in a first-use question, before it is saved.
pub(crate) struct BrowserPrompt {
    purpose: PromptFor,
    browser: Option<String>,
    containers: bool,
    addon: browser::ContainerAddon,
    /// Frames the window has been asked to come forward.
    focused: u8,
}
/// Picks a browser from `browsers` and, when `containers` is given and the choice is
/// Firefox, whether to use containers and with which add-on. True when anything changed.
fn browser_picker(
    ui: &mut egui::Ui,
    id: &str,
    choice: &mut Option<String>,
    containers: Option<(&mut bool, &mut browser::ContainerAddon)>,
    browsers: &[browser::Browser],
    default: Option<&str>,
) -> bool {
    let label = |id: &str| {
        let name = browsers
            .iter()
            .find(|b| b.bundle_id == id)
            .map_or(id, |b| b.name.as_str());
        if Some(id) == default {
            format!("{name} (system default)")
        } else {
            name.to_owned()
        }
    };
    let before = choice.clone();
    egui::ComboBox::from_id_salt(id)
        .width(260.)
        .selected_text(choice.as_deref().map_or("Choose a browser".into(), label))
        .show_ui(ui, |ui| {
            for b in browsers {
                ui.selectable_value(choice, Some(b.bundle_id.clone()), label(&b.bundle_id));
            }
        });
    if browsers.is_empty() {
        ui.label(
            RichText::new("No browser that opens https links was found.")
                .size(12.)
                .color(WARN),
        );
    }
    let mut changed = before != *choice;
    if let Some((containers, addon)) = containers {
        if choice.as_deref() == Some(browser::FIREFOX) {
            let before = (*containers, *addon);
            ui.checkbox(containers, "Open each profile in its own Firefox container");
            if *containers {
                ui.horizontal(|ui| {
                    for option in [
                        browser::ContainerAddon::Granted,
                        browser::ContainerAddon::OpenUrlInContainer,
                    ] {
                        ui.radio_value(addon, option, option.label());
                    }
                });
                ui.label(RichText::new(format!("Needs the {} add-on in Firefox. The container is named after the AWS profile, so it is shared with Granted's.", addon.label())).size(12.).color(INK_FAINT));
            }
            changed |= before != (*containers, *addon);
        }
    }
    changed
}
/// The feature list in the project repository on GitHub.
const FEATURE_STATUS_URL: &str =
    "https://github.com/sysadmin-pt/pesto-app/blob/main/FEATURE-STATUS.md";
/// Sections of the settings window.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum SettingsTab {
    #[default]
    Connection,
    Eks,
    About,
    Licenses,
}
impl SettingsTab {
    fn label(self) -> &'static str {
        match self {
            SettingsTab::Connection => "Connection",
            SettingsTab::Eks => "Amazon EKS",
            SettingsTab::About => "About",
            SettingsTab::Licenses => "Licenses",
        }
    }
}
/// Licences of what is compiled into Pesto besides Rust crates: (name, what it does, licence, text).
const BUILT_IN: [(&str, &str, &str, &str); 3] = [
    (
        "Ghostty",
        "Terminal emulation (libghostty-vt)",
        "MIT",
        include_str!("../vendor/native/LICENSE-ghostty"),
    ),
    (
        "libghostty-rs",
        "Rust bindings for libghostty",
        "MIT",
        include_str!("../vendor/libghostty-rs-575ed6b/LICENSE"),
    ),
    (
        "Geist and Geist Mono",
        "Interface and code typefaces",
        "SIL Open Font License 1.1",
        include_str!("../assets/fonts/OFL.txt"),
    ),
];
/// The crate licence file the DMG ships in `Pesto.app/Contents/Resources`, when running from there.
fn third_party_licences() -> Option<std::path::PathBuf> {
    let exe = std::env::current_exe()
        .and_then(std::fs::canonicalize)
        .ok()?;
    let path = exe
        .parent()?
        .parent()?
        .join("Resources/THIRD-PARTY-LICENSES.txt");
    path.is_file().then_some(path)
}
/// A licence's full text, folded until asked for.
fn licence_text(ui: &mut egui::Ui, id: &str, text: &str) {
    egui::CollapsingHeader::new(RichText::new("Licence text").size(12.).color(INK_DIM))
        .id_salt(id)
        .show(ui, |ui| {
            ui.add(
                egui::Label::new(
                    RichText::new(text.trim())
                        .monospace()
                        .size(11.)
                        .color(INK_DIM),
                )
                .wrap(),
            );
        });
}
impl crate::App {
    fn licences_tab(&mut self, ui: &mut egui::Ui) {
        eyebrow(ui, "Pesto");
        ui.label(RichText::new("MIT License. Copyright (c) 2026 Pesto contributors.").color(INK));
        licence_text(ui, "licence-pesto", include_str!("../LICENSE"));
        ui.add_space(12.);
        eyebrow(ui, "Built in");
        for (name, what, licence, text) in BUILT_IN {
            ui.add_space(4.);
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(name).color(INK));
                ui.label(
                    RichText::new(format!("{what}. {licence}."))
                        .size(12.)
                        .color(INK_DIM),
                );
            });
            licence_text(ui, name, text);
        }
        ui.add_space(12.);
        eyebrow(ui, "Rust libraries");
        ui.label(RichText::new("Pesto links open-source Rust crates under permissive licences (MIT, Apache-2.0, BSD and similar). The full list with every licence text ships with the app as THIRD-PARTY-LICENSES.txt.").size(12.).color(INK_DIM));
        match third_party_licences() {
            Some(path) => {
                if ghost_button(ui, "Open the full list").clicked() {
                    // `open -t` shows it in the default text editor; reap it off the UI thread.
                    match std::process::Command::new("/usr/bin/open")
                        .arg("-t")
                        .arg(&path)
                        .spawn()
                    {
                        Ok(mut child) => {
                            std::thread::spawn(move || child.wait());
                        }
                        Err(e) => self.fail(format!("Could not open {}: {e}", path.display())),
                    }
                }
            }
            None => {
                ui.label(RichText::new("This build is not running from Pesto.app, so the list is not here; the DMG build writes it.").size(12.).color(INK_FAINT));
            }
        }
    }
}
pub(crate) fn desktop_window(
    ctx: &egui::Context,
    title: &str,
    id: &str,
    size: [f32; 2],
    mut contents: impl FnMut(&mut egui::Ui),
) -> bool {
    let mut open = true;
    ctx.show_viewport_immediate(
        egui::ViewportId::from_hash_of(id),
        egui::ViewportBuilder::default()
            .with_title(title)
            .with_inner_size(size)
            .with_min_inner_size([460., 240.])
            .with_resizable(true)
            .with_decorations(true),
        |ctx, class| {
            if class == egui::ViewportClass::Embedded {
                egui::Window::new(title)
                    .id(egui::Id::new(id))
                    .open(&mut open)
                    .frame(float_frame())
                    .default_size(size)
                    .min_size([460., 240.])
                    .resizable(true)
                    .collapsible(false)
                    .show(ctx, |ui| contents(ui));
            } else {
                open = !ctx.input(|input| input.viewport().close_requested());
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE.fill(FLOAT).inner_margin(Margin::same(22)))
                    .show(ctx, |ui| contents(ui));
            }
        },
    );
    open
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn editing_yaml_invalidates_completed_and_pending_yaml_previews() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let mut app = App::default();
        app.detail = "kind: Pod".into();
        let frame = |app: &mut App, events| {
            let _ = ctx.run(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| app.yaml_tab(ui));
                },
            );
        };
        // Focus the editor without changing its contents.
        app.job_done(JobKind::Diff, String::new());
        frame(&mut app, vec![]);
        frame(
            &mut app,
            vec![egui::Event::Key {
                key: egui::Key::Tab,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Default::default(),
            }],
        );
        assert_eq!(app.diff, "No differences.");
        frame(&mut app, vec![egui::Event::Text("x".into())]);
        assert_ne!(app.detail, "kind: Pod");
        assert!(app.diff.is_empty());

        for result in [Ok("stale output".into()), Err("stale error".into())] {
            app.jobs
                .start_task(&ctx, JobKind::Diff, "fake", vec![], true, move |_| result);
            frame(&mut app, vec![egui::Event::Text("y".into())]);
            assert!(!app.jobs.running(JobKind::Diff));
            app.poll();
            assert!(app.diff.is_empty());
            assert!(!app.message_is_error);
        }
    }

    #[test]
    fn yaml_preview_errors_expire_without_removing_other_messages() {
        let mut app = App::default();
        app.fail("unrelated");
        app.job_failed(JobKind::Diff, "invalid manifest".into());
        app.job_done(JobKind::Detail, "kind: Service".into());
        assert!(app.message.is_empty() && !app.message_is_error);
        assert_eq!(app.toasts.len(), 1);
        assert_eq!(app.toasts[0].text, "unrelated");

        app.job_failed(JobKind::Diff, "old error".into());
        app.fail("new error");
        app.invalidate_preview();
        assert_eq!(app.message, "new error");
        assert!(app.message_is_error);
        assert_eq!(app.toasts.len(), 2);
    }

    #[test]
    fn replacing_yaml_clears_the_yaml_preview() {
        let mut app = App::default();
        app.job_done(JobKind::Diff, "previous output".into());
        app.job_done(JobKind::Detail, "kind: Service".into());
        assert!(app.diff.is_empty());
    }

    #[test]
    fn the_console_opens_for_the_clicked_cluster_not_the_open_one() {
        let mut app = crate::App::default();
        app.settings.context = "open".into();
        app.settings
            .aws_profiles
            .insert("open".into(), "account-a".into());
        app.settings
            .aws_profiles
            .insert("clicked".into(), "account-b".into());
        app.settings.console_browser = None;
        app.open_aws_console("clicked".into());
        let prompt = app
            .browser_prompt
            .as_ref()
            .expect("asks for the console browser");
        assert_eq!(prompt.purpose, PromptFor::Console("clicked".into()));
        app.browser_prompt = None;
        app.open_aws_console("not-from-aws".into());
        assert!(app.browser_prompt.is_none());
    }
    #[test]
    fn cancelling_mfa_keeps_only_the_original_unexpired_session() {
        let _guard = crate::backend::tests::AWS_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut app = App::default();
        app.settings
            .aws_profiles
            .insert("target".into(), "next".into());
        set_aws_session(
            "AWS_ACCESS_KEY_ID=test\nAWS_SECRET_ACCESS_KEY=test\n",
            "old",
        )
        .unwrap();
        let generation = aws_session_generation();
        app.begin_aws_sign_in("next", true);
        assert!(app
            .aws_env("kubectl", &["--context".into(), "target".into()])
            .is_empty());
        app.cancel_mfa();
        assert_eq!(app.cloud.profile, "old");
        assert_eq!(aws_session_profile(), "old");
        assert_eq!(aws_session_generation(), generation);
        assert!(!aws_session_env().is_empty());

        app.begin_aws_sign_in("next", true);
        set_aws_expiry(1);
        app.cancel_mfa();
        assert!(aws_session_env().is_empty());
        clear_aws_session();
    }

    #[test]
    fn mfa_codes_are_six_digits() {
        assert_eq!(
            mfa_code(" 123 456 ").as_deref().map(String::as_str),
            Some("123456")
        );
        for bad in ["12345", "1234567", "12345a", ""] {
            assert!(mfa_code(bad).is_none(), "{bad}");
        }
    }
    #[test]
    fn log_lines_are_coloured_by_level() {
        assert_eq!(log_color("2026-11-22 ERROR db down"), DANGER);
        assert_eq!(log_color("level=error msg=x"), DANGER);
        assert_eq!(log_color("[Warning] slow"), WARN);
        assert_eq!(log_color("DEBUG tick"), INK_FAINT);
        assert_eq!(log_color("listening on :8080"), INK_DIM);
    }
    fn key(ctx: &egui::Context, app: &mut App, key: egui::Key) {
        let event = egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        };
        let _ = ctx.run(
            egui::RawInput {
                events: vec![event],
                ..Default::default()
            },
            |ctx| app.details(ctx),
        );
    }
    #[test]
    fn inspector_keys_switch_tabs_and_escape_closes() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let mut app = App::default();
        app.demo = true;
        app.page = Page::Resource("pods");
        app.open_detail(demo("pods")[0].clone());
        key(&ctx, &mut app, egui::Key::L);
        assert!(app.detail_tab == Tab::Logs && !app.logs.is_empty());
        key(&ctx, &mut app, egui::Key::Escape);
        assert!(app.selected.is_none());
    }
    #[test]
    fn summary_reads_replicas_and_age() {
        let v = serde_json::json!({
            "metadata": {"creationTimestamp": "2026-11-03T09:00:00Z"},
            "spec": {"replicas": 3}, "status": {"readyReplicas": 2}
        });
        let fields = summary_fields(&v, "web");
        assert!(fields
            .iter()
            .any(|(l, v, _)| *l == "Replicas" && v == "2 / 3 ready"));
        assert!(fields
            .iter()
            .any(|(l, v, _)| *l == "Created" && v.contains("ago")));
    }
}
