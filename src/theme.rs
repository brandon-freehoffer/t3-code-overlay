use eframe::egui::{self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Stroke, TextStyle};
use t3_overlay::model::Phase;

pub const BG: Color32 = Color32::from_rgb(0x15, 0x17, 0x1c);
pub const SURFACE: Color32 = Color32::from_rgb(0x20, 0x23, 0x2a);
pub const HOVER: Color32 = Color32::from_rgb(0x2a, 0x2e, 0x37);
pub const LINE: Color32 = Color32::from_rgb(0x33, 0x37, 0x41);
pub const TEXT: Color32 = Color32::from_rgb(0xec, 0xea, 0xe5);
pub const MUTED: Color32 = Color32::from_rgb(0xa3, 0xa6, 0xae);
pub const AMBER: Color32 = Color32::from_rgb(0xf3, 0xb9, 0x4d);
pub const BLUE: Color32 = Color32::from_rgb(0x7c, 0xb0, 0xff);
pub const GREEN: Color32 = Color32::from_rgb(0x74, 0xc6, 0x95);
pub const RED: Color32 = Color32::from_rgb(0xf4, 0x83, 0x7d);

pub fn phase_color(phase: Phase) -> Color32 {
    match phase {
        Phase::NeedsApproval | Phase::NeedsAnswer => AMBER,
        Phase::Failed => RED,
        Phase::Working => BLUE,
        Phase::Finished => GREEN,
        Phase::Idle => MUTED,
    }
}

pub fn install(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    // Match the rest of the desktop where the system font is available.
    if let Some(dir) = std::env::var_os("WINDIR") {
        let dir = std::path::Path::new(&dir).join("Fonts");
        if let Ok(bytes) = std::fs::read(dir.join("segoeui.ttf")) {
            fonts.font_data.insert("system".into(), FontData::from_owned(bytes).into());
            fonts.families.entry(FontFamily::Proportional).or_default().insert(0, "system".into());
        }
        // Symbols the built-in fonts lack, for whatever agents write.
        if let Ok(bytes) = std::fs::read(dir.join("seguisym.ttf")) {
            fonts.font_data.insert("symbols".into(), FontData::from_owned(bytes).into());
            for family in [FontFamily::Proportional, FontFamily::Monospace] {
                fonts.families.entry(family).or_default().push("symbols".into());
            }
        }
    }
    ctx.set_fonts(fonts);
    ctx.set_theme(egui::Theme::Dark);
    ctx.all_styles_mut(|style| {
        style.text_styles = [
            (TextStyle::Heading, FontId::proportional(17.0)),
            (TextStyle::Body, FontId::proportional(14.0)),
            (TextStyle::Button, FontId::proportional(14.0)),
            (TextStyle::Small, FontId::proportional(12.0)),
            (TextStyle::Monospace, FontId::monospace(12.5)),
        ]
        .into();
        style.spacing.item_spacing = egui::vec2(8.0, 6.0);
        style.spacing.button_padding = egui::vec2(12.0, 6.0);
        style.spacing.interact_size.y = 28.0;
        style.url_in_tooltip = true;
        let v = &mut style.visuals;
        v.dark_mode = true;
        v.panel_fill = BG;
        v.window_fill = BG;
        v.extreme_bg_color = Color32::from_rgb(0x0f, 0x11, 0x15);
        v.hyperlink_color = BLUE;
        v.selection.bg_fill = Color32::from_rgb(0x2f, 0x4a, 0x75);
        v.selection.stroke = Stroke::new(1.0, TEXT);
        let radius = CornerRadius::same(6);
        for (w, fill, line, fg) in [
            (&mut v.widgets.noninteractive, BG, LINE, TEXT),
            (&mut v.widgets.inactive, SURFACE, LINE, TEXT),
            (&mut v.widgets.hovered, HOVER, MUTED, TEXT),
            (&mut v.widgets.active, HOVER, TEXT, TEXT),
            (&mut v.widgets.open, HOVER, MUTED, TEXT),
        ] {
            w.bg_fill = fill;
            w.weak_bg_fill = fill;
            w.bg_stroke = Stroke::new(1.0, line);
            w.fg_stroke = Stroke::new(1.0, fg);
            w.corner_radius = radius;
            w.expansion = 0.0;
        }
        // Checkboxes and radios draw with this one and must stand out on a card.
        v.widgets.inactive.bg_fill = Color32::from_rgb(0x45, 0x4a, 0x56);
    });
}

pub fn dot(ui: &mut egui::Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(8.0, 14.0), egui::Sense::hover());
    ui.painter().circle_filled(rect.center(), 4.0, color);
}

pub fn icon() -> egui::IconData {
    const N: u32 = 32;
    let mut rgba = Vec::with_capacity((N * N * 4) as usize);
    for y in 0..N {
        for x in 0..N {
            let edge = x < 2 || y < 2 || x >= N - 2 || y >= N - 2;
            // Three status rows on a dark tile.
            let row = (6..26).contains(&x) && [8..12, 14..18, 20..24].iter().any(|r| r.contains(&y));
            let color = match (edge, row, y) {
                (true, ..) => LINE,
                (_, true, 8..=11) => AMBER,
                (_, true, 14..=17) => BLUE,
                (_, true, _) => GREEN,
                _ => BG,
            };
            rgba.extend(color.to_array());
        }
    }
    egui::IconData { rgba, width: N, height: N }
}
