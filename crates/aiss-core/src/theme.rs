use std::sync::atomic::{AtomicUsize, Ordering};

// plain rgb so core stays UI-toolkit-free; the TUI converts to ratatui colors
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Color(pub u8, pub u8, pub u8);

#[derive(Clone, Copy)]
pub struct Theme {
    pub key: &'static str,
    #[allow(dead_code)] // human label, kept for when theme selection returns to the UI
    pub name: &'static str,
    pub base: Color,
    pub surface: Color,
    pub text: Color,
    pub subtle: Color,
    pub accent: Color,
    pub accent2: Color,
    pub green: Color,
    pub yellow: Color,
    pub red: Color,
    pub person: Color,
    pub topic: Color,
    pub decision: Color,
    pub task: Color,
}

const fn rgb(r: u8, g: u8, b: u8) -> Color {
    Color(r, g, b)
}

// Ayu Dark — black & orange (default)
const AYU: Theme = Theme {
    key: "ayu",
    name: "Ayu Dark",
    base: rgb(10, 14, 20),
    surface: rgb(31, 36, 48),
    text: rgb(191, 189, 182),
    subtle: rgb(86, 91, 102),
    accent: rgb(255, 180, 84),
    accent2: rgb(255, 143, 64),
    green: rgb(170, 217, 76),
    yellow: rgb(255, 180, 84),
    red: rgb(240, 113, 120),
    person: rgb(89, 194, 255),
    topic: rgb(170, 217, 76),
    decision: rgb(255, 180, 84),
    task: rgb(210, 166, 255),
};

const CATPPUCCIN: Theme = Theme {
    key: "catppuccin",
    name: "Catppuccin Mocha",
    base: rgb(30, 30, 46),
    surface: rgb(49, 50, 68),
    text: rgb(205, 214, 244),
    subtle: rgb(127, 132, 156),
    accent: rgb(137, 180, 250),
    accent2: rgb(203, 166, 247),
    green: rgb(166, 227, 161),
    yellow: rgb(249, 226, 175),
    red: rgb(243, 139, 168),
    person: rgb(137, 180, 250),
    topic: rgb(166, 227, 161),
    decision: rgb(249, 226, 175),
    task: rgb(203, 166, 247),
};

const TOKYO_NIGHT: Theme = Theme {
    key: "tokyonight",
    name: "Tokyo Night",
    base: rgb(26, 27, 38),
    surface: rgb(36, 40, 59),
    text: rgb(192, 202, 245),
    subtle: rgb(86, 95, 137),
    accent: rgb(122, 162, 247),
    accent2: rgb(187, 154, 247),
    green: rgb(158, 206, 106),
    yellow: rgb(224, 175, 104),
    red: rgb(247, 118, 142),
    person: rgb(122, 162, 247),
    topic: rgb(158, 206, 106),
    decision: rgb(224, 175, 104),
    task: rgb(187, 154, 247),
};

const GRUVBOX: Theme = Theme {
    key: "gruvbox",
    name: "Gruvbox Dark",
    base: rgb(40, 40, 40),
    surface: rgb(60, 56, 54),
    text: rgb(235, 219, 178),
    subtle: rgb(146, 131, 116),
    accent: rgb(254, 128, 25),
    accent2: rgb(211, 134, 155),
    green: rgb(184, 187, 38),
    yellow: rgb(250, 189, 47),
    red: rgb(251, 73, 52),
    person: rgb(131, 165, 152),
    topic: rgb(184, 187, 38),
    decision: rgb(250, 189, 47),
    task: rgb(211, 134, 155),
};

const NORD: Theme = Theme {
    key: "nord",
    name: "Nord",
    base: rgb(46, 52, 64),
    surface: rgb(59, 66, 82),
    text: rgb(216, 222, 233),
    subtle: rgb(123, 132, 151),
    accent: rgb(136, 192, 208),
    accent2: rgb(180, 142, 173),
    green: rgb(163, 190, 140),
    yellow: rgb(235, 203, 139),
    red: rgb(191, 97, 106),
    person: rgb(136, 192, 208),
    topic: rgb(163, 190, 140),
    decision: rgb(235, 203, 139),
    task: rgb(180, 142, 173),
};

const DRACULA: Theme = Theme {
    key: "dracula",
    name: "Dracula",
    base: rgb(40, 42, 54),
    surface: rgb(68, 71, 90),
    text: rgb(248, 248, 242),
    subtle: rgb(98, 114, 164),
    accent: rgb(189, 147, 249),
    accent2: rgb(255, 121, 198),
    green: rgb(80, 250, 123),
    yellow: rgb(241, 250, 140),
    red: rgb(255, 85, 85),
    person: rgb(139, 233, 253),
    topic: rgb(80, 250, 123),
    decision: rgb(241, 250, 140),
    task: rgb(189, 147, 249),
};

pub const THEMES: &[Theme] = &[AYU, CATPPUCCIN, TOKYO_NIGHT, GRUVBOX, NORD, DRACULA];

static THEME_IDX: AtomicUsize = AtomicUsize::new(0);

pub fn current() -> &'static Theme {
    &THEMES[THEME_IDX.load(Ordering::Relaxed).min(THEMES.len() - 1)]
}

pub fn set_by_key(key: &str) {
    if let Some(i) = THEMES.iter().position(|t| t.key == key) {
        THEME_IDX.store(i, Ordering::Relaxed);
    }
}

pub fn set_index(i: usize) {
    THEME_IDX.store(i % THEMES.len(), Ordering::Relaxed);
}

pub fn hex(c: Color) -> String {
    let Color(r, g, b) = c;
    format!("#{r:02x}{g:02x}{b:02x}")
}

// shorthand accessors used across the TUI
pub fn base() -> Color {
    current().base
}
pub fn surface() -> Color {
    current().surface
}
pub fn text() -> Color {
    current().text
}
pub fn subtle() -> Color {
    current().subtle
}
pub fn accent() -> Color {
    current().accent
}
pub fn accent2() -> Color {
    current().accent2
}
pub fn green() -> Color {
    current().green
}
pub fn yellow() -> Color {
    current().yellow
}
pub fn red() -> Color {
    current().red
}
