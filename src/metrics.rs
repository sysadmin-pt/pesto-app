//! Cluster resource usage: native metrics, `kubectl top` output and the Overview charts.
use super::*;
use eframe::egui::{Align2, FontId, Painter, Pos2, Rect, RichText, Sense, Shape, Stroke};

const TOP_ROWS: usize = 7;
const NODE_ROWS: usize = 6;

#[derive(Clone, Debug, PartialEq)]
pub struct NodeUsage {
    pub name: String,
    pub cpu_millis: Option<f32>,
    pub cpu_pct: Option<f32>,
    pub mem_mib: Option<f32>,
    pub mem_pct: Option<f32>,
}
#[derive(Clone, Debug, PartialEq)]
pub struct PodUsage {
    pub namespace: String,
    pub name: String,
    pub cpu_millis: f32,
    pub mem_mib: f32,
}
#[derive(Default)]
pub struct Usage {
    pub nodes: Vec<NodeUsage>,
    pub pods: Vec<PodUsage>,
    /// A node answer has arrived (or failed), so "loading" can stop.
    pub loaded: bool,
    /// Why node usage could not be read, usually a missing Metrics Server.
    pub error: Option<String>,
    /// Why pod usage could not be read; kept apart so it neither hides valid node data
    /// nor leaves an older answer's pods on screen.
    pub pods_error: Option<String>,
    /// The namespace scope the pods were asked for.
    pub pods_namespace: String,
    pub sample: bool,
}

impl Usage {
    /// A pod request for `namespace` is going out: pods from another scope are dropped
    /// so they are not shown as this one's.
    pub fn request_pods(&mut self, namespace: &str) {
        if self.pods_namespace != namespace {
            self.pods.clear();
            self.pods_error = None;
            self.pods_namespace = namespace.to_owned();
        }
    }
    pub fn nodes_answered(&mut self, answer: Result<&str, String>) {
        self.set_nodes(answer.map(parse_nodes));
    }
    pub fn set_nodes(&mut self, answer: Result<Vec<NodeUsage>, String>) {
        self.loaded = true;
        match answer {
            Ok(nodes) => {
                self.nodes = nodes;
                self.error = None;
            }
            Err(error) => {
                self.nodes.clear();
                self.error = Some(error);
            }
        }
    }
    pub fn pods_answered(&mut self, answer: Result<&str, String>) {
        self.set_pods(answer.map(|text| parse_pods(text, &self.pods_namespace)));
    }
    pub fn set_pods(&mut self, answer: Result<Vec<PodUsage>, String>) {
        match answer {
            Ok(pods) => {
                self.pods = pods;
                self.pods_error = None;
            }
            Err(error) => {
                self.pods.clear();
                self.pods_error = Some(error);
            }
        }
    }
}

/// Join by name, never by list position. Keep nodes that have no sample yet.
pub fn node_metrics(samples: &[Value], nodes: &[Value]) -> Vec<NodeUsage> {
    let by_name: std::collections::HashMap<_, _> = samples
        .iter()
        .filter_map(|m| Some((m["metadata"]["name"].as_str()?, &m["usage"])))
        .collect();
    let percent = |used: Option<f32>, allocatable: Option<f32>| {
        Some((100. * used? / allocatable.filter(|v| *v > 0.)?).floor())
    };
    nodes
        .iter()
        .filter_map(|node| {
            let name = node["metadata"]["name"].as_str()?;
            let usage = by_name.get(name).copied().unwrap_or(&Value::Null);
            let alloc = &node["status"]["allocatable"];
            let cpu_millis = usage["cpu"].as_str().and_then(parse_cpu).map(f32::ceil);
            let mem_mib = usage["memory"].as_str().and_then(parse_mem);
            Some(NodeUsage {
                name: name.into(),
                cpu_millis,
                cpu_pct: percent(cpu_millis, alloc["cpu"].as_str().and_then(parse_cpu)),
                mem_mib: mem_mib.map(f32::floor),
                mem_pct: percent(mem_mib, alloc["memory"].as_str().and_then(parse_mem)),
            })
        })
        .collect()
}

