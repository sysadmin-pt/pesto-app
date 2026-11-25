//! Command palette (Cmd/Ctrl+K): fuzzy jump to pages, loaded resources, namespaces,
//! cluster contexts and app actions. The primary way to move around Pesto.
use super::*;
use crate::icons::{self, Icon};
use eframe::egui::{text::LayoutJob, Align, FontId, Key, Modifiers, RichText, TextFormat};

/// Scores how well `query` fuzzy-matches `text`. `None` when the query's characters do not
/// all appear in order. Higher is better. The second value holds the matched character
/// indices of `text` (char positions, not bytes), for highlighting.
///
/// Spaces in the query are ignored, matching is case-insensitive, and matches that start
/// words, run consecutively or sit at the very start score higher; long gaps and long texts
/// score a little lower.
pub fn fuzzy(query: &str, text: &str) -> Option<(i32, Vec<usize>)> {
    let query: Vec<char> = query
        .chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect();
    if query.is_empty() {
        return Some((0, Vec::new()));
    }
    let chars: Vec<char> = text.chars().collect();
    let lower: Vec<char> = chars
        .iter()
        .map(|c| c.to_lowercase().next().unwrap_or(*c))
        .collect();
    let boundary = |i: usize| {
        i == 0
            || matches!(chars[i - 1], ' ' | '-' | '_' | '.' | '/' | ':')
            || (chars[i - 1].is_lowercase() && chars[i].is_uppercase())
    };
    let mut best: Option<(i32, Vec<usize>)> = None;
    // Try every place the first character occurs, then match the rest greedily from there,
    // preferring a later word start over an earlier mid-word hit for each character.
    for start in (0..lower.len()).filter(|&i| lower[i] == query[0]) {
        let mut hits = vec![start];
        let mut at = start + 1;
        for &q in &query[1..] {
            let next = (at..lower.len()).filter(|&i| lower[i] == q);
            let mut candidates = next.clone();
            let Some(first) = candidates.next() else {
                hits.clear();
                break;
            };
            // Consecutive wins outright; otherwise a word start beats the nearest hit.
            let pick = if first == at {
                first
            } else {
                next.clone().find(|&i| boundary(i)).unwrap_or(first)
            };
            hits.push(pick);
            at = pick + 1;
        }
        if hits.is_empty() {
            continue;
        }
        let mut score = 0;
        for (n, &i) in hits.iter().enumerate() {
            score += 16;
            if boundary(i) {
                score += 12;
            }
            if n > 0 {
                let gap = i - hits[n - 1] - 1;
                if gap == 0 {
                    score += 18;
                } else {
                    score -= (gap as i32).min(12);
                }
            }
        }
        if start == 0 {
            score += 10;
        }
        score -= (chars.len() as i32 - query.len() as i32).max(0) / 6;
        if best.as_ref().is_none_or(|(b, _)| score > *b) {
            best = Some((score, hits));
        }
    }
    best
}

/// Builds a text layout with the matched characters in basil.
fn highlighted(text: &str, matches: &[usize], font: FontId, color: Color32) -> LayoutJob {
    let mut job = LayoutJob::default();
    let mut run = String::new();
    let mut run_hit = false;
    let flush = |job: &mut LayoutJob, run: &mut String, hit: bool| {
        if !run.is_empty() {
            let format = TextFormat {
                font_id: font.clone(),
                color: if hit { BASIL } else { color },
                ..Default::default()
            };
            job.append(run, 0., format);
            run.clear();
        }
    };
    for (i, c) in text.chars().enumerate() {
        let hit = matches.contains(&i);
        if hit != run_hit {
            flush(&mut job, &mut run, run_hit);
            run_hit = hit;
        }
        run.push(c);
    }
    flush(&mut job, &mut run, run_hit);
    job
}

#[derive(Default)]
pub struct Palette {
    pub open: bool,
    pub query: String,
    pub selected: usize,
    /// Selection moved by keyboard this frame: scroll it into view.
    scroll: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    Refresh,
    Settings,
    Catalog,
    Cloud,
    Tools,
    History,
    ToggleRail,
    Create,
    Demo,
}

