use aiss_core::theme;
use ratatui::style::Color;

pub fn rt(c: theme::Color) -> Color {
    Color::Rgb(c.0, c.1, c.2)
}

pub fn base() -> Color {
    rt(theme::base())
}
pub fn surface() -> Color {
    rt(theme::surface())
}
pub fn text() -> Color {
    rt(theme::text())
}
pub fn subtle() -> Color {
    rt(theme::subtle())
}
pub fn accent() -> Color {
    rt(theme::accent())
}
pub fn accent2() -> Color {
    rt(theme::accent2())
}
pub fn green() -> Color {
    rt(theme::green())
}
pub fn yellow() -> Color {
    rt(theme::yellow())
}
pub fn red() -> Color {
    rt(theme::red())
}
