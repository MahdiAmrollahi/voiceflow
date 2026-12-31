use crate::config::AppTheme;
use gpui::{Hsla, rgb};

/// Design tokens for VoiceFlow's clean, modern native UI.
#[derive(Clone, Copy)]
pub struct Theme {
    pub bg_app: Hsla,
    pub bg_sidebar: Hsla,
    pub bg_surface: Hsla,
    pub bg_surface_hover: Hsla,
    pub bg_surface_elevated: Hsla,
    pub bg_input: Hsla,
    pub border: Hsla,
    pub border_strong: Hsla,
    pub text_primary: Hsla,
    pub text_secondary: Hsla,
    pub text_muted: Hsla,
    pub accent: Hsla,
    pub accent_hover: Hsla,
    pub accent_soft: Hsla,
    pub accent_text: Hsla,
    pub danger: Hsla,
    pub danger_hover: Hsla,
    pub danger_soft: Hsla,
    pub warning: Hsla,
    pub warning_soft: Hsla,
    pub success: Hsla,
    pub is_dark: bool,
}

impl Theme {
    pub fn for_mode(mode: AppTheme) -> Self {
        match mode {
            AppTheme::Dark => Self::dark(),
            AppTheme::Light => Self::light(),
        }
    }

    pub fn dark() -> Self {
        Self {
            bg_app: rgb(0x0E1116).into(),
            bg_sidebar: rgb(0x12161D).into(),
            bg_surface: rgb(0x161B23).into(),
            bg_surface_hover: rgb(0x1D232E).into(),
            bg_surface_elevated: rgb(0x1B212B).into(),
            bg_input: rgb(0x10141B).into(),
            border: rgb(0x252C38).into(),
            border_strong: rgb(0x333D4D).into(),
            text_primary: rgb(0xF1F5F9).into(),
            text_secondary: rgb(0x94A3B8).into(),
            text_muted: rgb(0x64748B).into(),
            accent: rgb(0x14B8A6).into(),
            accent_hover: rgb(0x2DD4BF).into(),
            accent_soft: Hsla {
                h: 173.0 / 360.0,
                s: 0.80,
                l: 0.40,
                a: 0.16,
            },
            accent_text: rgb(0x042F2E).into(),
            danger: rgb(0xEF4444).into(),
            danger_hover: rgb(0xF87171).into(),
            danger_soft: Hsla {
                h: 0.0,
                s: 0.84,
                l: 0.60,
                a: 0.16,
            },
            warning: rgb(0xF59E0B).into(),
            warning_soft: Hsla {
                h: 38.0 / 360.0,
                s: 0.92,
                l: 0.50,
                a: 0.15,
            },
            success: rgb(0x10B981).into(),
            is_dark: true,
        }
    }

    pub fn light() -> Self {
        Self {
            bg_app: rgb(0xF4F6F9).into(),
            bg_sidebar: rgb(0xEDF1F6).into(),
            bg_surface: rgb(0xFFFFFF).into(),
            bg_surface_hover: rgb(0xF1F5F9).into(),
            bg_surface_elevated: rgb(0xFFFFFF).into(),
            bg_input: rgb(0xF8FAFC).into(),
            border: rgb(0xE2E8F0).into(),
            border_strong: rgb(0xCBD5E1).into(),
            text_primary: rgb(0x0F172A).into(),
            text_secondary: rgb(0x475569).into(),
            text_muted: rgb(0x64748B).into(),
            accent: rgb(0x0D9488).into(),
            accent_hover: rgb(0x0F766E).into(),
            accent_soft: Hsla {
                h: 175.0 / 360.0,
                s: 0.84,
                l: 0.32,
                a: 0.12,
            },
            accent_text: rgb(0xFFFFFF).into(),
            danger: rgb(0xDC2626).into(),
            danger_hover: rgb(0xB91C1C).into(),
            danger_soft: Hsla {
                h: 0.0,
                s: 0.72,
                l: 0.51,
                a: 0.12,
            },
            warning: rgb(0xD97706).into(),
            warning_soft: Hsla {
                h: 32.0 / 360.0,
                s: 0.95,
                l: 0.44,
                a: 0.12,
            },
            success: rgb(0x059669).into(),
            is_dark: false,
        }
    }
}
