use eframe::egui::{
    self, Color32, FontId, Frame, Label, Mesh, Rect, Response, RichText, Shape, Stroke, StrokeKind,
    Ui, Vec2, Visuals, pos2, vec2,
};
use std::sync::Arc;

const INK: Color32 = Color32::from_rgb(15, 33, 45);
const ACCENT: Color32 = Color32::from_rgb(110, 211, 233);

const HEADING: &str = "FrameCore headings";

pub fn setup(ctx: &egui::Context) {
    use egui::{FontData, FontDefinitions, FontFamily};
    let mut fonts = FontDefinitions::default();
    let mut headings = fonts.families[&FontFamily::Proportional].clone();
    if let Some(windows) = std::env::var_os("WINDIR") {
        let directory = std::path::Path::new(&windows).join("Fonts");
        if let Ok(data) = std::fs::read(directory.join("segoeui.ttf")) {
            fonts.font_data.insert(
                "Segoe UI".into(),
                std::sync::Arc::new(FontData::from_owned(data)),
            );
            fonts
                .families
                .entry(FontFamily::Proportional)
                .or_default()
                .insert(0, "Segoe UI".into());
        }
        if let Ok(data) = std::fs::read(directory.join("seguisb.ttf")) {
            fonts.font_data.insert(
                "Segoe UI Semibold".into(),
                std::sync::Arc::new(FontData::from_owned(data)),
            );
            headings.insert(0, "Segoe UI Semibold".into());
        }
    }
    fonts
        .families
        .insert(FontFamily::Name(HEADING.into()), headings);
    ctx.set_fonts(fonts);
    ctx.set_visuals(visuals(true));
}

pub fn visuals(dark: bool) -> Visuals {
    let (mut visuals, text, muted, panel, surface, field, hover, stroke, accent) = if dark {
        (
            Visuals::dark(),
            Color32::from_rgb(235, 243, 249),
            Color32::from_rgb(168, 188, 203),
            Color32::from_rgb(12, 20, 38),
            Color32::from_rgb(20, 34, 64),
            Color32::from_rgb(14, 27, 54),
            Color32::from_rgb(34, 53, 91),
            Color32::from_rgb(55, 76, 116),
            ACCENT,
        )
    } else {
        (
            Visuals::light(),
            INK,
            Color32::from_rgb(74, 99, 119),
            Color32::from_rgb(229, 239, 247),
            Color32::from_rgb(248, 252, 255),
            Color32::from_rgb(239, 247, 252),
            Color32::from_rgb(217, 234, 245),
            Color32::from_rgb(178, 200, 217),
            Color32::from_rgb(0, 100, 125),
        )
    };
    visuals.panel_fill = panel;
    visuals.window_fill = surface;
    visuals.window_stroke = Stroke::new(1.0, stroke);
    visuals.extreme_bg_color = field;
    visuals.faint_bg_color = mix(surface, hover, 0.42);
    visuals.text_edit_bg_color = Some(field);
    visuals.weak_text_color = Some(muted);
    visuals.hyperlink_color = accent;
    visuals.selection.bg_fill = mix(surface, accent, 0.19);
    visuals.selection.stroke = Stroke::new(1.0, text);
    for widget in [
        &mut visuals.widgets.noninteractive,
        &mut visuals.widgets.inactive,
        &mut visuals.widgets.hovered,
        &mut visuals.widgets.active,
        &mut visuals.widgets.open,
    ] {
        widget.bg_fill = field;
        widget.weak_bg_fill = field;
        widget.bg_stroke = Stroke::new(1.0, stroke);
        widget.fg_stroke = Stroke::new(1.0, text);
        widget.corner_radius = 8.into();
    }
    visuals.widgets.hovered.bg_fill = hover;
    visuals.widgets.hovered.weak_bg_fill = hover;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, mix(stroke, accent, 0.45));
    visuals.widgets.active.bg_stroke = Stroke::new(1.5, accent);
    visuals
}

#[derive(Default)]
pub struct Backdrop {
    cached: Option<(Rect, bool, Arc<Mesh>)>,
}

impl Backdrop {
    pub fn paint(&mut self, ui: &Ui) {
        let rect = ui.max_rect();
        let dark = ui.visuals().dark_mode;
        if self
            .cached
            .as_ref()
            .is_none_or(|(bounds, theme, _)| *bounds != rect || *theme != dark)
        {
            self.cached = Some((rect, dark, Arc::new(background_mesh(rect, dark))));
        }
        if let Some((_, _, mesh)) = &self.cached {
            ui.painter().add(Shape::Mesh(mesh.clone()));
        }
        paint_orbits(ui);
    }
}

