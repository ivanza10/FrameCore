use eframe::egui::{
    self, Color32, ColorImage, FontId, Frame, Image, Label, Rect, Response, RichText, Shape,
    Stroke, StrokeKind, TextureHandle, TextureOptions, Ui, Vec2, Visuals, pos2, vec2,
};

const NIGHT: Color32 = Color32::from_rgb(13, 24, 60);
const COBALT: Color32 = Color32::from_rgb(48, 72, 223);
const AQUA: Color32 = Color32::from_rgb(131, 238, 235);
const SNOW: Color32 = Color32::from_rgb(245, 248, 255);
const MIST: Color32 = Color32::from_rgb(197, 210, 250);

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
            SNOW,
            MIST,
            Color32::from_rgb(10, 16, 36),
            Color32::from_rgb(16, 27, 70),
            Color32::from_rgb(16, 26, 60),
            Color32::from_rgb(28, 48, 108),
            Color32::from_rgb(81, 103, 163),
            AQUA,
        )
    } else {
        (
            Visuals::light(),
            NIGHT,
            Color32::from_rgb(47, 65, 108),
            Color32::from_rgb(232, 239, 251),
            Color32::from_rgb(248, 251, 255),
            Color32::WHITE,
            Color32::from_rgb(209, 229, 250),
            Color32::from_rgb(146, 168, 208),
            Color32::from_rgb(0, 100, 116),
        )
    };
    visuals.panel_fill = panel;
    visuals.window_fill = surface;
    visuals.window_stroke = Stroke::new(1.0, stroke);
    visuals.extreme_bg_color = field;
    visuals.faint_bg_color = hover.gamma_multiply(0.55);
    visuals.text_edit_bg_color = Some(field);
    visuals.weak_text_color = Some(muted);
    visuals.hyperlink_color = accent;
    visuals.selection.bg_fill = accent.gamma_multiply(0.35);
    visuals.selection.stroke = Stroke::new(1.0, text);
    for widget in [
        &mut visuals.widgets.noninteractive,
        &mut visuals.widgets.inactive,
        &mut visuals.widgets.hovered,
        &mut visuals.widgets.active,
        &mut visuals.widgets.open,
    ] {
        widget.bg_fill = surface;
        widget.weak_bg_fill = surface;
        widget.bg_stroke = Stroke::new(1.0, stroke);
        widget.fg_stroke = Stroke::new(1.0, text);
        widget.corner_radius = 7.into();
    }
    visuals.widgets.hovered.bg_fill = hover;
    visuals.widgets.hovered.weak_bg_fill = hover;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, accent);
    visuals.widgets.active.bg_stroke = Stroke::new(1.5, accent);
    visuals
}

#[derive(Default)]
pub struct Backdrop {
    dark: Option<TextureHandle>,
    light: Option<TextureHandle>,
}

impl Backdrop {
    pub fn paint(&mut self, ui: &Ui, rect: Rect) {
        let dark = ui.visuals().dark_mode;
        let texture = if dark {
            &mut self.dark
        } else {
            &mut self.light
        };
        let texture = texture.get_or_insert_with(|| {
            let size = [512, 384];
            let mut pixels = Vec::with_capacity(size[0] * size[1]);
            for row in 0..size[1] {
                for column in 0..size[0] {
                    let x = column as f32 / (size[0] - 1) as f32;
                    let y = row as f32 / (size[1] - 1) as f32;
                    pixels.push(background_pixel(x, y, dark));
                }
            }
            ui.ctx().load_texture(
                if dark {
                    "FrameCore blue waves"
                } else {
                    "FrameCore silver waves"
                },
                ColorImage::new(size, pixels),
                TextureOptions::LINEAR,
            )
        });
        Image::new((texture.id(), rect.size()))
            .corner_radius(18)
            .paint_at(ui, rect);
        ui.painter()
            .rect_stroke(rect, 18, ui.visuals().window_stroke, StrokeKind::Inside);
    }
}

