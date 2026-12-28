use eframe::egui::{self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Stroke, TextStyle};
use std::cell::Cell;
use t3_overlay::{model::Phase, settings::Colors};

/// Every color on screen, worked out from the six in `Colors`.
#[derive(Clone, Copy, PartialEq)]
pub struct Palette {
    pub bg: Color32,
    pub surface: Color32,
    pub hover: Color32,
    pub line: Color32,
    pub text: Color32,
    pub muted: Color32,
    pub attention: Color32,
    pub on_attention: Color32,
    pub working: Color32,
    pub finished: Color32,
    pub failed: Color32,
    /// A custom color was too close to the background to read, so it was moved.
    pub adjusted: bool,
}

thread_local! {
    static CURRENT: Cell<Palette> = Cell::new(Palette::new(&Colors::DARK));
}

/// The palette in use. All windows are drawn on one thread.
pub fn colors() -> Palette {
    CURRENT.get()
}

fn mix(from: Color32, to: Color32, amount: f32) -> Color32 {
    let channel = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * amount).round() as u8;
    Color32::from_rgb(channel(from.r(), to.r()), channel(from.g(), to.g()), channel(from.b(), to.b()))
}

/// WCAG contrast ratio, from 1 to 21.
fn contrast(a: Color32, b: Color32) -> f32 {
    let light = |c: Color32| {
        let c = egui::Rgba::from(c);
        0.2126 * c.r() + 0.7152 * c.g() + 0.0722 * c.b() + 0.05
    };
    let (a, b) = (light(a), light(b));
    a.max(b) / a.min(b)
}

fn more_readable(on: Color32, a: Color32, b: Color32) -> Color32 {
    if contrast(a, on) >= contrast(b, on) { a } else { b }
}

/// `color`, made lighter or darker only as far as it takes to be readable on `on`.
fn readable(color: Color32, on: Color32, ratio: f32) -> Color32 {
    let end = more_readable(on, Color32::WHITE, Color32::BLACK);
    // Going lighter, full brightness comes before white, which would wash the color out.
    let strongest = color.r().max(color.g()).max(color.b()).max(1) as f32;
    let full = |c: u8| (c as f32 * 255.0 / strongest).round() as u8;
    let bright = if end == Color32::WHITE {
        Color32::from_rgb(full(color.r()), full(color.g()), full(color.b()))
    } else {
        color
    };
    let steps = |from, to| (0..10).map(move |i| mix(from, to, i as f32 / 10.0));
    steps(color, bright).chain(steps(bright, end)).find(|c| contrast(*c, on) >= ratio).unwrap_or(end)
}

impl Palette {
    pub fn new(colors: &Colors) -> Self {
        let rgb = |[r, g, b]: [u8; 3]| Color32::from_rgb(r, g, b);
        let bg = rgb(colors.background);
        // Settings has to stay usable whatever is picked, or there is no way back.
        let text = readable(rgb(colors.text), bg, 4.5);
        let surface = mix(bg, text, 0.055);
        let status = |c| readable(rgb(c), surface, 3.0);
        let mut palette = Self {
            bg,
            surface,
            hover: mix(bg, text, 0.1),
            line: mix(bg, text, 0.15),
            text,
            muted: mix(bg, text, 0.68),
            attention: status(colors.attention),
            on_attention: text,
            working: status(colors.working),
            finished: status(colors.finished),
            failed: status(colors.failed),
            adjusted: false,
        };
        palette.on_attention = more_readable(palette.attention, bg, text);
        palette.adjusted = [
            (text, colors.text),
            (palette.attention, colors.attention),
            (palette.working, colors.working),
            (palette.finished, colors.finished),
            (palette.failed, colors.failed),
        ]
        .iter()
        .any(|(used, picked)| *used != rgb(*picked));
        palette
    }
}

pub fn phase_color(phase: Phase) -> Color32 {
    let c = colors();
    match phase {
        Phase::NeedsApproval | Phase::NeedsAnswer => c.attention,
        Phase::Failed => c.failed,
        Phase::Working => c.working,
        Phase::Finished => c.finished,
        Phase::Idle => c.muted,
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
    });
    restyle(ctx, colors());
}

