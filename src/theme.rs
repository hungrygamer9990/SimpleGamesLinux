//! COSMIC-inspired dark theme palette and reusable UI primitives for egui.

use eframe::egui::{
    self, Color32, CornerRadius, CursorIcon, FontId, Margin, Pos2, Rect, ResizeDirection,
    RichText, Sense, Stroke, StrokeKind, Vec2, ViewportCommand,
};

// Layered dark surfaces modeled after System76's COSMIC desktop palette.
pub const BG_CANVAS: Color32 = Color32::from_rgb(20, 21, 25);
pub const BG_HEADER: Color32 = Color32::from_rgb(26, 28, 33);
pub const BG_SURFACE: Color32 = Color32::from_rgb(31, 33, 40);
pub const BG_COMPONENT: Color32 = Color32::from_rgb(39, 42, 50);
pub const BG_CONTROL: Color32 = Color32::from_rgb(49, 53, 64);
pub const BG_CONTROL_HOVER: Color32 = Color32::from_rgb(61, 66, 80);

pub const BORDER_SUBTLE: Color32 = Color32::from_rgb(58, 62, 74);
pub const BORDER_STRONG: Color32 = Color32::from_rgb(84, 90, 106);

pub const ACCENT: Color32 = Color32::from_rgb(99, 208, 223);
pub const ACCENT_FILL: Color32 = Color32::from_rgba_premultiplied(24, 52, 58, 210);
pub const ACCENT_TEXT: Color32 = Color32::from_rgb(15, 22, 26);
pub const RUST_WARM: Color32 = Color32::from_rgb(232, 134, 84);

pub const TEXT_PRIMARY: Color32 = Color32::from_rgb(238, 240, 245);
pub const TEXT_MUTED: Color32 = Color32::from_rgb(154, 161, 176);

pub const OK: Color32 = Color32::from_rgb(112, 214, 144);
pub const WARN: Color32 = Color32::from_rgb(242, 189, 92);
pub const ERROR: Color32 = Color32::from_rgb(238, 102, 110);

/// Applies the COSMIC dark visual style globally to an egui context.
pub fn apply(ctx: &egui::Context) {
    ctx.set_theme(egui::Theme::Dark);
    ctx.all_styles_mut(|style| {
        style.spacing.item_spacing = Vec2::new(8.0, 7.0);
        style.spacing.button_padding = Vec2::new(12.0, 6.0);
        style.spacing.menu_margin = Margin::same(8);
        style.spacing.window_margin = Margin::same(14);
        style.spacing.interact_size.y = 28.0;

        let v = &mut style.visuals;
        v.dark_mode = true;
        v.panel_fill = BG_CANVAS;
        v.window_fill = BG_SURFACE;
        v.extreme_bg_color = Color32::from_rgb(15, 16, 20);
        v.faint_bg_color = BG_COMPONENT;

        v.window_corner_radius = CornerRadius::same(14);
        v.menu_corner_radius = CornerRadius::same(10);
        v.window_stroke = Stroke::new(1.0, BORDER_SUBTLE);
        v.popup_shadow = egui::epaint::Shadow {
            offset: [0, 6],
            blur: 18,
            spread: 0,
            color: Color32::from_black_alpha(120),
        };
        v.window_shadow = v.popup_shadow;

        v.override_text_color = Some(TEXT_PRIMARY);
        v.hyperlink_color = ACCENT;
        v.selection.bg_fill = Color32::from_rgb(35, 86, 102);
        v.selection.stroke = Stroke::new(1.0, ACCENT);

        v.widgets.noninteractive.bg_fill = BG_SURFACE;
        v.widgets.noninteractive.weak_bg_fill = BG_COMPONENT;
        v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, BORDER_SUBTLE);
        v.widgets.noninteractive.fg_stroke = Stroke::new(1.0, TEXT_MUTED);
        v.widgets.noninteractive.corner_radius = CornerRadius::same(8);

        v.widgets.inactive.bg_fill = BG_CONTROL;
        v.widgets.inactive.weak_bg_fill = BG_COMPONENT;
        v.widgets.inactive.bg_stroke = Stroke::new(1.0, BORDER_SUBTLE);
        v.widgets.inactive.fg_stroke = Stroke::new(1.0, TEXT_PRIMARY);
        v.widgets.inactive.corner_radius = CornerRadius::same(8);

        v.widgets.hovered.bg_fill = BG_CONTROL_HOVER;
        v.widgets.hovered.weak_bg_fill = BG_CONTROL;
        v.widgets.hovered.bg_stroke = Stroke::new(1.0, ACCENT.gamma_multiply(0.7));
        v.widgets.hovered.fg_stroke = Stroke::new(1.2, Color32::WHITE);
        v.widgets.hovered.corner_radius = CornerRadius::same(8);

        v.widgets.active.bg_fill = ACCENT.gamma_multiply(0.28);
        v.widgets.active.weak_bg_fill = ACCENT.gamma_multiply(0.22);
        v.widgets.active.bg_stroke = Stroke::new(1.2, ACCENT);
        v.widgets.active.fg_stroke = Stroke::new(1.5, Color32::WHITE);
        v.widgets.active.corner_radius = CornerRadius::same(8);

        v.widgets.open.bg_fill = BG_CONTROL_HOVER;
        v.widgets.open.weak_bg_fill = BG_CONTROL;
        v.widgets.open.bg_stroke = Stroke::new(1.0, ACCENT);
        v.widgets.open.fg_stroke = Stroke::new(1.2, Color32::WHITE);
        v.widgets.open.corner_radius = CornerRadius::same(8);
    });
}

