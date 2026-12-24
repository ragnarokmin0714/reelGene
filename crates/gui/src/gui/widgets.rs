//! The window's own small widgets: icons drawn with the painter (egui 0.37
//! bundles no icon or symbol font), icon buttons, filled buttons, status
//! badges, a slim progress bar and the card frame.
//!
//! Every clickable one names itself for screen readers and tooltips: an icon
//! alone says nothing to someone who cannot see it.

use super::theme::{self, Palette};
use eframe::egui::{
    self, Color32, CornerRadius, Frame, Margin, Painter, Pos2, Rect, Response, Sense, Shape,
    Stroke, Ui, Vec2, WidgetInfo, accesskit::Role, vec2,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    Play,
    Pause,
    Retry,
    Trash,
    Folder,
    Gear,
    Plus,
    Close,
    Check,
    Info,
    Warning,
    Link,
    Download,
    Sun,
    Moon,
    Paste,
    Rename,
}

/// Draw `icon` filling `rect` (square is best).
pub fn paint(painter: &Painter, rect: Rect, icon: Icon, color: Color32) {
    let s = rect.width().min(rect.height());
    let c = rect.center();
    // Unit coordinates: (0, 0) top left, (1, 1) bottom right.
    let p = |x: f32, y: f32| c + vec2((x - 0.5) * s, (y - 0.5) * s);
    let stroke = Stroke::new((s / 10.0).max(1.4), color);
    let line = |pts: &[Pos2]| {
        painter.add(Shape::line(pts.to_vec(), stroke));
    };
    let arc = |center: Pos2, r: f32, from: f32, to: f32| -> Vec<Pos2> {
        let steps = 24;
        (0..=steps)
            .map(|i| {
                let a = from + (to - from) * i as f32 / steps as f32;
                center + vec2(a.cos(), a.sin()) * r
            })
            .collect()
    };
    match icon {
        Icon::Play => {
            painter.add(Shape::convex_polygon(
                vec![p(0.30, 0.20), p(0.30, 0.80), p(0.82, 0.50)],
                color,
                Stroke::NONE,
            ));
        }
        Icon::Pause => {
            let bar = |x0, x1| Rect::from_min_max(p(x0, 0.20), p(x1, 0.80));
            painter.rect_filled(bar(0.25, 0.42), CornerRadius::same(2), color);
            painter.rect_filled(bar(0.58, 0.75), CornerRadius::same(2), color);
        }
        Icon::Retry => {
            let pts = arc(p(0.5, 0.52), 0.30 * s, -1.0, 4.3);
            let end = *pts.first().expect("arc has points");
            line(&pts);
            line(&[
                end + vec2(-0.20 * s, -0.02 * s),
                end,
                end + vec2(0.02 * s, 0.20 * s),
            ]);
        }
        Icon::Trash => {
            line(&[p(0.20, 0.28), p(0.80, 0.28)]);
            line(&[p(0.40, 0.28), p(0.42, 0.18), p(0.58, 0.18), p(0.60, 0.28)]);
            line(&[p(0.28, 0.28), p(0.32, 0.84), p(0.68, 0.84), p(0.72, 0.28)]);
            line(&[p(0.44, 0.42), p(0.45, 0.70)]);
            line(&[p(0.56, 0.42), p(0.55, 0.70)]);
        }
        Icon::Folder => {
            painter.add(Shape::closed_line(
                vec![
                    p(0.14, 0.26),
                    p(0.40, 0.26),
                    p(0.48, 0.36),
                    p(0.86, 0.36),
                    p(0.86, 0.80),
                    p(0.14, 0.80),
                ],
                stroke,
            ));
        }
        Icon::Gear => {
            // Drawn as sliders: a cog's teeth blur at icon sizes.
            for (y, knob) in [(0.26, 0.34), (0.50, 0.66), (0.74, 0.44)] {
                line(&[p(0.16, y), p(0.84, y)]);
                painter.circle_filled(p(knob, y), 0.09 * s, color);
            }
        }
        Icon::Sun => {
            // Filled: a ring with rays is what settings look like elsewhere.
            painter.circle_filled(c, 0.22 * s, color);
            for i in 0..8 {
                let a = i as f32 * std::f32::consts::FRAC_PI_4;
                let (x, y) = (a.cos(), a.sin());
                line(&[c + vec2(x, y) * 0.35 * s, c + vec2(x, y) * 0.46 * s]);
            }
        }
        Icon::Moon => {
            // A crescent: the outer circle's arc round the left, back along
            // a circle shifted right that meets it at both tips.
            use std::f32::consts::PI;
            let r = 0.40 * s;
            let (from, to) = (0.3 * PI, 1.7 * PI);
            let tip = |a: f32| c + vec2(a.cos(), a.sin()) * r;
            let inner_c = c + vec2(0.56 * r, 0.0);
            let angle = |q: Pos2| (q.y - inner_c.y).atan2(q.x - inner_c.x);
            let inner_r = (tip(from) - inner_c).length();
            let outer = arc(c, r, from, to);
            let inner = arc(
                inner_c,
                inner_r,
                angle(tip(from)),
                angle(tip(to)) + 2.0 * PI,
            );
            // Filled in strips between the two arcs, as egui fills only
            // convex shapes; the thin outline smooths the edge.
            let mut fill = egui::Mesh::default();
            for (a, b) in outer.iter().zip(&inner) {
                let i = fill.vertices.len() as u32;
                fill.colored_vertex(*a, color);
                fill.colored_vertex(*b, color);
                if i > 0 {
                    fill.add_triangle(i - 2, i - 1, i);
                    fill.add_triangle(i - 1, i, i + 1);
                }
            }
            painter.add(Shape::mesh(fill));
            let edge: Vec<Pos2> = outer.into_iter().chain(inner.into_iter().rev()).collect();
            painter.add(Shape::closed_line(edge, Stroke::new(1.0, color)));
        }
        Icon::Paste => {
            // A clipboard: the board, and the clip on its top edge.
            painter.rect_stroke(
                Rect::from_min_max(p(0.24, 0.22), p(0.76, 0.86)),
                CornerRadius::same(2),
                stroke,
                egui::StrokeKind::Middle,
            );
            painter.rect_filled(
                Rect::from_min_max(p(0.38, 0.14), p(0.62, 0.30)),
                CornerRadius::same(2),
                color,
            );
            line(&[p(0.36, 0.50), p(0.64, 0.50)]);
            line(&[p(0.36, 0.66), p(0.58, 0.66)]);
        }
        Icon::Rename => {
            // A pencil writing a line: its body, its tip, the line.
            line(&[
                p(0.28, 0.62),
                p(0.64, 0.26),
                p(0.76, 0.38),
                p(0.40, 0.74),
                p(0.28, 0.62),
            ]);
            line(&[p(0.28, 0.62), p(0.22, 0.80), p(0.40, 0.74)]);
            line(&[p(0.56, 0.84), p(0.82, 0.84)]);
        }
        Icon::Plus => {
            line(&[p(0.5, 0.20), p(0.5, 0.80)]);
            line(&[p(0.20, 0.5), p(0.80, 0.5)]);
        }
        Icon::Close => {
            line(&[p(0.25, 0.25), p(0.75, 0.75)]);
            line(&[p(0.75, 0.25), p(0.25, 0.75)]);
        }
        Icon::Check => line(&[p(0.20, 0.52), p(0.42, 0.74), p(0.82, 0.28)]),
        Icon::Info => {
            painter.circle_stroke(c, 0.38 * s, stroke);
            painter.circle_filled(p(0.5, 0.31), stroke.width * 0.75, color);
            line(&[p(0.5, 0.44), p(0.5, 0.70)]);
        }
        Icon::Warning => {
            painter.add(Shape::closed_line(
                vec![p(0.5, 0.14), p(0.88, 0.82), p(0.12, 0.82)],
                stroke,
            ));
            line(&[p(0.5, 0.38), p(0.5, 0.60)]);
            painter.circle_filled(p(0.5, 0.71), stroke.width * 0.75, color);
        }
        Icon::Link => {
            let r = 0.15 * s;
            painter.circle_stroke(p(0.36, 0.64), r, stroke);
            painter.circle_stroke(p(0.64, 0.36), r, stroke);
            line(&[p(0.42, 0.58), p(0.58, 0.42)]);
        }
        Icon::Download => {
            line(&[p(0.5, 0.16), p(0.5, 0.64)]);
            line(&[p(0.28, 0.44), p(0.5, 0.66), p(0.72, 0.44)]);
            line(&[p(0.20, 0.84), p(0.80, 0.84)]);
        }
    }
}