fn background_pixel(x: f32, y: f32, dark: bool) -> Color32 {
    let light = (1.0 - ((x - 0.81) / 0.68).hypot((y + 0.12) / 0.77)).max(0.0);
    let cobalt = (1.0 - ((x - 0.73) / 0.9).hypot((y - 1.03) / 0.83)).max(0.0);
    let (mut color, bend) = if dark {
        (
            mix(
                mix(NIGHT, COBALT, 0.13 * x + 0.64 * cobalt),
                AQUA,
                light.powi(2) * 0.43,
            ),
            Color32::from_rgb(164, 196, 255),
        )
    } else {
        (
            mix(
                mix(
                    Color32::from_rgb(244, 249, 255),
                    Color32::from_rgb(158, 177, 251),
                    cobalt * 0.75,
                ),
                Color32::from_rgb(153, 229, 234),
                light.powi(2),
            ),
            Color32::from_rgb(96, 128, 222),
        )
    };
    for edge in [
        0.27 + 0.98 * (x - 1.06).powi(2),
        0.45 + 0.74 * (x - 0.66).powi(2) - 0.18 * x,
    ] {
        let distance = y - edge;
        let line = (1.0 - distance.abs() / 0.004).max(0.0);
        let shade = (0.13 - distance * 0.3).clamp(0.0, 0.13);
        color = mix(
            color,
            bend,
            line * 0.32 + if distance >= 0.0 { shade } else { 0.0 },
        );
    }
    color
}

fn mix(first: Color32, second: Color32, amount: f32) -> Color32 {
    let channel = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * amount).round() as u8;
    Color32::from_rgb(
        channel(first.r(), second.r()),
        channel(first.g(), second.g()),
        channel(first.b(), second.b()),
    )
}

pub fn title(ui: &mut Ui, title: &str, hero: bool) {
    let width = ui.available_width();
    let size = if hero {
        (width * 0.112).clamp(40.0, 77.0)
    } else {
        (width * 0.082).clamp(32.0, 57.0)
    };
    ui.vertical_centered(|ui| {
        ui.add(
            Label::new(
                RichText::new(title)
                    .size(size)
                    .family(egui::FontFamily::Name(HEADING.into()))
                    .strong(),
            )
            .wrap(),
        )
    });
}

pub fn tab(ui: &mut Ui, title: &str, selected: bool, width: f32) -> Response {
    let text = if selected {
        RichText::new(title).strong()
    } else {
        RichText::new(title).weak()
    };
    let response = ui.add(
        egui::Button::new(text)
            .frame_when_inactive(false)
            .selected(selected)
            .frame(false)
            .min_size(vec2(width, 35.0)),
    );
    let rect = response.rect;
    let accent = ui.visuals().hyperlink_color;
    let line = if selected {
        Stroke::new(2.0, accent)
    } else {
        ui.visuals().window_stroke
    };
    ui.painter()
        .line_segment([rect.left_bottom(), rect.right_bottom()], line);
    if response.has_focus() {
        ui.painter().rect_stroke(
            rect.shrink(1.0),
            5,
            Stroke::new(1.5, accent),
            StrokeKind::Inside,
        );
    }
    response
}

pub fn sheet<R>(ui: &mut Ui, body: impl FnOnce(&mut Ui) -> R) -> R {
    Frame::new()
        .inner_margin(16)
        .corner_radius(12)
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
        .inner_margin(egui::Margin::symmetric(10, 5))
        .fill(ui.visuals().window_fill.gamma_multiply(0.80))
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
    egui::Button::new(RichText::new(label).color(NIGHT).strong())
        .fill(AQUA)
        .stroke(Stroke::new(1.0, Color32::from_rgb(79, 159, 169)))
        .min_size(vec2(0.0, 36.0))
}

pub fn power(ui: &mut Ui, label: &str, enabled: bool, active: bool) -> Response {
    let response = ui.add_enabled(
        enabled,
        egui::Button::new(RichText::new(format!("\u{2003}\u{2003} {label}")).strong())
            .corner_radius(22)
            .min_size(vec2(0.0, 44.0)),
    );
    let center = pos2(response.rect.left() + 22.0, response.rect.center().y);
    let color = ui.visuals().hyperlink_color;
    let fill = if active || enabled {
        color
    } else {
        ui.visuals().weak_text_color()
    };
    let glyph = if ui.visuals().dark_mode { NIGHT } else { SNOW };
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
        ui.add(Label::new(RichText::new(detail).weak().size(12.0)).wrap());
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
