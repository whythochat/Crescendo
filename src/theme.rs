//! Visual theme: custom palette + bundled Inter font.
//!
//! Palette (from the user):
//!   background #1D2128 · text #F4F2F2 · components #215E61 · accent #FF9E20

use egui::{
    Color32, Context, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Stroke, Visuals,
};
use std::collections::BTreeMap;
use std::sync::Arc;

pub const BG: Color32 = Color32::from_rgb(0x1D, 0x21, 0x28); // main background
pub const TEXT: Color32 = Color32::from_rgb(0xF4, 0xF2, 0xF2); // primary text
pub const COMPONENT: Color32 = Color32::from_rgb(0x21, 0x5E, 0x61); // teal surfaces/buttons
pub const ACCENT: Color32 = Color32::from_rgb(0xFF, 0x9E, 0x20); // orange highlights

pub const MUTED: Color32 = Color32::from_rgb(0xA6, 0xAE, 0xB6); // secondary text
pub const SURFACE: Color32 = Color32::from_rgb(0x25, 0x2B, 0x34); // panels / row hover base
pub const HOVER: Color32 = Color32::from_rgb(0x2E, 0x35, 0x40); // row hover
const COMPONENT_HOVER: Color32 = Color32::from_rgb(0x2B, 0x77, 0x7B);
const COMPONENT_ACTIVE: Color32 = Color32::from_rgb(0x1A, 0x4A, 0x4D);

pub fn apply(ctx: &Context) {
    install_fonts(ctx);

    let mut visuals = Visuals::dark();
    visuals.override_text_color = Some(TEXT);
    visuals.panel_fill = BG;
    visuals.window_fill = SURFACE;
    visuals.window_stroke = Stroke::new(1.0, Color32::from_rgb(0x33, 0x3A, 0x45));
    visuals.extreme_bg_color = Color32::from_rgb(0x15, 0x18, 0x1D); // text-edit background
    visuals.faint_bg_color = SURFACE;
    visuals.hyperlink_color = ACCENT;
    // Orange selection: used for slider trailing-fill and text selection.
    visuals.selection.bg_fill = ACCENT;
    visuals.selection.stroke = Stroke::new(1.0, BG);

    let r = CornerRadius::same(8);
    let w = &mut visuals.widgets;

    w.noninteractive.bg_fill = SURFACE;
    w.noninteractive.corner_radius = r;
    w.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);

    // Buttons and interactive components use the teal.
    w.inactive.bg_fill = COMPONENT;
    w.inactive.weak_bg_fill = COMPONENT;
    w.inactive.corner_radius = r;
    w.inactive.fg_stroke = Stroke::new(1.0, TEXT);

    w.hovered.bg_fill = COMPONENT_HOVER;
    w.hovered.weak_bg_fill = COMPONENT_HOVER;
    w.hovered.corner_radius = r;
    w.hovered.bg_stroke = Stroke::NONE;
    w.hovered.fg_stroke = Stroke::new(1.0, TEXT);

    w.active.bg_fill = COMPONENT_ACTIVE;
    w.active.weak_bg_fill = COMPONENT_ACTIVE;
    w.active.corner_radius = r;
    w.active.fg_stroke = Stroke::new(1.0, TEXT);

    // Pin to dark and apply our palette to EVERY theme slot, so the colors show
    // regardless of the OS being in Light or Dark mode.
    ctx.set_theme(egui::ThemePreference::Dark);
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

fn install_fonts(ctx: &Context) {
    let mut fonts = FontDefinitions::default();
    let mut data: BTreeMap<String, Arc<FontData>> = fonts.font_data.clone();
    data.insert(
        "Inter".to_owned(),
        Arc::new(FontData::from_static(include_bytes!("../assets/Inter.ttf"))),
    );
    fonts.font_data = data;

    // Make Inter the primary proportional face, keeping egui's emoji fallbacks.
    fonts
        .families
        .entry(FontFamily::Proportional)
        .or_default()
        .insert(0, "Inter".to_owned());

    ctx.set_fonts(fonts);
}
