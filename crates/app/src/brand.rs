use std::borrow::Cow;

use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::{px, rgb, App, Hsla, Window};

pub const BG: u32 = 0x0d1318;
pub const PANEL: u32 = 0x131b23;
pub const PANEL_SELECTED: u32 = 0x19232e;
pub const PANEL_HOVER: u32 = 0x1f2c39;
pub const BORDER: u32 = 0x22303d;
pub const BORDER_STRONG: u32 = 0x314456;
pub const TEXT: u32 = 0xf8fafc;
pub const MUTED: u32 = 0x94a3b8;
pub const GRAY: u32 = 0x64748b;
pub const ACCENT: u32 = 0x00e19c;
pub const ACCENT_HOVER: u32 = 0x00c98b;
pub const ACCENT_TINT: u32 = 0x00e19c1f;
pub const AMBER: u32 = 0xf59e0b;
pub const RED: u32 = 0xef4444;
pub const INFO: u32 = 0x38bdf8;

pub const TERMINAL_TEXT: u32 = 0xe2e8f0;
pub const ERROR_TEXT: u32 = 0xfca5a5;
pub const WARNING_TEXT: u32 = 0xfbbf24;
pub const ERROR_SURFACE: u32 = 0x2a181f;
pub const ERROR_BORDER: u32 = 0x55262d;
pub const WARNING_SURFACE: u32 = 0x262015;
pub const WARNING_BORDER: u32 = 0x503819;
pub const DESTRUCTIVE_FILL: u32 = 0x7f1d1d;

const UI_FONT: &str = "Inter";
pub const MONO_FONT: &str = "JetBrains Mono";
const FONTS: &[&[u8]] = &[
    include_bytes!("../../../assets/fonts/Inter-Regular.ttf"),
    include_bytes!("../../../assets/fonts/Inter-Medium.ttf"),
    include_bytes!("../../../assets/fonts/Inter-SemiBold.ttf"),
    include_bytes!("../../../assets/fonts/Inter-Bold.ttf"),
    include_bytes!("../../../assets/fonts/JetBrainsMono-Regular.ttf"),
];

pub fn load_fonts(cx: &App) {
    let fonts = FONTS.iter().copied().map(Cow::Borrowed).collect();
    if let Err(error) = cx.text_system().add_fonts(fonts) {
        log::warn!("Font di SSH Dash non disponibili: {error}");
    }
}

pub fn apply(window: &mut Window, cx: &mut App) {
    Theme::change(ThemeMode::Dark, Some(window), cx);
    Theme::update(cx, |theme| {
        theme.font_family = UI_FONT.into();
        theme.mono_font_family = MONO_FONT.into();
        theme.radius = px(6.0);
        theme.radius_lg = px(10.0);
        let color = |hex| Hsla::from(rgb(hex));
        let c = &mut theme.colors;
        c.background = color(BG);
        c.foreground = color(TEXT);
        c.muted = color(PANEL_SELECTED);
        c.muted_foreground = color(MUTED);
        c.border = color(BORDER);
        c.input = color(BORDER_STRONG);
        c.ring = color(ACCENT);
        c.caret = color(ACCENT);
        c.selection = color(ACCENT).alpha(0.24);
        c.primary = color(ACCENT);
        c.primary_hover = color(ACCENT_HOVER);
        c.primary_active = color(ACCENT_HOVER);
        c.primary_foreground = color(BG);
        c.secondary = color(PANEL_SELECTED);
        c.secondary_hover = color(PANEL_HOVER);
        c.secondary_foreground = color(TEXT);
        c.accent = color(ACCENT).alpha(0.12);
        c.accent_foreground = color(ACCENT);
        c.success = color(ACCENT);
        c.warning = color(AMBER);
        c.danger = color(RED);
        c.info = color(INFO);
        c.link = color(INFO);
        c.popover = color(PANEL_SELECTED);
        c.popover_foreground = color(TEXT);
        c.list = color(PANEL);
        c.list_hover = color(PANEL_HOVER);
        c.list_active = color(PANEL_SELECTED);
        c.list_active_border = color(ACCENT);
        c.scrollbar = color(BG);
        c.scrollbar_thumb = color(BORDER_STRONG);
        c.scrollbar_thumb_hover = color(GRAY);
        c.title_bar = color(PANEL);
        c.title_bar_border = color(BORDER);
        c.chart_1 = color(INFO);
        c.chart_grid = color(BORDER);
        c.progress_bar = color(INFO);
    });
}