#[derive(Clone, PartialEq, Debug)]
pub enum Target {
    Page(Page),
    Row(usize),
    Namespace(String),
    Context(String),
    Action(Action),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Section {
    Pages,
    Resources,
    Clusters,
    Namespaces,
    Actions,
}

pub struct Hit {
    section: Section,
    label: String,
    detail: String,
    icon: Icon,
    /// Tint for the icon well; namespaces use their stable hue.
    tint: Option<Color32>,
    hint: Option<String>,
    target: Target,
    score: i32,
    matches: Vec<usize>,
}

/// Platform name of the command key, for hints.
pub fn cmd() -> &'static str {
    if cfg!(target_os = "macos") {
        "⌘"
    } else {
        "Ctrl "
    }
}

impl App {
    pub(crate) fn toggle_palette(&mut self) {
        if self.palette.open {
            self.palette.open = false;
        } else {
            self.palette = Palette {
                open: true,
                ..Default::default()
            };
        }
    }

    /// Everything the palette can offer for the current query, grouped and ranked.
    fn palette_hits(&self) -> Vec<Hit> {
        let query = self.palette.query.trim();
        let empty = query.is_empty();
        let mut groups: Vec<(Section, Vec<Hit>)> = Vec::new();
        let mut add = |section: Section, cap: usize, mut hits: Vec<Hit>| {
            hits.sort_by_key(|h| std::cmp::Reverse(h.score));
            hits.truncate(cap);
            if !hits.is_empty() {
                groups.push((section, hits));
            }
        };
        let score = |text: &str| fuzzy(query, text);

        // Pages. With no query, the handful people jump to most.
        const COMMON: [&str; 6] = [
            "overview",
            "pods",
            "deployments",
            "services",
            "nodes",
            "events",
        ];
        let mut pages = Vec::new();
        for (group, items) in CATEGORIES {
            for (label, key) in *items {
                if empty && !COMMON.contains(key) {
                    continue;
                }
                let Some((s, m)) = score(label) else { continue };
                let page = Page::from_key(key);
                let quick = crate::QUICK_PAGES.iter().position(|k| k == key);
                pages.push(Hit {
                    section: Section::Pages,
                    label: (*label).into(),
                    detail: if page == self.page {
                        "current page".into()
                    } else {
                        crate::views::group_title(group)
                    },
                    icon: icons::for_page(key),
                    tint: None,
                    hint: quick.map(|n| format!("{}{}", cmd(), n + 1)),
                    target: Target::Page(page),
                    score: s - COMMON.iter().position(|k| k == key).unwrap_or(0) as i32,
                    matches: m,
                });
            }
        }
        add(Section::Pages, 6, pages);

        // Loaded resources on the current page.
        if !matches!(self.page, Page::Catalog | Page::Cloud) {
            let icon = match self.page {
                Page::Overview => icons::for_page("pods"),
                Page::Helm => Icon::Helm,
                page => icons::for_page(page.resource()),
            };
            let mut rows = Vec::new();
            for (i, row) in self.rows.iter().enumerate() {
                let Some((s, m)) = score(&row.name) else {
                    continue;
                };
                let mut detail = row.namespace.clone();
                if !row.status.is_empty() {
                    if !detail.is_empty() {
                        detail.push_str("  ·  ");
                    }
                    detail.push_str(&row.status);
                }
                rows.push(Hit {
                    section: Section::Resources,
                    label: row.name.clone(),
                    detail,
                    icon,
                    tint: Some(if row.healthy { OK } else { WARN }),
                    hint: None,
                    target: Target::Row(i),
                    score: s,
                    matches: m,
                });
            }
            add(Section::Resources, if empty { 5 } else { 8 }, rows);
        }

        // Cluster contexts.
        let mut clusters = Vec::new();
        for context in &self.contexts {
            let Some((s, m)) = score(context) else {
                continue;
            };
            let current = !self.demo && self.settings.context == *context;
            let favorite = self.settings.favorites.contains(context);
            clusters.push(Hit {
                section: Section::Clusters,
                label: context.clone(),
                detail: if current {
                    "connected".into()
                } else {
                    String::new()
                },
                icon: if favorite { Icon::Star } else { Icon::Server },
                tint: current.then_some(BASIL),
                hint: None,
                target: Target::Context(context.clone()),
                score: s + if favorite { 4 } else { 0 } + if current { 2 } else { 0 },
                matches: m,
            });
        }
        add(Section::Clusters, 5, clusters);

        // Namespaces (only meaningful on pages that list namespaced things).
        if !matches!(self.page, Page::Catalog | Page::Cloud) {
            let mut namespaces = Vec::new();
            for ns in &self.namespaces {
                let Some((s, m)) = score(ns) else { continue };
                let all = ns == ALL_NAMESPACES;
                namespaces.push(Hit {
                    section: Section::Namespaces,
                    label: ns.clone(),
                    detail: if *ns == self.namespace {
                        "current".into()
                    } else {
                        String::new()
                    },
                    icon: Icon::Layers,
                    tint: Some(if all { INK_DIM } else { hue_for(ns) }),
                    hint: None,
                    target: Target::Namespace(ns.clone()),
                    score: s + if all { 1 } else { 0 },
                    matches: m,
                });
            }
            add(Section::Namespaces, 5, namespaces);
        }

        // Actions.
        let lists = !matches!(self.page, Page::Catalog | Page::Cloud);
        let mut actions: Vec<(&str, Icon, Option<String>, Action)> = vec![
            ("Refresh", Icon::Refresh, None, Action::Refresh),
            (
                "Settings",
                Icon::Gear,
                Some(format!("{},", cmd())),
                Action::Settings,
            ),
            ("All clusters", Icon::Grid, None, Action::Catalog),
            ("Cloud connections", Icon::Cloud, None, Action::Cloud),
            ("Tools", Icon::Prompt, None, Action::Tools),
            ("Command history", Icon::History, None, Action::History),
            (
                "Toggle sidebar labels",
                Icon::Rail,
                Some("[".into()),
                Action::ToggleRail,
            ),
        ];
        if lists {
            actions.insert(1, ("Create resource", Icon::Plus, None, Action::Create));
        }
        if !self.demo {
            actions.push(("Explore demo workspace", Icon::Pulse, None, Action::Demo));
        }
        let actions = actions
            .into_iter()
            .filter_map(|(label, icon, hint, action)| {
                let (s, m) = score(label)?;
                Some(Hit {
                    section: Section::Actions,
                    label: label.into(),
                    detail: String::new(),
                    icon,
                    tint: None,
                    hint,
                    target: Target::Action(action),
                    score: s,
                    matches: m,
                })
            })
            .collect();
        add(Section::Actions, if empty { 4 } else { 5 }, actions);

        if !empty {
            // Best section first; within a section the order is already by score.
            groups.sort_by(|a, b| b.1[0].score.cmp(&a.1[0].score));
        }
        groups.into_iter().flat_map(|(_, hits)| hits).collect()
    }

