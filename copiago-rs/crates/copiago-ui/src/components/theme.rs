use crate::composition::rgb;
use windows::UI::Color;

/// Semantic colors for one Composition scene.
#[derive(Clone, Copy, Debug)]
pub struct Theme {
    pub surface: Color,
    pub on_accent: Color,
    pub disabled_primary: Color,
    pub divider: Color,
    pub selected: Color,
    pub white: Color,
    pub ink: Color,
    pub muted: Color,
    pub card: Color,
    pub card_hover: Color,
    pub control: Color,
    pub control_hover: Color,
    pub accent: Color,
    pub accent_hover: Color,
    pub tint: Color,
    pub tint_hover: Color,
    pub link_tint: Color,
    pub link_ink: Color,
    pub danger_tint: Color,
    pub danger: Color,
    pub soft_ink: Color,
    pub switch_off: Color,
    pub file_tint: Color,
    pub scrollbar: Color,
    pub connected: StatusColors,
    pub connecting: StatusColors,
    pub disconnected: StatusColors,
}

impl Theme {
    /// File types keep the same identifying colors and white lettering on both surfaces.
    pub(crate) fn file_badge_color(extension: &str) -> Color {
        match extension {
            "PDF" => rgb(196, 64, 48),
            "JPG" | "JPEG" | "PNG" | "HEIC" | "GIF" | "WEBP" => rgb(43, 104, 179),
            "MP4" | "MOV" | "M4A" | "MP3" | "WAV" => rgb(124, 84, 184),
            "DOC" | "DOCX" => rgb(43, 87, 154),
            "XLS" | "XLSX" | "CSV" => rgb(30, 120, 72),
            "ZIP" | "RAR" | "7Z" => rgb(136, 96, 32),
            _ => rgb(59, 70, 82),
        }
    }
}

pub const LIGHT_THEME: Theme = Theme {
    surface: rgb(255, 255, 255),
    on_accent: rgb(255, 255, 255),
    disabled_primary: rgb(102, 115, 118),
    divider: rgb(220, 226, 232),
    selected: rgb(187, 225, 213),
    white: rgb(255, 255, 255),
    ink: rgb(23, 32, 43),
    muted: rgb(83, 94, 107),
    card: rgb(244, 246, 249),
    card_hover: rgb(225, 231, 238),
    control: rgb(241, 243, 246),
    control_hover: rgb(214, 224, 233),
    accent: rgb(11, 100, 81),
    accent_hover: rgb(7, 76, 62),
    tint: rgb(227, 241, 236),
    tint_hover: rgb(205, 230, 221),
    link_tint: rgb(230, 235, 243),
    link_ink: rgb(61, 90, 138),
    danger_tint: rgb(253, 236, 232),
    danger: rgb(176, 42, 27),
    soft_ink: rgb(59, 70, 82),
    switch_off: rgb(128, 140, 154),
    file_tint: rgb(255, 247, 232),
    scrollbar: with_alpha(rgb(23, 32, 43), 70),
    connected: StatusColors {
        background: rgb(227, 241, 236),
        text: rgb(12, 90, 73),
        dot: rgb(31, 157, 118),
    },
    connecting: StatusColors {
        background: rgb(238, 241, 244),
        text: rgb(93, 104, 117),
        dot: rgb(138, 151, 164),
    },
    disconnected: StatusColors {
        background: rgb(251, 240, 220),
        text: rgb(138, 83, 0),
        dot: rgb(208, 138, 26),
    },
};