fn background_mesh(rect: Rect, dark: bool) -> Mesh {
    // GPU interpolation keeps the gradient independent of window resolution.
    const COLUMNS: u32 = 24;
    const ROWS: u32 = 18;
    let (base, top, glow) = if dark {
        (
            Color32::from_rgb(10, 20, 57),
            Color32::from_rgb(20, 43, 122),
            Color32::from_rgb(77, 157, 204),
        )
    } else {
        (
            Color32::from_rgb(225, 236, 255),
            Color32::from_rgb(240, 247, 255),
            Color32::from_rgb(165, 207, 252),
        )
    };
    let mut mesh = Mesh::default();
    for row in 0..=ROWS {
        let y = row as f32 / ROWS as f32;
        for column in 0..=COLUMNS {
            let x = column as f32 / COLUMNS as f32;
            let position = rect.min + vec2(rect.width() * x, rect.height() * y);
            let upper = (1.0 - y).powi(2);
            let dx = (x - 0.90) * 1.45;
            let dy = (y - 0.02) * 2.0;
            let light = (-(dx * dx + dy * dy)).exp() * upper * 0.78;
            mesh.colored_vertex(position, mix(mix(base, top, upper), glow, light));
            if row > 0 && column > 0 {
                let current = row * (COLUMNS + 1) + column;
                let top_right = current - COLUMNS - 1;
                mesh.add_triangle(top_right - 1, top_right, current);
                mesh.add_triangle(top_right - 1, current, current - 1);
            }
        }
    }
    mesh
}

fn paint_orbits(ui: &Ui) {
    let rect = ui.max_rect();
    let painter = ui.painter();
    let line = Color32::from_rgba_unmultiplied(190, 218, 255, 38);
    for (offset, scale) in [(0.0, 1.0), (44.0, 0.82)] {
        let points = (0..=64)
            .map(|index| {
                let t = index as f32 / 64.0;
                let x = rect.left() + rect.width() * t;
                let y =
                    rect.bottom() - rect.height() * (0.16 + 0.83 * t * scale) + offset * (1.0 - t);
                pos2(x, y)
            })
            .collect::<Vec<_>>();
        painter.add(Shape::line(points, Stroke::new(1.0, line)));
    }
    let points = (0..=64)
        .map(|index| {
            let t = index as f32 / 64.0;
            let x = rect.left() + rect.width() * (0.34 + t * 0.66);
            let y = rect.bottom() - rect.height() * (0.02 + t * 0.98);
            pos2(x, y)
        })
        .collect::<Vec<_>>();
    painter.add(Shape::line(points, Stroke::new(1.0, line)));
}

fn mix(first: Color32, second: Color32, amount: f32) -> Color32 {
    let channel = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * amount).round() as u8;
    Color32::from_rgb(
        channel(first.r(), second.r()),
        channel(first.g(), second.g()),
        channel(first.b(), second.b()),
    )
}

pub fn navigation(ui: &mut Ui, buttons: impl FnOnce(&mut Ui)) {
    Frame::new()
        .inner_margin(egui::Margin::symmetric(18, 10))
        .fill(ui.visuals().extreme_bg_color)
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.vertical_centered(|ui| {
                ui.allocate_ui_with_layout(
                    vec2(ui.available_width().min(384.0), 36.0),
                    egui::Layout::left_to_right(egui::Align::Center),
                    buttons,
                );
            });
        });
    let edge = ui.cursor().top() - ui.spacing().item_spacing.y;
    ui.painter().line_segment(
        [
            pos2(ui.max_rect().left(), edge),
            pos2(ui.max_rect().right(), edge),
        ],
        ui.visuals().window_stroke,
    );
}

pub fn hero(ui: &mut Ui, controls: impl FnOnce(&mut Ui), details: impl FnOnce(&mut Ui)) {
    ui.add_space(22.0);
    ui.vertical_centered(|ui| {
        ui.set_max_width(ui.available_width());
        ui.add_space(8.0);
        controls(ui);
        ui.add_space(28.0);
        ui.allocate_ui_with_layout(
            vec2(ui.available_width().min(640.0), 0.0),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                ui.set_min_width(ui.available_width());
                hero_details(ui, details);
            },
        );
    });
}

fn hero_details(ui: &mut Ui, details: impl FnOnce(&mut Ui)) {
    Frame::new()
        .inner_margin(16)
        .corner_radius(10)
        .fill(ui.visuals().extreme_bg_color)
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            details(ui);
        });
}

pub fn title(ui: &mut Ui, title: &str, hero: bool) {
    let width = ui.available_width();
    let size = if hero {
        (width * 0.13).clamp(34.0, 49.0)
    } else {
        (width * 0.10).clamp(30.0, 38.0)
    };
    ui.add(
        Label::new(
            RichText::new(title)
                .size(size)
                .family(egui::FontFamily::Name(HEADING.into())),
        )
        .wrap(),
    );
}