    fn palette_run(&mut self, target: Target) {
        self.palette.open = false;
        match target {
            Target::Page(page) => {
                if page != self.page {
                    self.select_page(page);
                }
            }
            Target::Row(i) => {
                if let Some(row) = self.rows.get(i) {
                    let value = row.value.clone();
                    self.open_detail(value);
                }
            }
            Target::Namespace(ns) => self.set_namespace(ns),
            Target::Context(context) => self.cluster_open(context),
            Target::Action(action) => match action {
                Action::Refresh => self.refresh(),
                Action::Settings => self.open_settings(),
                Action::Catalog => self.select_page(Page::Catalog),
                Action::Cloud => self.select_page(Page::Cloud),
                Action::Tools => self.tools_open = true,
                Action::History => self.history_open = true,
                Action::ToggleRail => self.rail_expanded = !self.rail_expanded,
                Action::Create => self.create_open = true,
                Action::Demo => {
                    self.demo = true;
                    self.select_page(Page::Overview);
                }
            },
        }
    }

    /// Changes the namespace filter and reloads, as the toolbar selector does.
    pub(crate) fn set_namespace(&mut self, ns: String) {
        if self.namespace == ns {
            return;
        }
        self.namespace = ns;
        if self.namespace != ALL_NAMESPACES {
            self.helm_namespace = self.namespace.clone();
        }
        self.refresh();
    }

