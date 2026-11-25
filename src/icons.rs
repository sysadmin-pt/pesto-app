//! Painted line icons for the shell: navigation rail, context bar, palette and toasts.
//!
//! Every icon is drawn on a 24-unit grid inside the given square, with one stroke weight,
//! so the set reads as a family at any size. No font glyphs: the bundled faces lack most of
//! these symbols.
use eframe::egui::{self, vec2, Color32, Painter, Pos2, Rect, Shape, Stroke, Vec2};
use std::f32::consts::{PI, TAU};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Icon {
    Pulse,
    Server,
    Layers,
    Bolt,
    Cube,
    Rollout,
    Daemon,
    Cylinder,
    Replica,
    CheckCircle,
    Clock,
    Network,
    Globe,
    Shield,
    Arrows,
    Sliders,
    Lock,
    Gauge,
    Inbox,
    Drive,
    Folder,
    Person,
    Key,
    Link,
    People,
    Chain,
    Helm,
    Braces,
    Grid,
    Cloud,
    Search,
    Gear,
    Prompt,
    Refresh,
    Close,
    Check,
    Star,
    Plus,
    Rail,
    ChevronDown,
    Copy,
    History,
}

/// Icon for a page key from `CATEGORIES`.
pub fn for_page(key: &str) -> Icon {
    match key {
        "overview" => Icon::Pulse,
        "nodes" => Icon::Server,
        "namespaces" => Icon::Layers,
        "events" => Icon::Bolt,
        "pods" => Icon::Cube,
        "deployments" => Icon::Rollout,
        "daemonsets" => Icon::Daemon,
        "statefulsets" => Icon::Cylinder,
        "replicasets" => Icon::Replica,
        "jobs" => Icon::CheckCircle,
        "cronjobs" => Icon::Clock,
        "services" => Icon::Network,
        "ingresses" => Icon::Globe,
        "networkpolicies" => Icon::Shield,
        "forwards" => Icon::Arrows,
        "configmaps" => Icon::Sliders,
        "secrets" => Icon::Lock,
        "resourcequotas" => Icon::Gauge,
        "persistentvolumeclaims" => Icon::Inbox,
        "persistentvolumes" => Icon::Drive,
        "storageclasses" => Icon::Folder,
        "serviceaccounts" => Icon::Person,
        "roles" => Icon::Key,
        "rolebindings" => Icon::Link,
        "clusterroles" => Icon::People,
        "clusterrolebindings" => Icon::Chain,
        "helm" => Icon::Helm,
        "customresourcedefinitions" => Icon::Braces,
        _ => Icon::Grid,
    }
}

