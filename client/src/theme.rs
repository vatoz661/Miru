use eframe::egui::{self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, Stroke, Visuals};

pub const BG_MAIN: Color32 = Color32::from_rgb(11, 13, 20);
pub const BG_RAIL: Color32 = Color32::from_rgb(15, 18, 28);
pub const BG_PANEL: Color32 = Color32::from_rgb(20, 24, 36);
pub const BG_CARD: Color32 = Color32::from_rgb(27, 32, 49);
pub const BORDER: Color32 = Color32::from_rgb(42, 49, 74);
pub const ACCENT: Color32 = Color32::from_rgb(116, 92, 248);
pub const ACCENT_SOFT: Color32 = Color32::from_rgb(45, 37, 94);
pub const SUCCESS: Color32 = Color32::from_rgb(46, 213, 140);
pub const WARNING: Color32 = Color32::from_rgb(245, 179, 66);
pub const DANGER: Color32 = Color32::from_rgb(235, 87, 102);
pub const TEXT_MUTED: Color32 = Color32::from_rgb(148, 155, 178);

/// Karanlık sinema teması ve Windows Türkçe (Segoe UI / Arial) font desteğini kurar.
pub fn apply_cinema_theme(ctx: &egui::Context) {
    setup_turkish_fonts(ctx);

    let mut visuals = Visuals::dark();
    visuals.window_fill = BG_MAIN;
    visuals.panel_fill = BG_PANEL;
    visuals.faint_bg_color = BG_CARD;
    visuals.extreme_bg_color = Color32::from_rgb(8, 10, 15);
    visuals.selection.bg_fill = ACCENT_SOFT;
    visuals.selection.stroke = Stroke::new(1.0_f32, ACCENT);
    visuals.widgets.noninteractive.bg_fill = BG_CARD;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, BORDER);
    visuals.widgets.inactive.bg_fill = Color32::from_rgb(33, 39, 59);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(7);
    visuals.widgets.hovered.bg_fill = Color32::from_rgb(47, 55, 84);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(7);
    visuals.widgets.active.bg_fill = ACCENT;
    visuals.widgets.active.corner_radius = CornerRadius::same(7);
    visuals.window_corner_radius = CornerRadius::same(10);

    ctx.set_visuals(visuals);

    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = egui::vec2(8.0, 8.0);
    style.spacing.button_padding = egui::vec2(12.0, 7.0);
    ctx.set_style(style);
}

fn setup_turkish_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();

    let candidates = [
        r"C:\Windows\Fonts\segoeui.ttf",
        r"C:\Windows\Fonts\arial.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
    ];

    for path in candidates {
        if let Ok(bytes) = std::fs::read(path) {
            fonts
                .font_data
                .insert("system_ui".to_owned(), FontData::from_owned(bytes).into());
            if let Some(family) = fonts.families.get_mut(&FontFamily::Proportional) {
                family.insert(0, "system_ui".to_owned());
            }
            if let Some(family) = fonts.families.get_mut(&FontFamily::Monospace) {
                family.push("system_ui".to_owned());
            }
            break;
        }
    }

    ctx.set_fonts(fonts);
}
