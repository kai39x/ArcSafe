use crate::settings::Theme;
use eframe::egui::{self, Color32};
use std::path::PathBuf;

const ACCENT: Color32 = Color32::from_rgb(160, 247, 190);
const BORDER: Color32 = Color32::from_rgb(42, 60, 49);

pub fn disclosure(
    ui: &mut egui::Ui,
    lang: crate::locale::Language,
    key: &str,
    label: impl AsRef<str>,
    default_open: bool,
    body: impl FnOnce(&mut egui::Ui),
) {
    let id = ui.make_persistent_id(key);
    let mut state = egui::collapsing_header::CollapsingState::load_with_default_open(
        ui.ctx(),
        id,
        default_open,
    );
    let title = label.as_ref();
    let mark = if state.is_open() { "−" } else { "+" };
    let text = if lang.arabic() {
        format!("{title}   {mark}")
    } else {
        format!("{mark}   {title}")
    };
    if ui.add(egui::Button::new(text).frame(false)).clicked() {
        state.toggle(ui);
    }
    state.show_body_unindented(ui, body);
}

pub fn icon() -> egui::IconData {
    eframe::icon_data::from_png_bytes(include_bytes!("../assets/arc-obsidian.png"))
        .expect("embedded ArcSafe icon is a valid PNG")
}

pub fn apply_theme(ctx: &egui::Context, theme: Theme) {
    if theme == Theme::Light {
        let mut visuals = egui::Visuals::light();
        visuals.panel_fill = Color32::from_rgb(239, 245, 241);
        visuals.window_fill = Color32::from_rgb(252, 254, 253);
        visuals.extreme_bg_color = Color32::from_rgb(231, 240, 235);
        visuals.hyperlink_color = Color32::from_rgb(20, 102, 60);
        visuals.selection.bg_fill = Color32::from_rgb(205, 236, 218);
        visuals.selection.stroke.color = visuals.hyperlink_color;
        visuals.widgets.inactive.bg_stroke =
            egui::Stroke::new(1.0_f32, Color32::from_rgb(192, 211, 199));
        ctx.set_visuals(visuals);
        return;
    }
    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = Color32::BLACK;
    visuals.window_fill = Color32::from_rgb(15, 20, 17);
    visuals.extreme_bg_color = Color32::from_rgb(8, 13, 10);
    visuals.selection.bg_fill = Color32::from_rgb(40, 91, 60);
    visuals.hyperlink_color = ACCENT;
    visuals.widgets.inactive.weak_bg_fill = Color32::from_rgb(21, 32, 25);
    visuals.widgets.inactive.bg_stroke = egui::Stroke::new(1.0_f32, BORDER);
    visuals.widgets.inactive.fg_stroke.color = Color32::from_rgb(222, 231, 225);
    visuals.widgets.noninteractive.fg_stroke.color = Color32::from_rgb(231, 238, 233);
    visuals.widgets.noninteractive.bg_stroke.color = BORDER;
    visuals.weak_text_color = Some(Color32::from_gray(180));
    visuals.warn_fg_color = Color32::from_rgb(243, 193, 107);
    visuals.error_fg_color = Color32::from_rgb(255, 133, 133);
    visuals.faint_bg_color = visuals.extreme_bg_color;
    for widget in [
        &mut visuals.widgets.inactive,
        &mut visuals.widgets.hovered,
        &mut visuals.widgets.active,
    ] {
        widget.corner_radius = 8.into();
    }
    visuals.widgets.hovered.weak_bg_fill = Color32::from_rgb(30, 51, 38);
    visuals.widgets.active.weak_bg_fill = Color32::from_rgb(36, 66, 48);
    ctx.set_visuals(visuals);
}

pub fn setup(ctx: &egui::Context, theme: Theme) -> egui::TextureHandle {
    apply_theme(ctx, theme);
    ctx.style_mut(|style| {
        style.spacing.item_spacing = egui::vec2(10.0, 10.0);
        style.spacing.button_padding = egui::vec2(13.0, 8.0);
        style.spacing.interact_size.y = 32.0;
        style
            .text_styles
            .get_mut(&egui::TextStyle::Body)
            .unwrap()
            .size = 15.0;
        style
            .text_styles
            .get_mut(&egui::TextStyle::Button)
            .unwrap()
            .size = 14.0;
    });
    install_font(ctx);
    let icon = icon();
    let image = egui::ColorImage::from_rgba_unmultiplied(
        [icon.width as usize, icon.height as usize],
        &icon.rgba,
    );
    ctx.load_texture("ArcSafe bundle", image, egui::TextureOptions::LINEAR)
}

fn install_font(ctx: &egui::Context) {
    let mut candidates = Vec::new();
    if let Some(windows) = std::env::var_os("WINDIR") {
        candidates.push(PathBuf::from(windows).join("Fonts").join("segoeui.ttf"));
    }
    candidates.extend([
        PathBuf::from("/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf"),
        PathBuf::from("/System/Library/Fonts/Supplemental/Arial.ttf"),
    ]);
    if let Some(font) = candidates.iter().find_map(|path| std::fs::read(path).ok()) {
        let mut fonts = egui::FontDefinitions::default();
        let family = "desktop".to_owned();
        fonts
            .font_data
            .insert(family.clone(), egui::FontData::from_owned(font).into());
        fonts
            .families
            .entry(egui::FontFamily::Proportional)
            .or_default()
            .insert(0, family.clone());
        fonts
            .families
            .entry(egui::FontFamily::Monospace)
            .or_default()
            .push(family);
        if let Some(windows) = std::env::var_os("WINDIR")
            && let Ok(symbols) = std::fs::read(PathBuf::from(windows).join("Fonts/segmdl2.ttf"))
        {
            fonts
                .font_data
                .insert("symbols".into(), egui::FontData::from_owned(symbols).into());
            fonts.families.insert(
                egui::FontFamily::Name("symbols".into()),
                vec!["symbols".into()],
            );
        }
        ctx.set_fonts(fonts);
    }
}

pub fn panel(ui: &egui::Ui) -> egui::Frame {
    let (fill, border) = if ui.visuals().dark_mode {
        (Color32::from_rgb(15, 21, 17), BORDER)
    } else {
        (ui.visuals().window_fill, Color32::from_rgb(192, 211, 199))
    };
    egui::Frame::new()
        .fill(fill)
        .stroke(egui::Stroke::new(1.0_f32, border))
        .inner_margin(17)
        .corner_radius(12)
}

pub fn banner(ui: &egui::Ui) -> egui::Frame {
    let fill = if ui.visuals().dark_mode {
        Color32::from_rgb(16, 37, 26)
    } else {
        Color32::from_rgb(218, 239, 225)
    };
    panel(ui).fill(fill)
}

pub fn primary(label: impl Into<egui::WidgetText>) -> egui::Button<'static> {
    let label: egui::WidgetText = label.into();
    let rich = egui::RichText::new(label.text())
        .color(Color32::from_rgb(11, 37, 22))
        .strong();
    egui::Button::new(rich)
        .fill(ACCENT)
        .min_size(egui::vec2(0.0, 40.0))
}

pub fn permanent(label: impl Into<egui::WidgetText>) -> egui::Button<'static> {
    let label: egui::WidgetText = label.into();
    egui::Button::new(
        egui::RichText::new(label.text())
            .color(Color32::from_rgb(49, 13, 17))
            .strong(),
    )
    .fill(Color32::from_rgb(255, 133, 133))
    .min_size(egui::vec2(0.0, 40.0))
}