/// Switches every window to `colors`.
pub fn apply(ctx: &egui::Context, wanted: &Colors) {
    let palette = Palette::new(wanted);
    if palette != colors() {
        CURRENT.set(palette);
        restyle(ctx, palette);
    }
}

fn restyle(ctx: &egui::Context, c: Palette) {
    let dark = contrast(c.bg, Color32::WHITE) > contrast(c.bg, Color32::BLACK);
    let mut v = if dark { egui::Visuals::dark() } else { egui::Visuals::light() };
    // Text boxes are set into the page: darker on dark themes, lighter on light ones.
    let field = if dark { mix(c.bg, Color32::BLACK, 0.3) } else { mix(c.bg, Color32::WHITE, 0.7) };
    v.panel_fill = c.bg;
    v.window_fill = c.bg;
    v.window_stroke = Stroke::new(1.0, c.line);
    v.extreme_bg_color = field;
    v.faint_bg_color = c.surface;
    v.hyperlink_color = c.working;
    v.warn_fg_color = c.attention;
    v.error_fg_color = c.failed;
    v.selection.bg_fill = mix(c.bg, c.working, 0.35);
    v.selection.stroke = Stroke::new(1.0, c.text);
    for (w, fill, line) in [
        (&mut v.widgets.noninteractive, c.bg, c.line),
        (&mut v.widgets.inactive, c.surface, c.line),
        (&mut v.widgets.hovered, c.hover, c.muted),
        (&mut v.widgets.active, c.hover, c.text),
        (&mut v.widgets.open, c.hover, c.muted),
    ] {
        w.bg_fill = fill;
        w.weak_bg_fill = fill;
        w.bg_stroke = Stroke::new(1.0, line);
        w.fg_stroke = Stroke::new(1.0, c.text);
        w.corner_radius = CornerRadius::same(6);
        w.expansion = 0.0;
    }
    // Checkboxes and radios draw with this one and must stand out on a card.
    v.widgets.inactive.bg_fill = mix(c.bg, c.text, 0.23);
    ctx.all_styles_mut(|style| style.visuals = v.clone());
}

pub fn dot(ui: &mut egui::Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(8.0, 14.0), egui::Sense::hover());
    ui.painter().circle_filled(rect.center(), 4.0, color);
}

pub fn icon() -> egui::IconData {
    const N: u32 = 32;
    let c = Palette::new(&Colors::DARK);
    let mut rgba = Vec::with_capacity((N * N * 4) as usize);
    for y in 0..N {
        for x in 0..N {
            let edge = x < 2 || y < 2 || x >= N - 2 || y >= N - 2;
            // Three status rows on a dark tile.
            let row = (6..26).contains(&x) && [8..12, 14..18, 20..24].iter().any(|r| r.contains(&y));
            let color = match (edge, row, y) {
                (true, ..) => c.line,
                (_, true, 8..=11) => c.attention,
                (_, true, 14..=17) => c.working,
                (_, true, _) => c.finished,
                _ => c.bg,
            };
            rgba.extend(color.to_array());
        }
    }
    egui::IconData { rgba, width: N, height: N }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn built_in_themes_are_readable_as_they_are() {
        for colors in [Colors::DARK, Colors::LIGHT] {
            let p = Palette::new(&colors);
            assert!(!p.adjusted);
            for c in [p.text, p.muted, p.attention, p.working, p.finished, p.failed] {
                assert!(contrast(c, p.bg) >= 4.5 && contrast(c, p.surface) >= 4.5, "{c:?} on {:?}", p.bg);
            }
            assert!(contrast(p.on_attention, p.attention) >= 4.5);
        }
    }

    #[test]
    fn no_custom_colors_can_hide_the_text() {
        for shade in 0..=255 {
            let c = [shade; 3];
            let same = Colors { background: c, text: c, attention: c, working: c, finished: c, failed: c };
            let p = Palette::new(&same);
            assert!(p.adjusted);
            assert!(contrast(p.text, p.bg) >= 4.5);
            for status in [p.attention, p.working, p.finished, p.failed] {
                assert!(contrast(status, p.surface) >= 3.0, "{shade}");
            }
            assert!(contrast(p.on_attention, p.attention) >= 3.0, "{shade}");
        }
    }
}
