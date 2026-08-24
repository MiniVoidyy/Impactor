use iced::widget::pick_list;
use iced::{Background, Border, Color, Theme};

use super::{THEME_CORNER_RADIUS, lighten};

/// Secondary pick list style
pub fn s_pick_list(theme: &Theme, status: pick_list::Status) -> pick_list::Style {
    let palette = theme.palette();

    match status {
        pick_list::Status::Active => pick_list::Style {
            text_color: palette.text,
            placeholder_color: Color::from_rgb(0.55, 0.55, 0.55),
            handle_color: palette.text,
            background: Background::Color(lighten(palette.background, 0.08)),
            border: Border {
                color: Color::from_rgb(0.25, 0.25, 0.25),
                width: 1.0,
                radius: THEME_CORNER_RADIUS.into(),
            },
        },
        pick_list::Status::Hovered => pick_list::Style {
            text_color: palette.text,
            placeholder_color: Color::from_rgb(0.65, 0.65, 0.65),
            handle_color: lighten(palette.text, 0.15),
            background: Background::Color(lighten(palette.background, 0.15)),
            border: Border {
                color: Color::from_rgb(0.35, 0.35, 0.35),
                width: 1.0,
                radius: THEME_CORNER_RADIUS.into(),
            },
        },
        pick_list::Status::Opened { .. } => pick_list::Style {
            text_color: palette.text,
            placeholder_color: Color::from_rgb(0.65, 0.65, 0.65),
            handle_color: palette.text,
            background: Background::Color(lighten(palette.background, 0.12)),
            border: Border {
                color: Color::from_rgb(0.35, 0.35, 0.35),
                width: 1.0,
                radius: THEME_CORNER_RADIUS.into(),
            },
        },
    }
}