/// Allocates a `size` square and paints `icon` in it. For inline, non-interactive use.
pub fn show(ui: &mut egui::Ui, icon: Icon, size: f32, color: Color32) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(size), egui::Sense::hover());
    paint(ui.painter(), rect, icon, color);
    response
}
/// Paints `icon` filling `rect` (made square around its centre).
pub fn paint(painter: &Painter, rect: Rect, icon: Icon, color: Color32) {
    let side = rect.width().min(rect.height());
    let origin = rect.center() - Vec2::splat(side / 2.);
    let u = side / 24.;
    let p = |x: f32, y: f32| origin + vec2(x, y) * u;
    let s = Stroke::new((1.7 * u).max(1.1), color);
    let line = |a: Pos2, b: Pos2| {
        painter.line_segment([a, b], s);
    };
    let poly = |pts: &[(f32, f32)]| {
        painter.add(Shape::line(pts.iter().map(|&(x, y)| p(x, y)).collect(), s));
    };
    let closed = |pts: &[(f32, f32)]| {
        painter.add(Shape::closed_line(
            pts.iter().map(|&(x, y)| p(x, y)).collect(),
            s,
        ));
    };
    let circle = |x: f32, y: f32, r: f32| {
        painter.circle_stroke(p(x, y), r * u, s);
    };
    let dot = |x: f32, y: f32, r: f32| {
        painter.circle_filled(p(x, y), r * u, color);
    };
    let rrect = |x0: f32, y0: f32, x1: f32, y1: f32, r: f32| {
        painter.rect_stroke(
            Rect::from_min_max(p(x0, y0), p(x1, y1)),
            r * u,
            s,
            egui::StrokeKind::Middle,
        );
    };
    // Arc from angle a0 to a1 (radians, 0 = east, clockwise on screen).
    let arc = |x: f32, y: f32, r: f32, a0: f32, a1: f32| {
        let n = (((a1 - a0).abs() / TAU) * 40.).ceil().max(4.) as usize;
        let pts = (0..=n)
            .map(|i| {
                let a = a0 + (a1 - a0) * i as f32 / n as f32;
                p(x + r * a.cos(), y + r * a.sin())
            })
            .collect();
        painter.add(Shape::line(pts, s));
    };
    match icon {
        Icon::Pulse => poly(&[
            (2., 13.),
            (7., 13.),
            (9.5, 6.),
            (14., 19.),
            (16.5, 11.),
            (18., 13.),
            (22., 13.),
        ]),
        Icon::Server => {
            rrect(3.5, 4., 20.5, 11., 2.);
            rrect(3.5, 13., 20.5, 20., 2.);
            dot(7.5, 7.5, 1.2);
            dot(7.5, 16.5, 1.2);
            line(p(12., 7.5), p(17., 7.5));
            line(p(12., 16.5), p(17., 16.5));
        }
        Icon::Layers => {
            closed(&[(12., 3.5), (21., 8.), (12., 12.5), (3., 8.)]);
            poly(&[(3., 12.), (12., 16.5), (21., 12.)]);
            poly(&[(3., 16.), (12., 20.5), (21., 16.)]);
        }
        Icon::Bolt => closed(&[
            (13.5, 2.5),
            (5., 13.5),
            (11.5, 13.5),
            (10.5, 21.5),
            (19., 10.5),
            (12.5, 10.5),
        ]),
        Icon::Cube => {
            closed(&[
                (12., 2.8),
                (20., 7.4),
                (20., 16.6),
                (12., 21.2),
                (4., 16.6),
                (4., 7.4),
            ]);
            poly(&[(4., 7.4), (12., 12.), (20., 7.4)]);
            line(p(12., 12.), p(12., 21.2));
        }
        Icon::Rollout => {
            rrect(3., 13., 11., 20., 1.5);
            rrect(8., 8.5, 16., 15.5, 1.5);
            painter.rect_filled(
                Rect::from_min_max(p(13., 4.), p(21., 11.)),
                1.5 * u,
                color.gamma_multiply(0.25),
            );
            rrect(13., 4., 21., 11., 1.5);
        }
        Icon::Daemon => {
            for x in [3.5, 10., 16.5] {
                rrect(x, 5., x + 4., 9., 1.);
                line(p(x + 2., 9.), p(x + 2., 13.));
            }
            line(p(3., 13.), p(21., 13.));
            rrect(7., 16., 17., 20.5, 1.5);
            line(p(12., 13.), p(12., 16.));
        }
        Icon::Cylinder => {
            arc(12., 6., 8., 0., TAU);
            painter.add(Shape::line(
                (0..=24)
                    .map(|i| {
                        let a = i as f32 / 24. * PI;
                        p(12. + 8. * a.cos(), 6. + 2.8 * a.sin())
                    })
                    .collect(),
                s,
            ));
            line(p(4., 6.), p(4., 18.));
            line(p(20., 6.), p(20., 18.));
            for cy in [12., 18.] {
                painter.add(Shape::line(
                    (0..=24)
                        .map(|i| {
                            let a = i as f32 / 24. * PI;
                            p(12. + 8. * a.cos(), cy + 2.8 * a.sin())
                        })
                        .collect(),
                    s,
                ));
            }
        }
        Icon::Replica | Icon::Copy => {
            rrect(3.5, 3.5, 15., 15., 2.);
            rrect(9., 9., 20.5, 20.5, 2.);
        }
        Icon::CheckCircle => {
            circle(12., 12., 9.);
            poly(&[(7.8, 12.3), (10.8, 15.2), (16.4, 9.)]);
        }
        Icon::Clock => {
            circle(12., 12., 9.);
            poly(&[(12., 6.5), (12., 12.), (15.8, 14.2)]);
        }
        Icon::Network => {
            circle(12., 12., 3.);
            for (x, y) in [(12., 3.5), (4.5, 18.), (19.5, 18.)] {
                circle(x, y, 2.);
            }
            line(p(12., 5.5), p(12., 9.));
            line(p(6.2, 16.9), p(9.5, 13.8));
            line(p(17.8, 16.9), p(14.5, 13.8));
        }
        Icon::Globe => {
            circle(12., 12., 9.);
            painter.add(Shape::closed_line(
                (0..40)
                    .map(|i| {
                        let a = i as f32 / 40. * TAU;
                        p(12. + 3.8 * a.cos(), 12. + 9. * a.sin())
                    })
                    .collect(),
                s,
            ));
            line(p(3., 12.), p(21., 12.));
        }
        Icon::Shield => {
            closed(&[
                (12., 2.5),
                (20., 5.5),
                (19.5, 12.),
                (17., 17.),
                (12., 21.5),
                (7., 17.),
                (4.5, 12.),
                (4., 5.5),
            ]);
            poly(&[(8.8, 12.), (11.2, 14.4), (15.4, 9.6)]);
        }
        Icon::Arrows => {
            poly(&[(3., 8.), (19., 8.)]);
            poly(&[(15.5, 4.5), (19.5, 8.), (15.5, 11.5)]);
            poly(&[(21., 16.), (5., 16.)]);
            poly(&[(8.5, 12.5), (4.5, 16.), (8.5, 19.5)]);
        }
        Icon::Sliders => {
            for (y, x) in [(6., 15.), (12., 8.), (18., 13.)] {
                line(p(3.5, y), p(20.5, y));
                painter.circle_filled(p(x, y), 2.4 * u, color);
            }
        }
        Icon::Lock => {
            rrect(4.5, 10.5, 19.5, 21., 2.5);
            arc(12., 10.5, 4.5, PI, TAU);
            dot(12., 15.5, 1.4);
        }
        Icon::Gauge => {
            arc(12., 15., 9., PI, TAU);
            line(p(3., 15.), p(5.5, 15.));
            line(p(18.5, 15.), p(21., 15.));
            line(p(12., 15.), p(16.5, 9.));
            dot(12., 15., 1.6);
            line(p(5., 19.5), p(19., 19.5));
        }
        Icon::Inbox => {
            poly(&[
                (3., 13.),
                (7.5, 13.),
                (9., 16.),
                (15., 16.),
                (16.5, 13.),
                (21., 13.),
            ]);
            rrect(3., 9., 21., 20.5, 2.5);
            line(p(12., 2.5), p(12., 10.));
            poly(&[(9., 7.), (12., 10.), (15., 7.)]);
        }
        Icon::Drive => {
            rrect(3., 7., 21., 17., 2.5);
            dot(16.5, 12., 1.3);
            line(p(6.5, 12.), p(12., 12.));
        }
        Icon::Folder => closed(&[
            (3., 6.),
            (9.5, 6.),
            (11.5, 8.5),
            (21., 8.5),
            (21., 19.),
            (3., 19.),
        ]),
        Icon::Person => {
            circle(12., 8., 4.);
            arc(12., 21., 7.5, PI, TAU);
        }
        Icon::Key => {
            circle(7.5, 12., 4.);
            line(p(11.5, 12.), p(21., 12.));
            line(p(17.5, 12.), p(17.5, 15.5));
            line(p(20.5, 12.), p(20.5, 14.5));
        }
        Icon::Link => {
            let angle = -PI / 4.;
            for (cx, cy) in [(9., 15.), (15., 9.)] {
                let c = p(cx, cy);
                let d = vec2(angle.cos(), angle.sin()) * 3.2 * u;
                let w = 3. * u;
                painter.add(Shape::closed_line(capsule(c - d, c + d, w), s));
            }
        }
        Icon::People => {
            circle(9., 8.5, 3.5);
            arc(9., 20.5, 6.5, PI, TAU);
            arc(16., 7.5, 3., -PI * 0.55, PI * 0.55);
            arc(16.5, 19.5, 5.5, -PI * 0.5, 0.);
        }
        Icon::Chain => {
            for (cx, cy) in [(6., 12.), (12., 12.), (18., 12.)] {
                circle(cx, cy, 3.6);
            }
        }
        Icon::Helm => {
            circle(12., 12., 6.5);
            dot(12., 12., 1.8);
            for i in 0..8 {
                let a = i as f32 / 8. * TAU;
                let (c, sn) = (a.cos(), a.sin());
                line(
                    p(12. + 6.5 * c, 12. + 6.5 * sn),
                    p(12. + 9.8 * c, 12. + 9.8 * sn),
                );
            }
        }
        Icon::Braces => {
            poly(&[
                (9., 3.5),
                (7., 3.5),
                (6., 4.5),
                (6., 10.),
                (4., 12.),
                (6., 14.),
                (6., 19.5),
                (7., 20.5),
                (9., 20.5),
            ]);
            poly(&[
                (15., 3.5),
                (17., 3.5),
                (18., 4.5),
                (18., 10.),
                (20., 12.),
                (18., 14.),
                (18., 19.5),
                (17., 20.5),
                (15., 20.5),
            ]);
            dot(12., 12., 1.4);
        }
        Icon::Grid => {
            for (x, y) in [(3.5, 3.5), (13., 3.5), (3.5, 13.), (13., 13.)] {
                rrect(x, y, x + 7.5, y + 7.5, 2.);
            }
        }
        Icon::Cloud => {
            arc(8., 14., 4.5, PI * 0.5, PI * 1.5);
            arc(12.5, 10.5, 5.5, PI * 1.1, PI * 1.95);
            arc(17., 14.5, 4., -PI * 0.45, PI * 0.5);
            line(p(8., 18.5), p(17., 18.5));
        }
        Icon::Search => {
            circle(10.5, 10.5, 6.);
            line(p(15., 15.), p(20.5, 20.5));
        }
        Icon::Gear => {
            circle(12., 12., 3.);
            let pts: Vec<Pos2> = (0..48)
                .map(|i| {
                    let a = i as f32 / 48. * TAU;
                    // Eight teeth: radius steps between 6.4 and 8.8.
                    let phase = (a / TAU * 8.).fract();
                    let r = if (0.15..0.6).contains(&phase) {
                        9.
                    } else {
                        6.6
                    };
                    p(12. + r * a.cos(), 12. + r * a.sin())
                })
                .collect();
            painter.add(Shape::closed_line(pts, s));
        }
        Icon::Prompt => {
            rrect(2.5, 4.5, 21.5, 19.5, 2.5);
            poly(&[(6.5, 9.), (9.5, 12.), (6.5, 15.)]);
            line(p(11.5, 15.), p(16.5, 15.));
        }
        Icon::Refresh => {
            arc(12., 12., 7.5, -PI * 0.35, PI * 1.45);
            let tip = p(
                12. + 7.5 * (-PI * 0.35).cos(),
                12. + 7.5 * (-PI * 0.35).sin(),
            );
            line(tip, tip + vec2(-4.2, -0.6) * u);
            line(tip, tip + vec2(0.4, 4.) * u);
        }
        Icon::Close => {
            line(p(6., 6.), p(18., 18.));
            line(p(18., 6.), p(6., 18.));
        }
        Icon::Check => poly(&[(5., 12.5), (9.8, 17.), (19., 7.)]),
        Icon::Star => {
            let pts = (0..10)
                .map(|i| {
                    let a = -PI / 2. + i as f32 * PI / 5.;
                    let r = if i % 2 == 0 { 9. } else { 3.9 };
                    p(12. + r * a.cos(), 12.6 + r * a.sin())
                })
                .collect();
            painter.add(Shape::closed_line(pts, s));
        }
        Icon::Plus => {
            line(p(12., 5.), p(12., 19.));
            line(p(5., 12.), p(19., 12.));
        }
        Icon::Rail => {
            rrect(3., 4.5, 21., 19.5, 2.5);
            line(p(9., 4.5), p(9., 19.5));
        }
        Icon::ChevronDown => poly(&[(7., 10.), (12., 15.), (17., 10.)]),
        Icon::History => {
            for y in [7., 12., 17.] {
                line(p(5., y), p(19., y));
            }
        }
    }
}

/// Outline of a stadium from `a` to `b` with half-width `w`.
fn capsule(a: Pos2, b: Pos2, w: f32) -> Vec<Pos2> {
    let along = (b - a).normalized();
    let base = along.y.atan2(along.x);
    let mut pts = Vec::new();
    for (c, start) in [(b, base - PI / 2.), (a, base + PI / 2.)] {
        for i in 0..=10 {
            let t = start + i as f32 / 10. * PI;
            pts.push(c + vec2(t.cos(), t.sin()) * w);
        }
    }
    pts
}

/// A filled dot used as a status light.
pub fn status_dot(painter: &Painter, center: Pos2, radius: f32, color: Color32, glow: f32) {
    if glow > 0. {
        painter.circle_filled(center, radius * 2.4, color.gamma_multiply(0.12 * glow));
        painter.circle_filled(center, radius * 1.6, color.gamma_multiply(0.22 * glow));
    }
    painter.circle_filled(center, radius, color);
}