    /// Keyboard handling while the palette is open. Runs before any panel so arrows and
    /// Enter never reach the list underneath.
    pub(crate) fn palette_keys(&mut self, ctx: &egui::Context) {
        let (down, up, enter, escape) = ctx.input_mut(|i| {
            let none = Modifiers::NONE;
            (
                i.consume_key(none, Key::ArrowDown) || i.consume_key(Modifiers::CTRL, Key::N),
                i.consume_key(none, Key::ArrowUp) || i.consume_key(Modifiers::CTRL, Key::P),
                i.consume_key(none, Key::Enter),
                i.consume_key(none, Key::Escape),
            )
        });
        if escape {
            self.palette.open = false;
            return;
        }
        let count = self.palette_hits().len();
        if count == 0 {
            return;
        }
        if down {
            self.palette.selected = (self.palette.selected + 1) % count;
            self.palette.scroll = true;
        }
        if up {
            self.palette.selected = (self.palette.selected + count - 1) % count;
            self.palette.scroll = true;
        }
        if enter {
            let selected = self.palette.selected.min(count - 1);
            if let Some(hit) = self.palette_hits().into_iter().nth(selected) {
                self.palette_run(hit.target);
            }
        }
    }

    pub(crate) fn palette_ui(&mut self, ctx: &egui::Context) {
        if !self.palette.open {
            return;
        }
        let screen = ctx.screen_rect();
        // Scrim: dims the workspace and closes the palette when clicked.
        let scrim = egui::Area::new(egui::Id::new("palette-scrim"))
            .order(egui::Order::Foreground)
            .fixed_pos(screen.min)
            .constrain(false)
            .show(ctx, |ui| {
                ui.set_min_size(screen.size());
                ui.interact(
                    screen,
                    egui::Id::new("palette-scrim-click"),
                    egui::Sense::click(),
                )
                .clicked()
            });
        ctx.layer_painter(scrim.response.layer_id).rect_filled(
            screen,
            0.,
            Color32::from_black_alpha(185),
        );
        if scrim.inner {
            self.palette.open = false;
            return;
        }

        let width = (screen.width() - 48.).min(640.);
        let top = screen.top() + (screen.height() * 0.13).max(72.);
        let list_max = (screen.bottom() - top - 140.).clamp(160., 420.);
        let mut hits = self.palette_hits();
        let mut run = None;
        let area = egui::Area::new(egui::Id::new("palette"))
            .order(egui::Order::Foreground)
            .fixed_pos(egui::pos2(screen.center().x - width / 2., top))
            .show(ctx, |ui| {
                ui.set_width(width);
                egui::Frame::NONE
                    .fill(FLOAT)
                    .stroke(egui::Stroke::new(1.0_f32, STROKE.gamma_multiply(0.7)))
                    .corner_radius(14)
                    .shadow(egui::Shadow {
                        offset: [0, 24],
                        blur: 64,
                        spread: 0,
                        color: Color32::from_black_alpha(190),
                    })
                    .show(ui, |ui| {
                        ui.set_width(width);
                        ui.spacing_mut().item_spacing = egui::vec2(0., 0.);
                        // Search field.
                        egui::Frame::NONE
                            .inner_margin(egui::Margin { left: 16, right: 14, top: 13, bottom: 12 })
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 10.;
                                    icons::show(ui, Icon::Search, 18., INK_DIM);
                                    let field_width = ui.available_width() - 44.;
                                    let before = self.palette.query.clone();
                                    let edit = ui.add(
                                        egui::TextEdit::singleline(&mut self.palette.query)
                                            .id(egui::Id::new("palette-query"))
                                            .frame(false)
                                            .font(FontId::proportional(16.))
                                            .text_color(INK)
                                            .hint_text(
                                                RichText::new("Jump to a page, resource, namespace, cluster…")
                                                    .color(INK_FAINT)
                                                    .size(16.),
                                            )
                                            .desired_width(field_width)
                                            .margin(egui::vec2(0., 2.)),
                                    );
                                    if !edit.has_focus() {
                                        edit.request_focus();
                                    }
                                    if self.palette.query != before {
                                        self.palette.selected = 0;
                                        hits = self.palette_hits();
                                    }
                                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                                        kbd(ui, "esc");
                                    });
                                });
                            });
                        hairline(ui);
                        let selected = self.palette.selected.min(hits.len().saturating_sub(1));
                        let scroll = std::mem::take(&mut self.palette.scroll);
                        let pointer_moved = ui.input(|i| i.pointer.delta() != egui::Vec2::ZERO);
                        egui::ScrollArea::vertical()
                            .max_height(list_max)
                            .auto_shrink([false, true])
                            .show(ui, |ui| {
                                egui::Frame::NONE.inner_margin(egui::Margin::symmetric(8, 6)).show(ui, |ui| {
                                    if hits.is_empty() {
                                        ui.add_space(18.);
                                        ui.vertical_centered(|ui| {
                                            ui.label(RichText::new("No matches").color(INK_DIM));
                                            ui.add_space(4.);
                                            ui.label(
                                                RichText::new("Try fewer letters, or a namespace or cluster name.")
                                                    .size(12.)
                                                    .color(INK_FAINT),
                                            );
                                        });
                                        ui.add_space(18.);
                                    }
                                    let mut last = None;
                                    for (i, hit) in hits.iter().enumerate() {
                                        if last != Some(hit.section) {
                                            if last.is_some() {
                                                ui.add_space(6.);
                                            }
                                            section_eyebrow(ui, hit.section, &self.title());
                                            last = Some(hit.section);
                                        }
                                        let response = palette_row(ui, hit, i == selected);
                                        if i == selected && scroll {
                                            response.scroll_to_me(None);
                                        }
                                        if response.hovered() && pointer_moved {
                                            self.palette.selected = i;
                                        }
                                        if response.clicked() {
                                            run = Some(i);
                                        }
                                    }
                                });
                            });
                        hairline(ui);
                        // Footer: how to drive it.
                        egui::Frame::NONE
                            .inner_margin(egui::Margin { left: 16, right: 16, top: 8, bottom: 9 })
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 6.;
                                    let hint = |ui: &mut egui::Ui, key: &str, what: &str| {
                                        kbd(ui, key);
                                        ui.label(RichText::new(what).size(11.5).color(INK_FAINT));
                                        ui.add_space(8.);
                                    };
                                    hint(ui, "↑↓", "move");
                                    hint(ui, "enter", "open");
                                    hint(ui, "esc", "close");
                                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                                        let n = hits.len();
                                        ui.label(
                                            RichText::new(if n == 1 { "1 result".into() } else { format!("{n} results") })
                                                .size(11.5)
                                                .color(INK_FAINT),
                                        );
                                    });
                                });
                            });
                    });
            });
        ctx.move_to_top(area.response.layer_id);
        if let Some(i) = run {
            if let Some(hit) = hits.into_iter().nth(i) {
                self.palette_run(hit.target);
            }
        }
    }
}