pub fn section_title(ui: &mut Ui, title: &str) {
    ui.label(
        RichText::new(title)
            .size(18.0)
            .family(egui::FontFamily::Name(HEADING.into())),
    );
}

pub fn tab(ui: &mut Ui, title: &str, selected: bool, width: f32) -> Response {
    let accent = ui.visuals().hyperlink_color;
    let text = if selected {
        RichText::new(title).color(accent).strong()
    } else {
        RichText::new(title).weak()
    };
    let response = ui.add(
        egui::Button::new(text)
            .frame_when_inactive(selected)
            .selected(selected)
            .corner_radius(7)
            .min_size(vec2(width, 36.0)),
    );
    if response.has_focus() {
        ui.painter().rect_stroke(
            response.rect.shrink(1.0),
            6,
            Stroke::new(1.5, accent),
            StrokeKind::Inside,
        );
    }
    response
}

pub fn sheet<R>(ui: &mut Ui, body: impl FnOnce(&mut Ui) -> R) -> R {
    Frame::new()
        .inner_margin(20)
        .corner_radius(13)
        .fill(ui.visuals().window_fill)
        .stroke(ui.visuals().window_stroke)
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            body(ui)
        })
        .inner
}

pub fn row(ui: &mut Ui, title: &str, hint: &str, open: bool, body: impl FnOnce(&mut Ui)) {
    let mut label = egui::text::LayoutJob::default();
    let fg = ui.visuals().text_color();
    let muted = ui.visuals().weak_text_color();
    label.append(
        title,
        0.0,
        egui::TextFormat::simple(FontId::proportional(15.0), fg),
    );
    if !hint.is_empty() {
        label.append(
            "   ·   ",
            0.0,
            egui::TextFormat::simple(FontId::proportional(12.0), muted),
        );
        label.append(
            hint,
            0.0,
            egui::TextFormat::simple(FontId::proportional(12.0), muted),
        );
    }
    Frame::new()
        .inner_margin(egui::Margin::symmetric(14, 11))
        .corner_radius(10)
        .fill(ui.visuals().window_fill)
        .stroke(ui.visuals().window_stroke)
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            let response = egui::CollapsingHeader::new(label)
                .id_salt(title)
                .default_open(open)
                .wrap_mode(egui::TextWrapMode::Wrap)
                .show_unindented(ui, |ui| {
                    ui.add_space(5.0);
                    body(ui);
                    ui.add_space(4.0);
                });
            if response.header_response.has_focus() {
                ui.painter().rect_stroke(
                    response.header_response.rect,
                    4,
                    Stroke::new(1.5, ui.visuals().hyperlink_color),
                    StrokeKind::Inside,
                );
            }
        });
}

pub fn status(ui: &mut Ui, label: &str, color: Color32, filled: bool) {
    let label = RichText::new(label).size(15.0);
    let text_width = ui
        .painter()
        .layout_no_wrap(label.text().to_owned(), FontId::proportional(15.0), color)
        .size()
        .x;
    let width = (text_width + 24.0).min(ui.available_width());
    ui.allocate_ui_with_layout(
        vec2(width, 20.0),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            let (rect, _) = ui.allocate_exact_size(Vec2::splat(11.0), egui::Sense::hover());
            let painter = ui.painter();
            if filled {
                painter.circle_filled(rect.center(), 4.0, color);
            } else {
                painter.circle_stroke(rect.center(), 4.0, Stroke::new(1.2, color));
            }
            ui.add(Label::new(label).wrap());
        },
    );
}

pub fn primary(label: &str) -> egui::Button<'_> {
    egui::Button::new(RichText::new(label).color(INK).strong())
        .fill(ACCENT)
        .stroke(Stroke::new(1.0, Color32::from_rgb(92, 178, 198)))
        .min_size(vec2(0.0, 36.0))
}

