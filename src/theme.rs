//! Farbschemata für die Oberfläche. Grundlage ist die Rivet-Palette
//! (Rost #B7410E, Glut #F97316, Creme #FFF4E8, Kohle #1C1917, Stein #57534E).

use eframe::egui::{self, Color32, CornerRadius, Margin, Shadow, Stroke, Vec2};

#[derive(Clone, Copy)]
pub struct Theme {
    pub name: &'static str,
    pub dark: bool,
    /// Hintergrund Lesebereich
    pub bg: Color32,
    /// Seitenleiste, Kopf- und Statusleiste
    pub side: Color32,
    /// Nachrichtenliste, Eingabefelder, Karten
    pub surface: Color32,
    pub border: Color32,
    pub text: Color32,
    pub weak: Color32,
    pub accent: Color32,
    pub on_accent: Color32,
    pub danger: Color32,
    pub ok: Color32,
}

const fn hex(c: u32) -> Color32 {
    Color32::from_rgb((c >> 16) as u8, (c >> 8) as u8, c as u8)
}

pub const THEMES: &[Theme] = &[
    Theme {
        name: "Rivet",
        dark: true,
        bg: hex(0x1C1917),
        side: hex(0x161311),
        surface: hex(0x221E1C),
        border: hex(0x34302D),
        text: hex(0xEDE8E3),
        weak: hex(0xA8A29E),
        accent: hex(0xF97316),
        on_accent: hex(0x1C1917),
        danger: hex(0xF87171),
        ok: hex(0x4ADE80),
    },
    Theme {
        name: "Papier",
        dark: false,
        bg: hex(0xFFFDF9),
        side: hex(0xF4EEE6),
        surface: hex(0xFAF6F0),
        border: hex(0xE5DCD0),
        text: hex(0x1C1917),
        weak: hex(0x78716C),
        accent: hex(0xB7410E),
        on_accent: hex(0xFFF4E8),
        danger: hex(0xB91C1C),
        ok: hex(0x15803D),
    },
    Theme {
        name: "Patina",
        dark: true,
        bg: hex(0x15211F),
        side: hex(0x101917),
        surface: hex(0x1A2826),
        border: hex(0x2A3B38),
        text: hex(0xE3EEEA),
        weak: hex(0x8FA9A1),
        accent: hex(0x5CC2A6),
        on_accent: hex(0x0E1715),
        danger: hex(0xF28B82),
        ok: hex(0x7DD3A8),
    },
    Theme {
        name: "Graphit",
        dark: true,
        bg: hex(0x202124),
        side: hex(0x1A1B1E),
        surface: hex(0x26272B),
        border: hex(0x37383D),
        text: hex(0xE6E6E9),
        weak: hex(0x9EA0A6),
        accent: hex(0xF97316),
        on_accent: hex(0x1A1B1E),
        danger: hex(0xF87171),
        ok: hex(0x4ADE80),
    },
    Theme {
        name: "Nord",
        dark: true,
        bg: hex(0x2E3440),
        side: hex(0x272C36),
        surface: hex(0x343B48),
        border: hex(0x434C5E),
        text: hex(0xECEFF4),
        weak: hex(0xA3ADBF),
        accent: hex(0x88C0D0),
        on_accent: hex(0x2E3440),
        danger: hex(0xBF616A),
        ok: hex(0xA3BE8C),
    },
    Theme {
        name: "Mitternacht",
        dark: true,
        bg: hex(0x0F1420),
        side: hex(0x0B0F19),
        surface: hex(0x141A28),
        border: hex(0x222B3D),
        text: hex(0xE2E8F0),
        weak: hex(0x94A3B8),
        accent: hex(0x818CF8),
        on_accent: hex(0x0B0F19),
        danger: hex(0xF87171),
        ok: hex(0x4ADE80),
    },
    Theme {
        name: "Hell",
        dark: false,
        bg: hex(0xFFFFFF),
        side: hex(0xF4F4F5),
        surface: hex(0xFAFAFA),
        border: hex(0xE4E4E7),
        text: hex(0x18181B),
        weak: hex(0x71717A),
        accent: hex(0xB7410E),
        on_accent: hex(0xFFFFFF),
        danger: hex(0xB91C1C),
        ok: hex(0x15803D),
    },
];

pub fn by_name(name: &str) -> Theme {
    *THEMES.iter().find(|t| t.name == name).unwrap_or(&THEMES[0])
}