/// A PodMetrics item reports one sample per container. Reject incomplete
/// samples rather than charting a partial total as the whole pod's usage.
pub fn pod_metrics(samples: &[Value]) -> Vec<PodUsage> {
    samples
        .iter()
        .filter_map(|pod| {
            let containers = pod["containers"].as_array().filter(|v| !v.is_empty())?;
            let mut cpu_millis = 0.;
            let mut mem_mib = 0.;
            for c in containers {
                cpu_millis += parse_cpu(c["usage"]["cpu"].as_str()?)?;
                mem_mib += parse_mem(c["usage"]["memory"].as_str()?)?;
            }
            Some(PodUsage {
                namespace: pod["metadata"]["namespace"].as_str()?.into(),
                name: pod["metadata"]["name"].as_str()?.into(),
                cpu_millis: cpu_millis.ceil(),
                mem_mib: mem_mib.floor(),
            })
        })
        .collect()
}

/// `250m`, `2` (cores) or `1500000n` as millicores.
fn parse_cpu(text: &str) -> Option<f32> {
    let t = text.trim();
    if let Some(n) = t.strip_suffix('m') {
        n.parse().ok()
    } else if let Some(n) = t.strip_suffix('u') {
        n.parse::<f32>().ok().map(|v| v / 1e3)
    } else if let Some(n) = t.strip_suffix('n') {
        n.parse::<f32>().ok().map(|v| v / 1e6)
    } else {
        t.parse::<f32>().ok().map(|cores| cores * 1000.)
    }
}
/// `512Ki`, `1800Mi`, `2Gi`, `1G` or plain bytes as MiB.
fn parse_mem(text: &str) -> Option<f32> {
    let t = text.trim();
    let split = t
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(t.len());
    let (number, unit) = t.split_at(split);
    let value: f32 = number.parse().ok()?;
    let bytes = match unit {
        "" => value,
        "Ki" => value * 1024.,
        "Mi" => value * 1024. * 1024.,
        "Gi" => value * 1024. * 1024. * 1024.,
        "Ti" => value * 1024f32.powi(4),
        "K" | "k" => value * 1e3,
        "M" => value * 1e6,
        "G" => value * 1e9,
        _ => return None,
    };
    Some(bytes / (1024. * 1024.))
}
fn parse_pct(text: &str) -> Option<f32> {
    text.trim().strip_suffix('%')?.parse().ok()
}
/// Output of `kubectl top nodes`, with or without the header line.
pub fn parse_nodes(text: &str) -> Vec<NodeUsage> {
    text.lines()
        .filter_map(|line| {
            let f: Vec<&str> = line.split_whitespace().collect();
            // The percentage columns tell a node line from stray text such as an error.
            let is_node = f.len() >= 5
                && f[0] != "NAME"
                && [f[2], f[4]]
                    .iter()
                    .all(|p| p.ends_with('%') || *p == "<unknown>");
            is_node.then(|| NodeUsage {
                name: f[0].to_owned(),
                cpu_millis: parse_cpu(f[1]),
                cpu_pct: parse_pct(f[2]),
                mem_mib: parse_mem(f[3]),
                mem_pct: parse_pct(f[4]),
            })
        })
        .collect()
}
/// Output of `kubectl top pods`: four columns with `-A`, otherwise three and the
/// namespace is `default_namespace`. Header and unreadable lines are skipped.
pub fn parse_pods(text: &str, default_namespace: &str) -> Vec<PodUsage> {
    text.lines()
        .filter_map(|line| {
            let f: Vec<&str> = line.split_whitespace().collect();
            let (namespace, rest) = match f.len() {
                4 => (f[0], &f[1..]),
                3 => (default_namespace, &f[..]),
                _ => return None,
            };
            Some(PodUsage {
                namespace: namespace.to_owned(),
                name: rest[0].to_owned(),
                cpu_millis: parse_cpu(rest[1])?,
                mem_mib: parse_mem(rest[2])?,
            })
        })
        .collect()
}
fn fmt_cpu(millis: f32) -> String {
    if millis < 1000. {
        format!("{millis:.0}m")
    } else {
        format!("{:.1} cores", millis / 1000.)
    }
}
fn fmt_mem(mib: f32) -> String {
    if mib < 1024. {
        format!("{mib:.0} MiB")
    } else {
        format!("{:.1} GiB", mib / 1024.)
    }
}
fn level_color(pct: f32) -> Color32 {
    if pct < 65. {
        BASIL
    } else if pct < 85. {
        WARN
    } else {
        DANGER
    }
}
fn mean(values: impl Iterator<Item = f32>) -> Option<f32> {
    let (sum, count) = values.fold((0., 0), |(s, n), v| (s + v, n + 1));
    (count > 0).then(|| sum / count as f32)
}
fn total(values: impl Iterator<Item = f32>) -> Option<f32> {
    let values: Vec<f32> = values.collect();
    (!values.is_empty()).then(|| values.iter().sum())
}
/// Clearly labelled numbers for demo mode, so the charts can be seen without a cluster.
pub fn demo() -> Usage {
    let node = |name: &str, cpu: f32, cpu_pct: f32, mem: f32, mem_pct: f32| NodeUsage {
        name: name.into(),
        cpu_millis: Some(cpu),
        cpu_pct: Some(cpu_pct),
        mem_mib: Some(mem),
        mem_pct: Some(mem_pct),
    };
    let pod = |namespace: &str, name: &str, cpu: f32, mem: f32| PodUsage {
        namespace: namespace.into(),
        name: name.into(),
        cpu_millis: cpu,
        mem_mib: mem,
    };
    Usage {
        nodes: vec![
            node("ip-10-0-1-14", 1480., 37., 9600., 61.),
            node("ip-10-0-2-31", 3120., 78., 11800., 74.),
            node("ip-10-0-3-7", 3560., 89., 13900., 87.),
        ],
        pods: vec![
            pod("production", "api-gateway-7bc8d9-x4k2p", 740., 912.),
            pod("production", "checkout-worker-6dc7f-n2v8s", 1210., 1480.),
            pod("production", "catalog-service-68f9d-l8m3q", 380., 2210.),
            pod("production", "redis-primary-0", 220., 3340.),
            pod("production", "metrics-agent-7fx2n", 95., 188.),
            pod("kube-system", "coredns-5d78c9869d-8xkq2", 42., 71.),
            pod("kube-system", "kube-proxy-9tj4w", 18., 54.),
            pod("monitoring", "prometheus-server-0", 910., 4120.),
            pod("monitoring", "grafana-6f7d8c-kq9wz", 64., 310.),
        ],
        loaded: true,
        sample: true,
        ..Usage::default()
    }
}