/// A small icon in the text flow.
pub fn icon(ui: &mut Ui, icon: Icon, size: f32, color: Color32) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    paint(ui.painter(), rect, icon, color);
    response
}

/// How wide `icon_button` is.
pub const ICON_BUTTON: f32 = 28.0;

/// A square button with only an icon. `label` names it (tooltip, screen
/// readers); `tone` colours it on hover, for the destructive ones.
pub fn icon_button(ui: &mut Ui, icon: Icon, label: &str, tone: Option<Color32>) -> Response {
    let p = theme::palette(ui);
    let enabled = ui.is_enabled();
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(ICON_BUTTON), Sense::click());
    response.widget_info(|| WidgetInfo::labeled(Role::Button, enabled, label));
    if ui.is_rect_visible(rect) {
        let hot = response.hovered() || response.has_focus();
        if hot {
            ui.painter()
                .rect_filled(rect, CornerRadius::same(7), p.hover);
        }
        let color = match (hot, tone) {
            (true, Some(tone)) => tone,
            (true, None) => p.text,
            (false, _) => p.weak,
        };
        paint(ui.painter(), rect.shrink(6.0), icon, color);
    }
    response.on_hover_text(label)
}

/// How wide `theme_switch` is.
pub const THEME_SWITCH: f32 = 56.0;

