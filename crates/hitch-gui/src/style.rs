//! Colours and widget styles, from the brand (`assets/brand/README.md`) and the mockups.

use iced::theme::Palette;
use iced::widget::{button, checkbox, container, scrollable, text_input};
use iced::{Background, Border, Color, Font, Shadow, Theme, Vector, font};

/// Light Hitch theme so unstyled Iced overlays (such as the `pick_list` menu scrollbar)
/// match our Paper/White/Teal palette instead of defaulting to dark charcoal.
pub fn theme() -> Theme {
    Theme::custom(
        "Hitch",
        Palette {
            background: WHITE,
            text: INK,
            primary: TEAL,
            success: TEAL,
            warning: rgb(0xB45309),
            danger: DANGER,
        },
    )
}

pub const INK: Color = rgb(0x18181B);
pub const PAPER: Color = rgb(0xF7F7F5);
pub const TEAL: Color = rgb(0x0F766E);
pub const TEAL_DARK: Color = rgb(0x115E59);
pub const TEAL_TINT: Color = rgb(0xE6F2F1);
pub const WHITE: Color = rgb(0xFFFFFF);
pub const BORDER: Color = rgb(0xE4E4E0);
pub const DASHED: Color = rgb(0xC9C9C3);
pub const MUTED: Color = rgb(0x5B5B66);
pub const FAINT: Color = rgb(0x6B6B75);
pub const TRACK: Color = rgb(0xECECE8);
pub const DANGER: Color = rgb(0xB42318);
pub const DANGER_TINT: Color = rgb(0xFDECEA);
pub const WARN_TINT: Color = rgb(0xFEF6E7);

pub const fn rgb(hex: u32) -> Color {
    Color::from_rgb8((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

pub const SEMIBOLD: Font = Font {
    weight: font::Weight::Semibold,
    ..Font::DEFAULT
};
pub const MEDIUM: Font = Font {
    weight: font::Weight::Medium,
    ..Font::DEFAULT
};

/// Pastel card colour and its strong "selected" colour, per distro. Names only, no logos.
pub fn card_colours(catalog_id: &str) -> (Color, Color) {
    // Longest names first: the first prefix that fits wins ("ubuntu-mate" before "ubuntu").
    let table: [(&str, u32, u32); 23] = [
        ("kubuntu", 0xD3E2F8, 0x0E6FC4),
        ("xubuntu", 0xD9EAF7, 0x3B7FB8),
        ("lubuntu", 0xE0E4FA, 0x4A5BD6),
        ("ubuntu-mate", 0xDCEFD3, 0x6F9A3A),
        ("ubuntu-budgie", 0xE3E0F5, 0x5E52A8),
        ("ubuntustudio", 0xDDE3EA, 0x34516E),
        ("ubuntu-unity", 0xF2DDF0, 0xB0329E),
        ("ubuntucinnamon", 0xF5E0D2, 0xB4532A),
        ("edubuntu", 0xFBE6CC, 0xC77418),
        ("ubuntukylin", 0xF8D9DB, 0xD0343F),
        ("ubuntu", 0xF8DACB, 0xE95420),
        ("fedora", 0xD4E7F6, 0x3A8FD6),
        ("linuxmint", 0xDDEDCB, 0x559A2B),
        ("zorin", 0xCFEAFA, 0x168ED0),
        ("popos", 0xCFEBEF, 0x1C96A5),
        ("debian", 0xF7D8DF, 0xA81D33),
        ("kali", 0xD5E0F2, 0x2653A8),
        ("arch", 0xD2ECFA, 0x1793D1),
        ("opensuse", 0xDFF0CF, 0x64A625),
        ("cachyos", 0xC9EAE2, 0x0E9479),
        ("nixos", 0xD9E1F3, 0x5277C3),
        ("bazzite", 0xE3D9FA, 0x8B5CF6),
        ("windows", 0xDCE6F0, 0x2B6CB0),
    ];
    table
        .iter()
        .find(|(p, _, _)| catalog_id.starts_with(p))
        .map(|&(_, bg, sel)| (rgb(bg), rgb(sel)))
        .unwrap_or((rgb(0xE7E7E3), INK))
}

fn radius(r: f32) -> Border {
    Border {
        radius: r.into(),
        ..Border::default()
    }
}

pub fn page(_: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(PAPER)),
        text_color: Some(INK),
        ..container::Style::default()
    }
}

pub fn panel(_: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(WHITE)),
        border: Border {
            color: BORDER,
            width: 1.0,
            radius: 14.0.into(),
        },
        ..container::Style::default()
    }
}