impl Theme {
    /// Akzent mit Transparenz (für Auswahl-Hintergründe)
    pub fn accent_a(&self, a: u8) -> Color32 {
        Color32::from_rgba_unmultiplied(self.accent.r(), self.accent.g(), self.accent.b(), a)
    }
    pub fn text_a(&self, a: u8) -> Color32 {
        Color32::from_rgba_unmultiplied(self.text.r(), self.text.g(), self.text.b(), a)
    }
}

pub fn apply(ctx: &egui::Context, t: &Theme) {
    let mut v = if t.dark { egui::Visuals::dark() } else { egui::Visuals::light() };
    v.panel_fill = t.bg;
    v.window_fill = t.bg;
    v.window_stroke = Stroke::new(1.0, t.border);
    v.window_corner_radius = CornerRadius::same(12);
    v.menu_corner_radius = CornerRadius::same(10);
    v.window_shadow = Shadow { offset: [0, 8], blur: 28, spread: 0, color: Color32::from_black_alpha(if t.dark { 110 } else { 40 }) };
    v.popup_shadow = Shadow { offset: [0, 4], blur: 14, spread: 0, color: Color32::from_black_alpha(if t.dark { 90 } else { 30 }) };
    v.extreme_bg_color = t.surface;
    v.text_edit_bg_color = Some(t.surface);
    v.faint_bg_color = t.surface;
    v.override_text_color = Some(t.text);
    v.weak_text_color = Some(t.weak);
    v.hyperlink_color = t.accent;
    v.selection.bg_fill = t.accent_a(if t.dark { 90 } else { 60 });
    v.selection.stroke = Stroke::new(1.0, t.accent);
    v.error_fg_color = t.danger;
    v.warn_fg_color = t.accent;
    v.window_highlight_topmost = false;

    let r = CornerRadius::same(7);
    let w = &mut v.widgets;
    w.noninteractive.bg_fill = t.bg;
    w.noninteractive.weak_bg_fill = t.surface;
    w.noninteractive.bg_stroke = Stroke::new(1.0, t.border);
    w.noninteractive.fg_stroke = Stroke::new(1.0, t.text);
    w.noninteractive.corner_radius = r;

    w.inactive.bg_fill = t.surface;
    w.inactive.weak_bg_fill = t.surface;
    w.inactive.bg_stroke = Stroke::new(1.0, t.border);
    w.inactive.fg_stroke = Stroke::new(1.0, t.text);
    w.inactive.corner_radius = r;

    w.hovered.bg_fill = t.text_a(18);
    w.hovered.weak_bg_fill = t.text_a(18);
    w.hovered.bg_stroke = Stroke::new(1.0, t.accent_a(160));
    w.hovered.fg_stroke = Stroke::new(1.5, t.text);
    w.hovered.corner_radius = r;
    w.hovered.expansion = 0.0;

    w.active.bg_fill = t.accent_a(70);
    w.active.weak_bg_fill = t.accent_a(70);
    w.active.bg_stroke = Stroke::new(1.0, t.accent);
    w.active.fg_stroke = Stroke::new(1.5, t.text);
    w.active.corner_radius = r;
    w.active.expansion = 0.0;

    w.open.bg_fill = t.surface;
    w.open.weak_bg_fill = t.surface;
    w.open.bg_stroke = Stroke::new(1.0, t.border);
    w.open.fg_stroke = Stroke::new(1.0, t.text);
    w.open.corner_radius = r;

    ctx.set_theme(if t.dark { egui::Theme::Dark } else { egui::Theme::Light });
    ctx.all_styles_mut(|s| {
        s.visuals = v.clone();
        s.spacing.item_spacing = Vec2::new(8.0, 6.0);
        s.spacing.button_padding = Vec2::new(10.0, 5.0);
        s.spacing.interact_size.y = 28.0;
        s.spacing.window_margin = Margin::same(16);
        s.spacing.menu_margin = Margin::same(6);
        s.spacing.scroll.bar_width = 8.0;
        s.spacing.scroll.floating = true;
        // flottere Übergänge (egui-Standard: 1/12 s)
        s.animation_time = 0.05;
        s.text_styles.insert(egui::TextStyle::Body, egui::FontId::proportional(14.5));
        s.text_styles.insert(egui::TextStyle::Button, egui::FontId::proportional(14.0));
        s.text_styles.insert(egui::TextStyle::Small, egui::FontId::proportional(12.0));
        s.text_styles.insert(egui::TextStyle::Heading, egui::FontId::proportional(21.0));
    });
}