/// The light and the dark theme side by side, the one in use lit: a switch,
/// so it is not taken for the settings beside it. `label` names what a click
/// does.
pub fn theme_switch(ui: &mut Ui, dark: bool, label: &str) -> Response {
    let p = theme::palette(ui);
    let enabled = ui.is_enabled();
    let (rect, response) = ui.allocate_exact_size(vec2(THEME_SWITCH, 28.0), Sense::click());
    response.widget_info(|| WidgetInfo::labeled(Role::Button, enabled, label));
    if ui.is_rect_visible(rect) {
        let round = CornerRadius::same(255);
        let hot = response.hovered() || response.has_focus();
        let track = if hot { p.hover } else { p.raised };
        let border = Stroke::new(1.0, p.border);
        ui.painter()
            .rect(rect, round, track, border, egui::StrokeKind::Inside);
        let half = |x| Rect::from_min_size(rect.min + vec2(x, 0.0), vec2(28.0, 28.0)).shrink(3.0);
        let at = ui.ctx().animate_bool_responsive(response.id, dark);
        let knob = half(at * (THEME_SWITCH - 28.0));
        ui.painter().rect_filled(knob, round, p.knob);
        for (icon, x, on, lit) in [
            (Icon::Sun, 0.0, !dark, p.sun),
            (Icon::Moon, THEME_SWITCH - 28.0, dark, p.text),
        ] {
            let color = if on { lit } else { p.weak };
            paint(ui.painter(), half(x).shrink(3.5), icon, color);
        }
    }
    response.on_hover_text(label)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Filled with the accent: the one thing to do here.
    Primary,
    /// Raised and outlined: everything else.
    Secondary,
    /// Filled red: confirming something that cannot be undone.
    Danger,
}

/// How wide `button` draws one with an icon and `text`.
pub fn button_width(ui: &Ui, text: &str) -> f32 {
    let font = egui::FontId::proportional(14.0);
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), font, Color32::WHITE);
    galley.size().x + 22.0 + 26.0
}