pub fn tinted(bg: Color) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(Background::Color(bg)),
        border: radius(10.0),
        ..container::Style::default()
    }
}

/// A stretch of the "Keep it" drive bar.
pub fn bar_part(bg: Color, border: Color) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(Background::Color(bg)),
        border: iced::Border {
            color: border,
            width: 1.0,
            radius: 6.0.into(),
        },
        ..container::Style::default()
    }
}

/// The drive bar's handle: a slider with no rail of its own, laid over the bar.
pub fn bar_handle(_: &Theme, status: iced::widget::slider::Status) -> iced::widget::slider::Style {
    use iced::widget::slider::{Handle, HandleShape, Rail, Style};
    let hot = !matches!(status, iced::widget::slider::Status::Active);
    Style {
        rail: Rail {
            backgrounds: (Color::TRANSPARENT.into(), Color::TRANSPARENT.into()),
            width: 0.0,
            border: iced::Border::default(),
        },
        handle: Handle {
            shape: HandleShape::Rectangle {
                width: 8,
                border_radius: 4.0.into(),
            },
            background: if hot { TEAL } else { INK }.into(),
            border_width: 2.0,
            border_color: WHITE,
        },
    }
}

pub fn dashed(_: &Theme) -> container::Style {
    container::Style {
        border: Border {
            color: DASHED,
            width: 1.5,
            radius: 10.0.into(),
        },
        text_color: Some(MUTED),
        ..container::Style::default()
    }
}

pub fn chip(_: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(Color { a: 0.85, ..WHITE })),
        border: radius(6.0),
        text_color: Some(INK),
        ..container::Style::default()
    }
}

pub fn segment_track(_: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(TRACK)),
        border: radius(10.0),
        ..container::Style::default()
    }
}

/// The distro cards on the first screen.
/// A system card; `blend` goes 0 (plain pastel) → 1 (picked, in the distro's colour).
pub fn card(bg: Color, sel: Color, blend: f32) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let base = crate::anim::mix(bg, sel, blend);
        let background = match status {
            button::Status::Hovered if blend < 0.5 => crate::anim::mix(base, sel, 0.12),
            button::Status::Pressed => crate::anim::mix(base, sel, 0.3),
            _ => base,
        };
        button::Style {
            background: Some(Background::Color(background)),
            text_color: crate::anim::mix(INK, WHITE, blend),
            border: radius(14.0),
            ..button::Style::default()
        }
    }
}

pub fn primary(_: &Theme, status: button::Status) -> button::Style {
    let bg = match status {
        button::Status::Hovered | button::Status::Pressed => TEAL_DARK,
        button::Status::Disabled => Color { a: 0.4, ..TEAL },
        button::Status::Active => TEAL,
    };
    button::Style {
        background: Some(Background::Color(bg)),
        text_color: WHITE,
        border: radius(10.0),
        ..button::Style::default()
    }
}

/// The "Erase and install" button, fading from asleep (0) to ready (1) once the backup box
/// is ticked.
pub fn danger_waking(ready: f32) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let a = crate::anim::lerp(0.35, 1.0, ready.clamp(0.0, 1.0));
        let bg = match status {
            button::Status::Hovered | button::Status::Pressed => {
                crate::anim::mix(DANGER, INK, 0.15)
            }
            _ => DANGER,
        };
        button::Style {
            background: Some(Background::Color(Color { a, ..bg })),
            text_color: WHITE,
            border: radius(10.0),
            ..button::Style::default()
        }
    }
}

pub fn secondary(_: &Theme, status: button::Status) -> button::Style {
    button::Style {
        background: Some(Background::Color(match status {
            button::Status::Hovered => TRACK,
            _ => WHITE,
        })),
        text_color: INK,
        border: Border {
            color: BORDER,
            width: 1.0,
            radius: 10.0.into(),
        },
        ..button::Style::default()
    }
}

pub fn link(_: &Theme, status: button::Status) -> button::Style {
    button::Style {
        background: None,
        text_color: match status {
            button::Status::Hovered => TEAL_DARK,
            _ => TEAL,
        },
        ..button::Style::default()
    }
}