/// Text that is cut to one line at `max_width`; returns where it ended.
fn clipped(
    painter: &Painter,
    pos: Pos2,
    text: &str,
    font: FontId,
    color: Color32,
    max_width: f32,
) -> f32 {
    let mut job = egui::text::LayoutJob::simple(text.to_owned(), font, color, max_width.max(20.));
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    let galley = painter.layout_job(job);
    let width = galley.size().x;
    painter.galley(pos, galley, color);
    pos.x + width
}
/// Linear blend of two opaque colours; `t` = 0 gives `a`, 1 gives `b`.
pub(crate) fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0., 1.);
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()))
}
/// A rounded bar that brightens from left to right. `base` is the opaque colour it sits
/// on, so the softer start can be opaque too and the caps join the body without a seam.
pub(crate) fn gradient_bar(painter: &Painter, rect: Rect, color: Color32, base: Color32) {
    let r = rect.height() / 2.;
    if rect.width() <= rect.height() + 0.5 {
        painter.circle_filled(rect.center(), r, color);
        return;
    }
    let from = mix(base, color, 0.38);
    let y = rect.center().y;
    painter.circle_filled(Pos2::new(rect.left() + r, y), r, from);
    painter.circle_filled(Pos2::new(rect.right() - r, y), r, color);
    let body = Rect::from_min_max(
        Pos2::new(rect.left() + r, rect.top()),
        Pos2::new(rect.right() - r, rect.bottom()),
    );
    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(body.left_top(), from);
    mesh.colored_vertex(body.right_top(), color);
    mesh.colored_vertex(body.right_bottom(), color);
    mesh.colored_vertex(body.left_bottom(), from);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    painter.add(mesh);
}
/// A thin rounded track with `fraction` of it filled by a [`gradient_bar`].
pub(crate) fn thin_gauge(painter: &Painter, rect: Rect, fraction: f32, color: Color32) {
    painter.rect_filled(rect, rect.height() / 2., RAISED);
    if fraction > 0. {
        let width = (rect.width() * fraction.clamp(0., 1.)).max(rect.height());
        gradient_bar(
            painter,
            Rect::from_min_size(rect.min, egui::vec2(width, rect.height())),
            color,
            RAISED,
        );
    }
}
/// Points of a 270° arc opening at the bottom, `fraction` of the way round.
fn arc_points(center: Pos2, radius: f32, fraction: f32) -> Vec<Pos2> {
    let sweep = 270. * fraction.clamp(0., 1.);
    let steps = (sweep / 3.).ceil().max(2.) as usize;
    (0..=steps)
        .map(|i| {
            let angle = (135. + sweep * i as f32 / steps as f32).to_radians();
            Pos2::new(
                center.x + radius * angle.cos(),
                center.y + radius * angle.sin(),
            )
        })
        .collect()
}
fn arc(painter: &Painter, center: Pos2, radius: f32, color: Color32, width: f32) {
    let points = arc_points(center, radius, 1.);
    for end in [points[0], points[points.len() - 1]] {
        painter.circle_filled(end, width / 2., color);
    }
    painter.add(Shape::line(points, Stroke::new(width, color)));
}
/// The filled part of a gauge: soft at the start, full colour at the value.
fn gradient_arc(
    painter: &Painter,
    center: Pos2,
    radius: f32,
    fraction: f32,
    color: Color32,
    width: f32,
) {
    let points = arc_points(center, radius, fraction);
    let from = mix(RAISED, color, 0.35);
    painter.circle_filled(points[0], width / 2., from);
    painter.circle_filled(points[points.len() - 1], width / 2., color);
    let fraction = fraction.clamp(0.01, 1.);
    let stroke = egui::epaint::PathStroke::new_uv(width, move |_, p| {
        let degrees = (p - center).angle().to_degrees();
        let along = (degrees - 135.).rem_euclid(360.) / 270.;
        // Past the end of the sweep is the gap at the bottom; its first half belongs to the
        // end of the arc, the second half to the start.
        let along = if along > 1. + 1. / 6. { 0. } else { along };
        mix(from, color, along / fraction)
    });
    painter.add(Shape::line(points, stroke));
}
/// A three-quarter ring that fills with the usage, coloured by how close to full it is.
fn gauge(ui: &mut egui::Ui, label: &str, pct: Option<f32>, detail: &str) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 158.), Sense::hover());
    let radius = (rect.width() / 2. - 18.).clamp(36., 56.);
    let center = Pos2::new(rect.center().x, rect.top() + radius + 10.);
    let painter = ui.painter();
    arc(painter, center, radius, RAISED, 9.);
    let value = match pct {
        Some(p) => {
            if p > 0.5 {
                gradient_arc(painter, center, radius, p / 100., level_color(p), 9.);
            }
            format!("{p:.0}%")
        }
        None => "n/a".into(),
    };
    painter.text(
        center - egui::vec2(0., 5.),
        Align2::CENTER_CENTER,
        value,
        display(26.),
        INK,
    );
    painter.text(
        center + egui::vec2(0., 19.),
        Align2::CENTER_CENTER,
        label.to_uppercase(),
        FontId::proportional(10.),
        INK_FAINT,
    );
    painter.text(
        Pos2::new(center.x, center.y + radius + 16.),
        Align2::CENTER_CENTER,
        detail,
        FontId::monospace(11.5),
        INK_DIM,
    );
}
/// One labelled horizontal bar: `CPU  [=====    ]  42% · 480m`.
fn meter(ui: &mut egui::Ui, label: &str, pct: Option<f32>, detail: &str) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 18.), Sense::hover());
    let painter = ui.painter();
    painter.text(
        rect.left_center(),
        Align2::LEFT_CENTER,
        label,
        FontId::proportional(11.),
        INK_FAINT,
    );
    let value = match (pct, detail.is_empty()) {
        (Some(p), false) => format!("{p:>3.0}% · {detail}"),
        (Some(p), true) => format!("{p:.0}%"),
        (None, _) => "n/a".into(),
    };
    painter.text(
        rect.right_center(),
        Align2::RIGHT_CENTER,
        value,
        FontId::monospace(11.),
        INK_DIM,
    );
    let track = Rect::from_min_max(
        Pos2::new(rect.left() + 52., rect.center().y - 3.),
        Pos2::new(rect.right() - 118., rect.center().y + 3.),
    );
    if let Some(p) = pct {
        thin_gauge(painter, track, p / 100., level_color(p));
    } else {
        painter.rect_filled(track, 3., RAISED);
    }
}
/// A ranked row: name and namespace on the left, the amount on the right, a bar beneath.
fn ranked(ui: &mut egui::Ui, pod: &PodUsage, amount: &str, fraction: f32, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 31.), Sense::hover());
    let painter = ui.painter();
    painter.text(
        rect.right_top() + egui::vec2(0., 1.),
        Align2::RIGHT_TOP,
        amount,
        FontId::monospace(11.5),
        INK,
    );
    let room = rect.width() - 84.;
    let end = clipped(
        painter,
        rect.left_top(),
        &pod.name,
        FontId::proportional(12.5),
        INK,
        room,
    );
    if end + 60. < rect.left() + room {
        clipped(
            painter,
            Pos2::new(end + 8., rect.top() + 2.),
            &pod.namespace,
            FontId::proportional(11.),
            hue_for(&pod.namespace),
            rect.left() + room - end - 8.,
        );
    }
    let track = Rect::from_min_size(
        Pos2::new(rect.left(), rect.top() + 20.),
        egui::vec2(rect.width(), 5.),
    );
    thin_gauge(painter, track, fraction, color);
}
fn card(ui: &mut egui::Ui, min_height: f32, add: impl FnOnce(&mut egui::Ui)) {
    crate::theme::card().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.set_min_height(min_height);
        add(ui);
    });
}
fn card_title(ui: &mut egui::Ui, title: &str) {
    ui.label(RichText::new(title).font(display(14.)).color(INK));
}
fn cluster_card(ui: &mut egui::Ui, usage: &Usage) {
    card(ui, 226., |ui| {
        card_title(ui, "Cluster");
        let cpu = mean(usage.nodes.iter().filter_map(|n| n.cpu_pct));
        let mem = mean(usage.nodes.iter().filter_map(|n| n.mem_pct));
        let cpu_used = total(usage.nodes.iter().filter_map(|n| n.cpu_millis));
        let mem_used = total(usage.nodes.iter().filter_map(|n| n.mem_mib));
        let half = (ui.available_width() - ui.spacing().item_spacing.x) / 2.;
        ui.horizontal_top(|ui| {
            for (label, pct, used) in [
                ("CPU", cpu, cpu_used.map(fmt_cpu)),
                ("Memory", mem, mem_used.map(fmt_mem)),
            ] {
                ui.allocate_ui(egui::vec2(half, 164.), |ui| {
                    let detail = used.map(|u| format!("{u} in use")).unwrap_or_default();
                    gauge(ui, label, pct, &detail);
                });
            }
        });
        ui.label(
            RichText::new(format!(
                "Average across {} node{}",
                usage.nodes.len(),
                if usage.nodes.len() == 1 { "" } else { "s" }
            ))
            .size(11.5)
            .color(INK_FAINT),
        );
    });
}
fn node_card(ui: &mut egui::Ui, usage: &Usage) {
    card(ui, 226., |ui| {
        card_title(ui, "Nodes");
        ui.add_space(4.);
        let mut nodes: Vec<&NodeUsage> = usage.nodes.iter().collect();
        nodes.sort_by(|a, b| {
            let key = |n: &NodeUsage| n.cpu_pct.unwrap_or(-1.);
            key(b).total_cmp(&key(a))
        });
        if nodes.is_empty() {
            ui.label(RichText::new("No nodes reported usage.").color(INK_DIM));
        }
        for node in nodes.iter().take(NODE_ROWS) {
            ui.add(
                egui::Label::new(
                    RichText::new(&node.name)
                        .monospace()
                        .size(12.)
                        .color(INK_DIM),
                )
                .truncate(),
            );
            ui.spacing_mut().item_spacing.y = 3.;
            meter(
                ui,
                "CPU",
                node.cpu_pct,
                &node.cpu_millis.map(fmt_cpu).unwrap_or_default(),
            );
            meter(
                ui,
                "Memory",
                node.mem_pct,
                &node.mem_mib.map(fmt_mem).unwrap_or_default(),
            );
            ui.add_space(7.);
        }
        if nodes.len() > NODE_ROWS {
            ui.label(
                RichText::new(format!(
                    "and {} more, busiest first",
                    nodes.len() - NODE_ROWS
                ))
                .size(11.5)
                .color(INK_FAINT),
            );
        }
    });
}
fn top_card(
    ui: &mut egui::Ui,
    title: &str,
    pods: &[PodUsage],
    value: fn(&PodUsage) -> f32,
    format: fn(f32) -> String,
    color: Color32,
) {
    card(ui, 0., |ui| {
        card_title(ui, title);
        ui.add_space(6.);
        let mut ranked_pods: Vec<&PodUsage> = pods.iter().collect();
        ranked_pods.sort_by(|a, b| value(b).total_cmp(&value(a)));
        let peak = ranked_pods
            .first()
            .map_or(1., |p| value(p))
            .max(f32::EPSILON);
        if ranked_pods.is_empty() {
            ui.label(RichText::new("No pod usage reported.").color(INK_DIM));
        }
        for pod in ranked_pods.iter().take(TOP_ROWS) {
            ranked(ui, pod, &format(value(pod)), value(pod) / peak, color);
        }
    });
}
/// The "Resource usage" section of the Overview page.
pub fn show(ui: &mut egui::Ui, usage: &Usage) {
    ui.horizontal(|ui| {
        ui.label(
            RichText::new("Resource usage")
                .font(display(17.))
                .color(INK),
        );
        if usage.sample {
            crate::theme::chip(ui, "Sample data", WARN);
        }
    });
    ui.label(
        RichText::new("Live CPU and memory from your cluster's Metrics Server")
            .size(12.5)
            .color(INK_DIM),
    );
    ui.add_space(10.);
    if let Some(error) = &usage.error {
        card(ui, 0., |ui| {
            ui.horizontal(|ui| {
                crate::theme::pill(ui, "Unavailable", WARN);
                ui.label(
                    RichText::new("Usage is not available for this cluster")
                        .font(display(14.))
                        .color(INK),
                );
            });
            ui.add_space(4.);
            ui.label(
                RichText::new(
                    "Install Metrics Server and make sure you may read metrics, then refresh.",
                )
                .color(INK_DIM),
            );
            ui.add(
                egui::Label::new(
                    RichText::new(error.lines().next().unwrap_or(""))
                        .monospace()
                        .color(INK_FAINT)
                        .size(11.),
                )
                .truncate(),
            );
        });
        return;
    }
    if !usage.loaded {
        card(ui, 0., |ui| {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(RichText::new("Reading usage from Metrics Server…").color(INK_DIM));
            });
        });
        return;
    }
    ui.columns(2, |cols| {
        cluster_card(&mut cols[0], usage);
        node_card(&mut cols[1], usage);
    });
    ui.add_space(8.);
    if let Some(error) = &usage.pods_error {
        card(ui, 0., |ui| {
            ui.horizontal(|ui| {
                crate::theme::pill(ui, "Unavailable", WARN);
                ui.label(
                    RichText::new("Pod usage is not available")
                        .font(display(14.))
                        .color(INK),
                );
            });
            ui.add(
                egui::Label::new(
                    RichText::new(error.lines().next().unwrap_or(""))
                        .monospace()
                        .color(INK_FAINT)
                        .size(11.),
                )
                .truncate(),
            );
        });
        return;
    }
    ui.columns(2, |cols| {
        top_card(
            &mut cols[0],
            "Busiest pods by CPU",
            &usage.pods,
            |p| p.cpu_millis,
            fmt_cpu,
            BASIL,
        );
        top_card(
            &mut cols[1],
            "Busiest pods by memory",
            &usage.pods,
            |p| p.mem_mib,
            fmt_mem,
            INFO,
        );
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn units_are_normalised_to_millicores_and_mib() {
        assert_eq!(parse_cpu("250m"), Some(250.));
        assert_eq!(parse_cpu("2"), Some(2000.));
        assert_eq!(parse_cpu("1500000n"), Some(1.5));
        assert_eq!(parse_cpu("<unknown>"), None);
        assert_eq!(parse_mem("1800Mi"), Some(1800.));
        assert_eq!(parse_mem("2Gi"), Some(2048.));
        assert_eq!(parse_mem("512Ki"), Some(0.5));
        assert_eq!(parse_mem("1048576"), Some(1.));
        assert_eq!(parse_mem("<unknown>"), None);
        assert_eq!(parse_pct("42%"), Some(42.));
        assert_eq!(parse_pct("<unknown>"), None);
    }
    #[test]
    fn native_metrics_handle_zero_allocatable_and_incomplete_samples() {
        let nodes = node_metrics(
            &[
                serde_json::json!({"metadata":{"name":"worker"},"usage":{"cpu":"1n","memory":"1536Ki"}}),
            ],
            &[
                serde_json::json!({"metadata":{"name":"worker"},"status":{"allocatable":{"cpu":"0"}}}),
            ],
        );
        assert_eq!(nodes[0].cpu_millis, Some(1.));
        assert_eq!(nodes[0].mem_mib, Some(1.));
        assert_eq!((nodes[0].cpu_pct, nodes[0].mem_pct), (None, None));
        let incomplete = serde_json::json!({"metadata":{"namespace":"dev","name":"api"},
            "containers":[{"usage":{"cpu":"10m","memory":"1Mi"}},{"usage":{"cpu":"1m"}}]});
        assert!(pod_metrics(&[incomplete]).is_empty());
    }
    #[test]
    fn node_output_is_parsed_with_or_without_header_and_tolerates_unknowns() {
        let text = "NAME CPU(cores) CPU% MEMORY(bytes) MEMORY%\nnode-a 250m 6% 1800Mi 23%\nnode-b <unknown> <unknown> <unknown> <unknown>\n";
        let nodes = parse_nodes(text);
        assert_eq!(nodes.len(), 2);
        assert_eq!(nodes[0].cpu_pct, Some(6.));
        assert_eq!(nodes[0].mem_mib, Some(1800.));
        assert_eq!(nodes[1].cpu_pct, None);
        assert_eq!(parse_nodes("node-a 250m 6% 1800Mi 23%").len(), 1);
        assert!(parse_nodes("error: Metrics API not available").is_empty());
    }
    #[test]
    fn pod_output_uses_the_namespace_column_when_present() {
        let all = parse_pods(
            "NAMESPACE NAME CPU(cores) MEMORY(bytes)\nprod web-1 12m 40Mi\n",
            "x",
        );
        assert_eq!(
            (all[0].namespace.as_str(), all[0].name.as_str()),
            ("prod", "web-1")
        );
        let one = parse_pods("web-1 12m 40Mi\nNAME CPU(cores) MEMORY(bytes)", "prod");
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].namespace, "prod");
    }
    #[test]
    fn node_and_pod_failures_are_kept_apart_and_never_leave_stale_pods() {
        let mut usage = Usage::default();
        usage.request_pods("prod");
        usage.pods_answered(Ok("web-1 12m 40Mi"));
        usage.nodes_answered(Ok("node-a 250m 6% 1800Mi 23%"));
        // Pods fail for the next namespace; node data stays and no old pods remain.
        usage.request_pods("dev");
        assert!(usage.pods.is_empty());
        usage.pods_answered(Err("forbidden".into()));
        assert!(usage.error.is_none());
        assert_eq!(usage.nodes.len(), 1);
        assert_eq!(usage.pods_error.as_deref(), Some("forbidden"));
        // Whichever finishes first, a node success does not clear the pod error...
        usage.nodes_answered(Ok("node-a 250m 6% 1800Mi 23%"));
        assert!(usage.pods_error.is_some());
        // ...and a later pod success clears it and keeps the requested namespace.
        usage.pods_answered(Ok("api-1 5m 10Mi"));
        assert!(usage.pods_error.is_none());
        assert_eq!(usage.pods[0].namespace, "dev");
        usage.nodes_answered(Err("no metrics".into()));
        assert!(usage.nodes.is_empty() && usage.error.is_some() && usage.loaded);
    }
    #[test]
    fn gauges_turn_amber_then_red_as_usage_climbs() {
        assert_eq!(level_color(30.), BASIL);
        assert_eq!(level_color(70.), WARN);
        assert_eq!(level_color(95.), DANGER);
    }
}