/// COSMIC-style header/status panel frame.
pub fn bar_frame(bg: Color32, border_bottom: bool) -> egui::Frame {
    egui::Frame::NONE
        .fill(bg)
        .inner_margin(Margin::symmetric(14, 8))
        .stroke(if border_bottom {
            Stroke::new(1.0, BORDER_SUBTLE)
        } else {
            Stroke::NONE
        })
}

/// Elevated COSMIC section container with title and clean rounded surface.
pub fn section(ui: &mut egui::Ui, title: &str, body: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::NONE
        .fill(BG_SURFACE)
        .stroke(Stroke::new(1.0, BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(16))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new(title)
                    .size(15.5)
                    .strong()
                    .color(TEXT_PRIMARY),
            );
            ui.add_space(6.0);
            body(ui);
        });
    ui.add_space(10.0);
}

/// Pill-shaped navigation tab button used in the COSMIC top header bar.
pub fn nav_pill(ui: &mut egui::Ui, label: &str, active: bool, badge: Option<&str>) -> egui::Response {
    let mut text = label.to_string();
    if let Some(b) = badge {
        text = format!("{label}  {b}");
    }
    let font = FontId::proportional(14.5);
    let galley = ui.painter().layout_no_wrap(
        text.clone(),
        font.clone(),
        if active { ACCENT } else { TEXT_PRIMARY },
    );
    let pad = Vec2::new(16.0, 7.0);
    let size = galley.size() + pad * 2.0;
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
    let hovered = resp.hovered();
    let fill = if active {
        ACCENT_FILL
    } else if hovered {
        BG_CONTROL
    } else {
        Color32::TRANSPARENT
    };
    let stroke = if active {
        Stroke::new(1.0, ACCENT.gamma_multiply(0.75))
    } else if hovered {
        Stroke::new(1.0, BORDER_SUBTLE)
    } else {
        Stroke::NONE
    };
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, CornerRadius::same(255), fill);
    if stroke != Stroke::NONE {
        painter.rect_stroke(rect, CornerRadius::same(255), stroke, StrokeKind::Inside);
    }
    painter.galley(
        rect.center() - galley.size() * 0.5,
        galley,
        if active { ACCENT } else { TEXT_PRIMARY },
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum WindowBtn {
    Minimize,
    Maximize,
    Close,
}

/// COSMIC-style client-side window control button (minimize / maximize / close).
pub fn window_control_button(
    ui: &mut egui::Ui,
    kind: WindowBtn,
    maximized: bool,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(28.0), Sense::click());
    let hovered = resp.hovered();
    let pressed = resp.is_pointer_button_down_on();
    let is_close = kind == WindowBtn::Close;

    let fill = if is_close {
        if pressed {
            ERROR.gamma_multiply(0.85)
        } else if hovered {
            Color32::from_rgba_unmultiplied(238, 102, 110, 56)
        } else {
            BG_COMPONENT
        }
    } else if pressed {
        BG_CONTROL_HOVER
    } else if hovered {
        BG_CONTROL
    } else {
        BG_COMPONENT
    };

    let stroke = if is_close && hovered {
        Stroke::new(1.0, ERROR.gamma_multiply(0.75))
    } else if hovered {
        Stroke::new(1.0, BORDER_STRONG)
    } else {
        Stroke::new(1.0, BORDER_SUBTLE)
    };

    let icon_color = if is_close && pressed {
        Color32::WHITE
    } else if is_close && hovered {
        ERROR
    } else if hovered {
        Color32::WHITE
    } else {
        TEXT_PRIMARY
    };

    let p = ui.painter_at(rect);
    p.rect_filled(rect, CornerRadius::same(255), fill);
    p.rect_stroke(rect, CornerRadius::same(255), stroke, StrokeKind::Inside);

    let c = rect.center();
    let s = Stroke::new(1.5, icon_color);
    match kind {
        WindowBtn::Minimize => {
            p.line_segment([Pos2::new(c.x - 4.5, c.y + 1.0), Pos2::new(c.x + 4.5, c.y + 1.0)], s);
        }
        WindowBtn::Maximize => {
            if maximized {
                let back = Rect::from_center_size(c + Vec2::new(1.5, -1.5), Vec2::splat(7.5));
                let front = Rect::from_center_size(c + Vec2::new(-1.5, 1.5), Vec2::splat(7.5));
                p.rect_stroke(back, CornerRadius::same(1), s, StrokeKind::Inside);
                p.rect_filled(front, CornerRadius::same(1), fill);
                p.rect_stroke(front, CornerRadius::same(1), s, StrokeKind::Inside);
            } else {
                let box_r = Rect::from_center_size(c, Vec2::splat(9.0));
                p.rect_stroke(box_r, CornerRadius::same(2), s, StrokeKind::Inside);
            }
        }
        WindowBtn::Close => {
            let d = 4.2;
            p.line_segment([Pos2::new(c.x - d, c.y - d), Pos2::new(c.x + d, c.y + d)], s);
            p.line_segment([Pos2::new(c.x + d, c.y - d), Pos2::new(c.x - d, c.y + d)], s);
        }
    }

    resp.on_hover_cursor(CursorIcon::PointingHand)
}