/// A segment of the Linux / Windows To Go switch.
pub fn segment(active: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, _| button::Style {
        background: active.then_some(Background::Color(WHITE)),
        text_color: if active { INK } else { MUTED },
        border: radius(8.0),
        shadow: if active {
            Shadow {
                color: Color::from_rgba(0.0, 0.0, 0.0, 0.08),
                offset: Vector::new(0.0, 1.0),
                blur_radius: 2.0,
            }
        } else {
            Shadow::default()
        },
        ..button::Style::default()
    }
}

/// A selectable option box (radio-like rows: source, install mode, build method).
pub fn choice(selected: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        if status == button::Status::Disabled {
            return button::Style {
                background: Some(Background::Color(rgb(0xF3F3F0))),
                text_color: Color { a: 0.45, ..MUTED },
                border: Border {
                    color: Color { a: 0.55, ..BORDER },
                    width: 1.0,
                    radius: 10.0.into(),
                },
                ..button::Style::default()
            };
        }
        button::Style {
            background: Some(Background::Color(if selected {
                TEAL_TINT
            } else if status == button::Status::Hovered {
                PAPER
            } else {
                WHITE
            })),
            text_color: INK,
            border: Border {
                color: if selected { TEAL } else { BORDER },
                width: if selected { 1.5 } else { 1.0 },
                radius: 10.0.into(),
            },
            ..button::Style::default()
        }
    }
}

/// A drive row; `blocked` rows are greyed out and can't be pressed.
/// A drive in the list; `on` goes 0 (not picked) → 1 (picked) as it animates.
pub fn drive_row(on: f32) -> impl Fn(&Theme, button::Status) -> button::Style {
    use crate::anim::{lerp, mix};
    move |_, status| {
        let rest = match status {
            button::Status::Hovered => PAPER,
            button::Status::Pressed => TEAL_TINT,
            button::Status::Disabled => rgb(0xF3F3F0),
            button::Status::Active => WHITE,
        };
        button::Style {
            background: Some(Background::Color(mix(rest, TEAL_TINT, on))),
            text_color: if status == button::Status::Disabled {
                FAINT
            } else {
                INK
            },
            border: Border {
                color: mix(BORDER, TEAL, on),
                width: lerp(1.0, 1.5, on),
                radius: 12.0.into(),
            },
            ..button::Style::default()
        }
    }
}

pub fn input(_: &Theme, status: text_input::Status) -> text_input::Style {
    text_input::Style {
        background: Background::Color(WHITE),
        border: Border {
            color: match status {
                text_input::Status::Focused { .. } => TEAL,
                _ => BORDER,
            },
            width: 1.0,
            radius: 9.0.into(),
        },
        icon: MUTED,
        placeholder: rgb(0x9A9AA3),
        value: INK,
        selection: Color { a: 0.25, ..TEAL },
    }
}

pub fn check(_: &Theme, status: checkbox::Status) -> checkbox::Style {
    let on = match status {
        checkbox::Status::Active { is_checked }
        | checkbox::Status::Hovered { is_checked }
        | checkbox::Status::Disabled { is_checked } => is_checked,
    };
    checkbox::Style {
        background: Background::Color(if on { TEAL } else { WHITE }),
        icon_color: WHITE,
        border: Border {
            color: if on { TEAL } else { DASHED },
            width: 1.5,
            radius: 4.0.into(),
        },
        text_color: Some(INK),
    }
}

/// Thin, quiet scrollbars that sit beside the content, not on it.
pub fn scroll(theme: &Theme, status: scrollable::Status) -> scrollable::Style {
    let mut s = scrollable::default(theme, status);
    for rail in [&mut s.vertical_rail, &mut s.horizontal_rail] {
        rail.background = None;
        rail.border = Border::default();
        rail.scroller.border = radius(3.0);
        rail.scroller.background = Background::Color(DASHED);
    }
    s
}

/// A title bar button: a light grey wash on hover, red for close (as on both systems).
pub fn window_button(close: bool, status: button::Status) -> button::Style {
    let bg = match (status, close) {
        (button::Status::Hovered, true) => Some(rgb(0xC42B1C)),
        (button::Status::Pressed, true) => Some(rgb(0xA3261A)),
        (button::Status::Hovered, false) => Some(Color { a: 0.06, ..INK }),
        (button::Status::Pressed, false) => Some(Color { a: 0.1, ..INK }),
        _ => None,
    };
    button::Style {
        background: bg.map(Background::Color),
        text_color: INK,
        border: radius(6.0),
        ..button::Style::default()
    }
}