pub fn power(ui: &mut Ui, label: &str, enabled: bool, active: bool) -> Response {
    let highlighted = enabled && !active;
    let text = RichText::new(format!("   {label}")).strong();
    let mut button = egui::Button::new(if highlighted { text.color(INK) } else { text })
        .corner_radius(8)
        .min_size(vec2(0.0, 44.0));
    if highlighted {
        button = button.fill(ACCENT).stroke(Stroke::new(1.0, ACCENT));
    }
    let response = ui.add_enabled(enabled, button);
    let center = pos2(response.rect.left() + 22.0, response.rect.center().y);
    let fill = if highlighted {
        Color32::from_rgb(38, 104, 124)
    } else if active || enabled {
        ui.visuals().hyperlink_color
    } else {
        ui.visuals().weak_text_color()
    };
    let glyph = if highlighted || !ui.visuals().dark_mode {
        Color32::WHITE
    } else {
        INK
    };
    ui.painter().circle_filled(center, 13.0, fill);
    let points = (0..=18)
        .map(|i| {
            let angle = -std::f32::consts::FRAC_PI_4 + i as f32 / 18.0 * std::f32::consts::PI * 1.5;
            center + vec2(angle.cos(), angle.sin()) * 6.0
        })
        .collect();
    ui.painter()
        .add(Shape::line(points, Stroke::new(1.4, glyph)));
    ui.painter()
        .line_segment([center - vec2(0.0, 8.0), center], Stroke::new(1.4, glyph));
    response
}

pub fn meter(ui: &mut Ui, label: &str, value: &str, detail: &str, fraction: Option<f32>) {
    ui.label(RichText::new(label).weak());
    ui.add(Label::new(RichText::new(value).strong().size(24.0)).wrap());
    if !detail.is_empty() {
        ui.add(Label::new(RichText::new(detail).weak().size(12.0)).truncate())
            .on_hover_text(detail);
    }
    if let Some(fraction) = fraction {
        ui.add(
            egui::ProgressBar::new(fraction.clamp(0.0, 1.0))
                .desired_height(7.0)
                .corner_radius(5)
                .fill(ui.visuals().hyperlink_color),
        );
    }
}

pub fn frame_times(ui: &mut Ui, series: &[f64]) {
    ui.label(RichText::new("Время кадра").strong());
    let (card, _) = ui.allocate_exact_size(vec2(ui.available_width(), 170.0), egui::Sense::hover());
    let painter = ui.painter_at(card);
    let visual = ui.visuals();
    let accent = visual.hyperlink_color;
    let muted = visual.weak_text_color();
    painter.rect_filled(card, 9.0, visual.extreme_bg_color);
    painter.rect_stroke(card, 9.0, visual.window_stroke, StrokeKind::Inside);

    let chart = Rect::from_min_max(card.min + vec2(58.0, 15.0), card.max - vec2(15.0, 27.0));
    if chart.width() <= 0.0 {
        return;
    }
    let peak = series.iter().copied().fold(50.0_f64, f64::max);
    let span: f64 = series.iter().sum();
    let font = FontId::proportional(11.0);
    for fraction in [0.0, 0.5, 1.0] {
        let y = chart.bottom() - chart.height() * fraction;
        painter.line_segment(
            [pos2(chart.left(), y), pos2(chart.right(), y)],
            visual.window_stroke,
        );
        painter.text(
            pos2(chart.left() - 8.0, y),
            egui::Align2::RIGHT_CENTER,
            format!("{:.0} мс", peak * f64::from(fraction)),
            font.clone(),
            muted,
        );
    }

    painter.text(
        chart.left_bottom() + vec2(0.0, 7.0),
        egui::Align2::LEFT_TOP,
        "0 с",
        font.clone(),
        muted,
    );
    painter.text(
        chart.right_bottom() + vec2(0.0, 7.0),
        egui::Align2::RIGHT_TOP,
        format!("{:.1} с", span / 1000.0),
        font,
        muted,
    );
    if !span.is_finite() || span <= 0.0 {
        return;
    }

    let bucket_count = (chart.width() as usize).max(2);
    let mut peaks = vec![0.0_f64; bucket_count];
    let mut elapsed = 0.0;
    for &frame_time in series {
        elapsed += frame_time;
        let bucket = ((elapsed / span) * (bucket_count - 1) as f64) as usize;
        peaks[bucket] = peaks[bucket].max(frame_time);
    }
    let points = peaks
        .iter()
        .enumerate()
        .filter(|(_, time)| **time > 0.0)
        .map(|(i, time)| {
            pos2(
                chart.left() + chart.width() * (i as f32 / (bucket_count - 1) as f32),
                chart.bottom() - chart.height() * (*time / peak) as f32,
            )
        })
        .collect::<Vec<_>>();
    if points.len() < 2 {
        return;
    }
    let mut fill = Mesh::default();
    let tint = accent.gamma_multiply(0.20);
    for (i, &point) in points.iter().enumerate() {
        fill.colored_vertex(point, tint);
        fill.colored_vertex(pos2(point.x, chart.bottom()), Color32::TRANSPARENT);
        if i > 0 {
            let at = (i * 2) as u32;
            fill.add_triangle(at - 2, at, at - 1);
            fill.add_triangle(at, at + 1, at - 1);
        }
    }
    painter.add(Shape::mesh(fill));
    painter.add(Shape::line(points, Stroke::new(1.6, accent)));
}