/// Draws a crisp outer window border and invisible edge/corner resize handles for
/// undecorated COSMIC client-side windows.
pub fn window_frame_and_resize(ctx: &egui::Context) {
    let rect = ctx.content_rect();
    let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
    if !maximized {
        ctx.layer_painter(egui::LayerId::new(
            egui::Order::Foreground,
            egui::Id::unique("cosmic-window-border"),
        ))
        .rect_stroke(
            rect,
            CornerRadius::ZERO,
            Stroke::new(1.0, BORDER_STRONG),
            StrokeKind::Inside,
        );
    }
    if maximized {
        return;
    }

    let edge = 5.0;
    let corner = 12.0;
    let zones = [
        (
            "nw",
            Rect::from_min_max(rect.min, rect.min + Vec2::splat(corner)),
            ResizeDirection::NorthWest,
            CursorIcon::ResizeNwSe,
        ),
        (
            "ne",
            Rect::from_min_max(
                Pos2::new(rect.max.x - corner, rect.min.y),
                Pos2::new(rect.max.x, rect.min.y + corner),
            ),
            ResizeDirection::NorthEast,
            CursorIcon::ResizeNeSw,
        ),
        (
            "sw",
            Rect::from_min_max(
                Pos2::new(rect.min.x, rect.max.y - corner),
                Pos2::new(rect.min.x + corner, rect.max.y),
            ),
            ResizeDirection::SouthWest,
            CursorIcon::ResizeNeSw,
        ),
        (
            "se",
            Rect::from_min_max(rect.max - Vec2::splat(corner), rect.max),
            ResizeDirection::SouthEast,
            CursorIcon::ResizeNwSe,
        ),
        (
            "n",
            Rect::from_min_max(
                Pos2::new(rect.min.x + corner, rect.min.y),
                Pos2::new(rect.max.x - corner, rect.min.y + edge),
            ),
            ResizeDirection::North,
            CursorIcon::ResizeVertical,
        ),
        (
            "s",
            Rect::from_min_max(
                Pos2::new(rect.min.x + corner, rect.max.y - edge),
                Pos2::new(rect.max.x - corner, rect.max.y),
            ),
            ResizeDirection::South,
            CursorIcon::ResizeVertical,
        ),
        (
            "w",
            Rect::from_min_max(
                Pos2::new(rect.min.x, rect.min.y + corner),
                Pos2::new(rect.min.x + edge, rect.max.y - corner),
            ),
            ResizeDirection::West,
            CursorIcon::ResizeHorizontal,
        ),
        (
            "e",
            Rect::from_min_max(
                Pos2::new(rect.max.x - edge, rect.min.y + corner),
                Pos2::new(rect.max.x, rect.max.y - corner),
            ),
            ResizeDirection::East,
            CursorIcon::ResizeHorizontal,
        ),
    ];

    egui::Area::new(egui::Id::unique("window-resize-handles"))
        .order(egui::Order::Foreground)
        .fixed_pos(rect.min)
        .show(ctx, |ui| {
            for (tag, zrect, dir, cursor) in zones {
                let resp = ui.interact(
                    zrect,
                    ui.scope_id().with(("win-resize", tag)),
                    Sense::drag(),
                );
                if resp.hovered() {
                    ctx.set_cursor_icon(cursor);
                }
                if resp.drag_started() {
                    ctx.send_viewport_cmd(ViewportCommand::BeginResize(dir));
                }
            }
        });
}

/// Primary COSMIC accent button.
pub fn primary_button(label: impl Into<String>) -> egui::Button<'static> {
    egui::Button::new(RichText::new(label.into()).strong().color(ACCENT_TEXT))
        .fill(ACCENT)
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(8))
}

/// Small pill tag (e.g. Steam, SKSE64, SMAPI, Running).
pub fn badge(ui: &mut egui::Ui, text: &str, color: Color32) {
    let fill = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 28);
    let stroke = Stroke::new(1.0, color.gamma_multiply(0.55));
    egui::Frame::NONE
        .fill(fill)
        .stroke(stroke)
        .corner_radius(CornerRadius::same(255))
        .inner_margin(Margin::symmetric(8, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(11.5).strong().color(color));
        });
}