fn hairline(ui: &mut egui::Ui) {
    let (rect, _) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 1.), egui::Sense::hover());
    ui.painter()
        .rect_filled(rect, 0., STROKE.gamma_multiply(0.45));
}

fn section_eyebrow(ui: &mut egui::Ui, section: Section, page: &str) {
    let text = match section {
        Section::Pages => "Pages".to_owned(),
        Section::Resources => format!("Loaded · {page}"),
        Section::Clusters => "Clusters".to_owned(),
        Section::Namespaces => "Namespaces".to_owned(),
        Section::Actions => "Actions".to_owned(),
    };
    ui.add_space(4.);
    ui.horizontal(|ui| {
        ui.add_space(10.);
        eyebrow(ui, &text);
    });
    ui.add_space(3.);
}

fn palette_row(ui: &mut egui::Ui, hit: &Hit, selected: bool) -> egui::Response {
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 36.), egui::Sense::click());
    let painter = ui.painter();
    if selected {
        painter.rect_filled(rect, 8., BASIL.gamma_multiply(0.09));
        painter.rect_filled(
            egui::Rect::from_min_size(rect.left_top() + egui::vec2(0., 9.), egui::vec2(2.5, 18.)),
            2.,
            BASIL,
        );
    } else if response.hovered() {
        painter.rect_filled(rect, 8., RAISED);
    }
    // Icon well.
    let well = egui::Rect::from_center_size(
        egui::pos2(rect.left() + 24., rect.center().y),
        egui::vec2(26., 26.),
    );
    let tint = hit.tint.unwrap_or(if selected { BASIL } else { INK_DIM });
    painter.rect_filled(
        well,
        7.,
        if selected {
            BASIL.gamma_multiply(0.14)
        } else {
            tint.gamma_multiply(0.1)
        },
    );
    icons::paint(
        painter,
        well.shrink(6.),
        hit.icon,
        if hit.tint.is_some() {
            tint
        } else if selected {
            BASIL
        } else {
            INK_DIM
        },
    );
    // Label with match highlight, then quiet detail.
    let x = well.right() + 12.;
    let right_reserve = if hit.hint.is_some() { 74. } else { 16. };
    let label_max = (rect.right() - right_reserve - x).max(40.);
    let job = {
        let mut job = highlighted(&hit.label, &hit.matches, FontId::proportional(13.5), INK);
        job.wrap.max_width = label_max * 0.66;
        job.wrap.max_rows = 1;
        job.wrap.break_anywhere = true;
        job.wrap.overflow_character = Some('…');
        job
    };
    let galley = ui.fonts(|f| f.layout_job(job));
    let label_pos = egui::pos2(x, rect.center().y - galley.size().y / 2.);
    let label_w = galley.size().x;
    ui.painter().galley(label_pos, galley, INK);
    if !hit.detail.is_empty() {
        let detail_x = x + label_w + 10.;
        let max = rect.right() - right_reserve - detail_x;
        if max > 30. {
            let job = LayoutJob {
                wrap: egui::text::TextWrapping {
                    max_width: max,
                    max_rows: 1,
                    break_anywhere: true,
                    overflow_character: Some('…'),
                },
                ..LayoutJob::simple_singleline(
                    hit.detail.clone(),
                    FontId::proportional(12.),
                    INK_FAINT,
                )
            };
            let galley = ui.fonts(|f| f.layout_job(job));
            ui.painter().galley(
                egui::pos2(detail_x, rect.center().y - galley.size().y / 2.),
                galley,
                INK_FAINT,
            );
        }
    }
    if let Some(hint) = &hit.hint {
        let mut child = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(egui::Rect::from_min_max(
                    egui::pos2(rect.right() - 70., rect.top()),
                    egui::pos2(rect.right() - 10., rect.bottom()),
                ))
                .layout(egui::Layout::right_to_left(Align::Center)),
        );
        kbd(&mut child, hint);
    } else if selected {
        let mut child = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(egui::Rect::from_min_max(
                    egui::pos2(rect.right() - 70., rect.top()),
                    egui::pos2(rect.right() - 10., rect.bottom()),
                ))
                .layout(egui::Layout::right_to_left(Align::Center)),
        );
        child.label(RichText::new("open").size(11.).color(INK_FAINT));
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