pub const DARK_THEME: Theme = Theme {
    surface: rgb(25, 28, 33),
    on_accent: rgb(11, 36, 32),
    disabled_primary: rgb(138, 156, 157),
    divider: rgb(66, 73, 83),
    selected: rgb(32, 98, 83),
    white: rgb(255, 255, 255),
    ink: rgb(242, 245, 249),
    muted: rgb(184, 196, 210),
    card: rgb(37, 42, 50),
    card_hover: rgb(53, 61, 73),
    control: rgb(47, 54, 64),
    control_hover: rgb(67, 79, 92),
    accent: rgb(103, 225, 188),
    accent_hover: rgb(150, 241, 212),
    tint: rgb(24, 62, 56),
    tint_hover: rgb(29, 84, 73),
    link_tint: rgb(37, 54, 79),
    link_ink: rgb(154, 204, 255),
    danger_tint: rgb(87, 43, 47),
    danger: rgb(255, 163, 155),
    soft_ink: rgb(213, 222, 232),
    switch_off: rgb(128, 140, 154),
    file_tint: rgb(63, 50, 33),
    scrollbar: with_alpha(rgb(221, 232, 246), 105),
    connected: StatusColors {
        background: rgb(24, 62, 56),
        text: rgb(142, 240, 208),
        dot: rgb(83, 215, 161),
    },
    connecting: StatusColors {
        background: rgb(47, 54, 64),
        text: rgb(197, 208, 220),
        dot: rgb(163, 178, 196),
    },
    disconnected: StatusColors {
        background: rgb(73, 53, 29),
        text: rgb(255, 202, 125),
        dot: rgb(247, 174, 64),
    },
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Status {
    Connected,
    Connecting,
    Reconnecting,
    Disconnected,
}

impl Status {
    pub const fn colors(self, theme: &Theme) -> StatusColors {
        match self {
            Self::Connected => theme.connected,
            Self::Connecting | Self::Reconnecting => theme.connecting,
            Self::Disconnected => theme.disconnected,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct StatusColors {
    pub background: Color,
    pub text: Color,
    pub dot: Color,
}

pub(super) const fn with_alpha(color: Color, alpha: u8) -> Color {
    Color { A: alpha, ..color }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn luminance(c: Color) -> f64 {
        let channel = |v: u8| {
            let s = f64::from(v) / 255.0;
            if s <= 0.04045 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * channel(c.R) + 0.7152 * channel(c.G) + 0.0722 * channel(c.B)
    }

    fn check(foreground: Color, background: Color, minimum: f64) {
        let (a, b) = (luminance(foreground), luminance(background));
        let contrast = (a.max(b) + 0.05) / (a.min(b) + 0.05);
        assert!(
            contrast >= minimum,
            "{foreground:?} on {background:?}: {contrast}"
        );
    }

    #[test]
    fn text_status_progress_and_interaction_contrast() {
        for t in [LIGHT_THEME, DARK_THEME] {
            for bg in [t.surface, t.card, t.card_hover, t.tint, t.file_tint] {
                for fg in [t.ink, t.muted, t.soft_ink, t.accent] {
                    check(fg, bg, 4.5);
                }
            }
            for bg in [t.accent, t.accent_hover, t.disabled_primary] {
                check(t.on_accent, bg, 4.5);
            }
            for bg in [t.danger_tint, t.control, t.surface, t.tint] {
                check(t.danger, bg, 4.5);
            }
            for status in [t.connected, t.connecting, t.disconnected] {
                check(status.text, status.background, 4.5);
            }
            for bg in [t.card, t.tint, t.link_tint] {
                check(t.link_ink, bg, 4.5);
            }
            for ext in ["PDF", "JPG", "MP4", "DOC", "XLS", "ZIP", "FILE"] {
                check(t.white, Theme::file_badge_color(ext), 4.5);
            }
            check(t.muted, t.control_hover, 4.5);
            check(t.accent, t.tint_hover, 4.5);
            check(t.accent, t.control_hover, 3.0);
            check(t.connected.text, t.selected, 4.5);
            check(t.on_accent, t.switch_off, 3.0);
            assert_ne!(t.selected, t.control_hover);
            assert_ne!(t.control, t.control_hover);
            assert_ne!(t.disabled_primary, t.accent);
        }
    }
}
