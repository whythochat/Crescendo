//! Runtime theme: a user-editable palette (light + dark) applied to egui's
//! visuals, plus derived shades exposed to the custom-drawn widgets.

use crate::library::{Palette, ThemeConfig, ThemeMode};
use egui::{
    Color32, Context, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Stroke, Theme,
    Visuals,
};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::Arc;

/// The active, derived color set. Read by the custom painters via the accessor
/// functions below.
#[derive(Clone, Copy)]
struct Colors {
    bg: Color32,
    text: Color32,
    muted: Color32,
    surface: Color32,
    hover: Color32,
    component: Color32,
    accent: Color32,
    field: Color32,
    cover: Color32,
}

impl Default for Colors {
    fn default() -> Self {
        derive(&Palette::dark_default())
    }
}

thread_local! {
    static ACTIVE: RefCell<Colors> = RefCell::new(Colors::default());
}

pub fn text() -> Color32 {
    ACTIVE.with(|c| c.borrow().text)
}
pub fn muted() -> Color32 {
    ACTIVE.with(|c| c.borrow().muted)
}
pub fn surface() -> Color32 {
    ACTIVE.with(|c| c.borrow().surface)
}
pub fn hover() -> Color32 {
    ACTIVE.with(|c| c.borrow().hover)
}
pub fn component() -> Color32 {
    ACTIVE.with(|c| c.borrow().component)
}
pub fn accent() -> Color32 {
    ACTIVE.with(|c| c.borrow().accent)
}
pub fn field() -> Color32 {
    ACTIVE.with(|c| c.borrow().field)
}
pub fn cover() -> Color32 {
    ACTIVE.with(|c| c.borrow().cover)
}

fn rgb(c: [u8; 3]) -> Color32 {
    Color32::from_rgb(c[0], c[1], c[2])
}

fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let l = |x: u8, y: u8| (x as f32 * (1.0 - t) + y as f32 * t).round() as u8;
    Color32::from_rgb(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()))
}

fn luminance(c: Color32) -> f32 {
    (0.299 * c.r() as f32 + 0.587 * c.g() as f32 + 0.114 * c.b() as f32) / 255.0
}

fn is_dark(c: Color32) -> bool {
    luminance(c) < 0.5
}

fn derive(p: &Palette) -> Colors {
    let bg = rgb(p.bg);
    let text = rgb(p.text);
    let component = rgb(p.component);
    let accent = rgb(p.accent);
    Colors {
        bg,
        text,
        muted: mix(text, bg, 0.42),
        surface: mix(bg, text, 0.06),
        hover: mix(bg, text, 0.13),
        cover: mix(bg, text, 0.16),
        field: mix(bg, text, 0.08),
        component,
        accent,
    }
}

/// Resolve whether dark mode should be used for the given config and system.
pub fn effective_dark(cfg: &ThemeConfig, system_dark: bool) -> bool {
    match cfg.mode {
        ThemeMode::Dark => true,
        ThemeMode::Light => false,
        ThemeMode::Auto => system_dark,
    }
}

/// Install the bundled Roboto Serif font as the proportional face. Call once.
pub fn install_fonts(ctx: &Context) {
    let mut fonts = FontDefinitions::default();
    let mut data: BTreeMap<String, Arc<FontData>> = fonts.font_data.clone();
    data.insert(
        "RobotoSerif".to_owned(),
        Arc::new(FontData::from_static(include_bytes!(
            "../assets/RobotoSerif.ttf"
        ))),
    );
    fonts.font_data = data;
    fonts
        .families
        .entry(FontFamily::Proportional)
        .or_default()
        .insert(0, "RobotoSerif".to_owned());
    ctx.set_fonts(fonts);
}

/// Apply the palette (chosen by mode + system appearance) to egui.
pub fn apply(ctx: &Context, cfg: &ThemeConfig, system_dark: bool) {
    let dark = effective_dark(cfg, system_dark);
    let p = if dark { cfg.dark } else { cfg.light };
    let colors = derive(&p);
    ACTIVE.with(|c| *c.borrow_mut() = colors);

    let mut visuals = if dark { Visuals::dark() } else { Visuals::light() };
    visuals.override_text_color = Some(colors.text);
    visuals.panel_fill = colors.bg;
    visuals.window_fill = colors.surface;
    visuals.window_stroke = Stroke::new(1.0, mix(colors.bg, colors.text, 0.22));
    visuals.extreme_bg_color = colors.field;
    visuals.faint_bg_color = colors.surface;
    visuals.hyperlink_color = colors.accent;
    visuals.selection.bg_fill = colors.accent;
    visuals.selection.stroke = Stroke::new(1.0, colors.bg);

    // Buttons use the component color; their text must contrast with it.
    let on_component = if is_dark(colors.component) {
        Color32::from_rgb(0xF4, 0xF2, 0xF2)
    } else {
        Color32::from_rgb(0x15, 0x18, 0x1D)
    };
    let component_hover = mix(colors.component, colors.text, 0.18);
    let component_active = mix(colors.component, colors.bg, 0.25);

    let r = CornerRadius::same(8);
    let w = &mut visuals.widgets;
    w.noninteractive.bg_fill = colors.surface;
    w.noninteractive.corner_radius = r;
    w.noninteractive.fg_stroke = Stroke::new(1.0, colors.text);
    w.inactive.bg_fill = colors.component;
    w.inactive.weak_bg_fill = colors.component;
    w.inactive.corner_radius = r;
    w.inactive.fg_stroke = Stroke::new(1.0, on_component);
    w.hovered.bg_fill = component_hover;
    w.hovered.weak_bg_fill = component_hover;
    w.hovered.corner_radius = r;
    w.hovered.bg_stroke = Stroke::NONE;
    w.hovered.fg_stroke = Stroke::new(1.0, on_component);
    w.active.bg_fill = component_active;
    w.active.weak_bg_fill = component_active;
    w.active.corner_radius = r;
    w.active.fg_stroke = Stroke::new(1.0, on_component);

    ctx.set_theme(if dark {
        Theme::Dark
    } else {
        Theme::Light
    });
    ctx.all_styles_mut(move |style| {
        style.visuals = visuals.clone();
        use egui::TextStyle::*;
        style.text_styles.insert(Heading, FontId::proportional(18.0));
        style.text_styles.insert(Body, FontId::proportional(14.0));
        style.text_styles.insert(Button, FontId::proportional(14.0));
        style.text_styles.insert(Small, FontId::proportional(12.0));
        style.spacing.item_spacing = egui::vec2(8.0, 8.0);
        style.spacing.button_padding = egui::vec2(10.0, 6.0);
    });
}