#[cfg(test)]
mod tests {
    use super::fuzzy;

    fn score(q: &str, t: &str) -> i32 {
        fuzzy(q, t).map(|(s, _)| s).unwrap_or(i32::MIN)
    }

    #[test]
    fn empty_query_matches_everything() {
        assert_eq!(fuzzy("", "Pods"), Some((0, vec![])));
        assert_eq!(fuzzy("   ", "anything"), Some((0, vec![])));
    }

    #[test]
    fn characters_must_appear_in_order() {
        assert!(fuzzy("pds", "Pods").is_some());
        assert!(fuzzy("spd", "Pods").is_none());
        assert!(fuzzy("x", "Pods").is_none());
        assert!(fuzzy("pods!", "Pods").is_none());
    }

    #[test]
    fn matching_ignores_case_and_query_spaces() {
        assert!(fuzzy("CONFIG", "configmaps").is_some());
        assert!(fuzzy("role bind", "RoleBindings").is_some());
    }

    #[test]
    fn reports_char_positions_for_highlighting() {
        assert_eq!(fuzzy("pod", "Pods").unwrap().1, vec![0, 1, 2]);
        // Char positions, not bytes, so multi-byte text highlights the right letters.
        assert_eq!(fuzzy("é", "café").unwrap().1, vec![3]);
    }

    #[test]
    fn prefers_word_starts() {
        let (_, hits) = fuzzy("rb", "Role Bindings").unwrap();
        assert_eq!(hits, vec![0, 5]);
        assert!(score("rb", "Role Bindings") > score("rb", "Herbs"));
        assert!(score("cr", "Cluster Roles") > score("cr", "Secrets"));
    }

    #[test]
    fn prefers_consecutive_and_prefix_matches() {
        assert!(score("pod", "Pods") > score("pod", "p-o-d"));
        assert!(score("dep", "Deployments") > score("dep", "Node Endpoints"));
        assert!(score("svc", "svc-api") > score("svc", "my-sv-c"));
    }

    #[test]
    fn shorter_text_wins_a_tie() {
        assert!(score("api", "api") > score("api", "api-gateway-7d9f8c6b5-xk2lp"));
    }
}