/// A button with an optional icon before its text.
pub fn button(ui: &mut Ui, kind: Kind, icon: Option<Icon>, text: &str) -> Response {
    let p = theme::palette(ui);
    let enabled = ui.is_enabled();
    let font = match kind {
        Kind::Primary | Kind::Danger => theme::strong(14.0),
        Kind::Secondary => egui::FontId::proportional(14.0),
    };
    let fg = match kind {
        Kind::Primary | Kind::Danger => p.on_accent,
        Kind::Secondary => p.text,
    };
    let galley = ui.painter().layout_no_wrap(text.to_owned(), font, fg);
    let icon_w = if icon.is_some() { 16.0 + 6.0 } else { 0.0 };
    let size = vec2(galley.size().x + icon_w + 26.0, 30.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    response.widget_info(|| WidgetInfo::labeled(Role::Button, enabled, text));
    if ui.is_rect_visible(rect) {
        let hot = enabled && (response.hovered() || response.has_focus());
        let (fill, stroke) = match kind {
            Kind::Primary if hot => (p.accent.gamma_multiply(0.85), Stroke::NONE),
            Kind::Primary => (p.accent, Stroke::NONE),
            Kind::Secondary if hot => (p.hover, Stroke::new(1.0, p.border)),
            Kind::Secondary => (p.raised, Stroke::new(1.0, p.border)),
            Kind::Danger if hot => (p.danger.gamma_multiply(0.85), Stroke::NONE),
            Kind::Danger => (p.danger, Stroke::NONE),
        };
        let fill = if enabled {
            fill
        } else {
            fill.gamma_multiply(0.5)
        };
        let fg = if enabled { fg } else { p.weak };
        ui.painter().rect(
            rect,
            CornerRadius::same(8),
            fill,
            stroke,
            egui::StrokeKind::Inside,
        );
        let mut x = rect.left() + 13.0;
        if let Some(icon) = icon {
            let r = Rect::from_center_size(egui::pos2(x + 8.0, rect.center().y), Vec2::splat(15.0));
            paint(ui.painter(), r, icon, fg);
            x += icon_w;
        }
        let pos = egui::pos2(x, rect.center().y - galley.size().y / 2.0);
        ui.painter()
            .galley_with_override_text_color(pos, galley, fg);
    }
    response
}

/// A small rounded label in a tone: a status, a count.
/// How wide `badge` would draw `text`.
pub fn badge_width(ui: &Ui, text: &str) -> f32 {
    let galley = ui.painter().layout_no_wrap(
        text.to_owned(),
        egui::FontId::proportional(12.0),
        Color32::WHITE,
    );
    galley.size().x + 16.0
}

pub fn badge(ui: &mut Ui, text: &str, color: Color32) -> Response {
    pill(ui, text, color, false)
}

/// A badge that does something when clicked.
pub fn badge_button(ui: &mut Ui, text: &str, color: Color32) -> Response {
    pill(ui, text, color, true).on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn pill(ui: &mut Ui, text: &str, color: Color32, clickable: bool) -> Response {
    let p = theme::palette(ui);
    let galley =
        ui.painter()
            .layout_no_wrap(text.to_owned(), egui::FontId::proportional(12.0), color);
    let size = galley.size() + vec2(16.0, 6.0);
    let (sense, role) = if clickable {
        (Sense::click(), Role::Button)
    } else {
        (Sense::hover(), Role::Label)
    };
    let (rect, response) = ui.allocate_exact_size(size, sense);
    response.widget_info(|| WidgetInfo::labeled(role, true, text));
    let color = if clickable && response.hovered() {
        color.gamma_multiply(1.2)
    } else {
        color
    };
    let alpha = if p.bg == theme::DARK.bg { 0.18 } else { 0.12 };
    ui.painter()
        .rect_filled(rect, CornerRadius::same(255), color.gamma_multiply(alpha));
    ui.painter()
        .galley(rect.center() - galley.size() / 2.0, galley, color);
    response
}

/// A slim, rounded progress bar.
pub fn progress(ui: &mut Ui, fraction: f32, width: f32, color: Color32) -> Response {
    let p = theme::palette(ui);
    let (rect, response) = ui.allocate_exact_size(vec2(width, 18.0), Sense::hover());
    let bar = Rect::from_center_size(rect.center(), vec2(width, 6.0));
    let radius = CornerRadius::same(3);
    ui.painter().rect_filled(bar, radius, p.track);
    let fraction = fraction.clamp(0.0, 1.0);
    if fraction > 0.0 {
        let mut fill = bar;
        fill.set_width((bar.width() * fraction).max(6.0));
        ui.painter().rect_filled(fill, radius, color);
    }
    response
}

/// The frame every job (and the detected links) sits in.
pub fn card(p: &Palette) -> Frame {
    Frame::new()
        .fill(p.card)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::symmetric(14, 10))
}
