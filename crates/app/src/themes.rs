//! Every colour theme. Each gives a few base colours; the rest is mixed from them.

use slint::{Color, ComponentHandle, ModelRc, VecModel};

use crate::{MainWindow, Preferences, Theme, ThemeCard};

struct Base {
    /// Saved in the settings, so it must never change.
    id: &'static str,
    name: &'static str,
    dark: bool,
    rail: u32,
    rail_current: u32,
    panel: u32,
    canvas: u32,
    theirs: u32,
    mine: u32,
    text: u32,
    muted: u32,
    accent: u32,
}

#[rustfmt::skip]
const THEMES: [Base; 12] = [
    Base { id: "copper", name: "Copper Night", dark: true, rail: 0x0f1216, rail_current: 0xe08a5b, panel: 0x161a20, canvas: 0x101317, theirs: 0x20262e, mine: 0x4a3126, text: 0xeceff3, muted: 0xa3aebc, accent: 0xe08a5b },
    Base { id: "slate", name: "Slate Day", dark: false, rail: 0x2a323c, rail_current: 0xffb48c, panel: 0xf7f8fa, canvas: 0xe6eaef, theirs: 0xffffff, mine: 0xf7ddcf, text: 0x1b2027, muted: 0x55606e, accent: 0xa94f22 },
    Base { id: "lagoon", name: "Lagoon", dark: false, rail: 0x175a56, rail_current: 0xffffff, panel: 0xfbfcfb, canvas: 0xe8ded3, theirs: 0xffffff, mine: 0xd3efd6, text: 0x1a2624, muted: 0x53625f, accent: 0x17706a },
    Base { id: "midnight", name: "Midnight", dark: true, rail: 0x0b1026, rail_current: 0x9db2ff, panel: 0x131a35, canvas: 0x0d1329, theirs: 0x202a4d, mine: 0x33408a, text: 0xeef1ff, muted: 0xaab4d8, accent: 0x9db2ff },
    Base { id: "plum", name: "Plum", dark: true, rail: 0x1a0f22, rail_current: 0xf09be0, panel: 0x241630, canvas: 0x1a1023, theirs: 0x36244a, mine: 0x642f68, text: 0xf7eefb, muted: 0xc3adcf, accent: 0xf09be0 },
    Base { id: "pine", name: "Pine", dark: true, rail: 0x0c1a15, rail_current: 0x8fd6a4, panel: 0x12241d, canvas: 0x0d1b16, theirs: 0x1f352c, mine: 0x234c37, text: 0xecf6f0, muted: 0xa6bfb2, accent: 0x8fd6a4 },
    Base { id: "rosewood", name: "Rosewood", dark: false, rail: 0x6b2338, rail_current: 0xffd9e0, panel: 0xfffafa, canvas: 0xf4e3e3, theirs: 0xffffff, mine: 0xfbd0d8, text: 0x2c171c, muted: 0x6f5058, accent: 0xa82f50 },
    Base { id: "sunrise", name: "Sunrise", dark: false, rail: 0x96360f, rail_current: 0xffffff, panel: 0xfffcf6, canvas: 0xfbecd2, theirs: 0xffffff, mine: 0xffdca6, text: 0x2b2013, muted: 0x67543a, accent: 0xa8440f },
    Base { id: "fjord", name: "Fjord", dark: true, rail: 0x18232f, rail_current: 0x8fd3e6, panel: 0x243242, canvas: 0x1e2a38, theirs: 0x32435a, mine: 0x27566a, text: 0xf0f5fa, muted: 0xbccad8, accent: 0x8fd3e6 },
    Base { id: "lavender", name: "Lavender", dark: false, rail: 0x574a9c, rail_current: 0xffffff, panel: 0xfcfbff, canvas: 0xe9e5f7, theirs: 0xffffff, mine: 0xdcd3fb, text: 0x211c35, muted: 0x5d5675, accent: 0x5f4bb6 },
    Base { id: "ember", name: "Ember", dark: true, rail: 0x7a1f1a, rail_current: 0xffd08a, panel: 0x211615, canvas: 0x180f0e, theirs: 0x342322, mine: 0x6a2b20, text: 0xfbf0ec, muted: 0xc9aea6, accent: 0xffa565 },
    Base { id: "ink", name: "Ink", dark: true, rail: 0x000000, rail_current: 0xffffff, panel: 0x0a0a0a, canvas: 0x000000, theirs: 0x1c1c1c, mine: 0x383838, text: 0xffffff, muted: 0xb0b0b0, accent: 0xe6e6e6 },
];

/// Alternatives to a theme's own accent: one shade for dark themes, one for light.
const ACCENTS: [(u32, u32); 7] = [
    (0xe08a5b, 0xa94f22),
    (0xf0c35a, 0x7d5a00),
    (0x8fd6a4, 0x216e3c),
    (0x7fd4d0, 0x146b68),
    (0x8fbcff, 0x2459b0),
    (0xc3a8ff, 0x6741b8),
    (0xff9fb5, 0xb02a50),
];

pub const ACCENT_COUNT: i32 = ACCENTS.len() as i32 + 1;
pub const BACKDROP_COUNT: i32 = 5;

pub fn id(index: i32) -> &'static str {
    base(index).id
}

pub fn index(id: &str) -> Option<i32> {
    THEMES.iter().position(|theme| theme.id == id).map(|index| index as i32)
}

fn base(index: i32) -> &'static Base {
    usize::try_from(index).ok().and_then(|index| THEMES.get(index)).unwrap_or(&THEMES[0])
}

fn color(rgb: u32) -> Color {
    Color::from_argb_encoded(0xff00_0000 | rgb)
}

/// `amount` of 0 gives `from`, and 1 gives `to`.
fn mix(from: u32, to: u32, amount: f32) -> u32 {
    let channel = |shift: u32| {
        let (from, to) = ((from >> shift & 0xff) as f32, (to >> shift & 0xff) as f32);
        ((from + (to - from) * amount).round() as u32) << shift
    };
    channel(16) | channel(8) | channel(0)
}

/// WCAG relative luminance.
fn luminance(rgb: u32) -> f32 {
    let channel = |shift: u32| {
        let value = (rgb >> shift & 0xff) as f32 / 255.0;
        if value <= 0.040_45 { value / 12.92 } else { ((value + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
}

fn contrast(a: u32, b: u32) -> f32 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

fn accent(theme: &Base, choice: i32) -> u32 {
    let own = usize::try_from(choice - 1).ok().and_then(|choice| ACCENTS.get(choice));
    own.map_or(theme.accent, |(dark, light)| if theme.dark { *dark } else { *light })
}

fn on_accent(accent: u32) -> u32 {
    if contrast(accent, 0xffffff) > contrast(accent, 0x14100e) { 0xffffff } else { 0x14100e }
}

pub fn show(window: &MainWindow, preferences: &Preferences) {
    let base = base(preferences.theme);
    let accent = accent(base, preferences.accent);
    let toward_text = |amount: f32| color(mix(base.panel, base.text, amount));
    let theme = window.global::<Theme>();
    theme.set_dark(base.dark);
    theme.set_rail(color(base.rail));
    theme.set_rail_current(color(base.rail_current));
    theme.set_rail_text(color(mix(base.rail, 0xffffff, 0.8)));
    theme.set_rail_selected(color(mix(base.rail, 0xffffff, 0.14)));
    theme.set_panel(color(base.panel));
    theme.set_canvas(color(base.canvas));
    theme.set_raised(color(base.theirs));
    theme.set_field(toward_text(0.06));
    theme.set_hover(toward_text(0.04));
    theme.set_selected(color(mix(base.panel, accent, if base.dark { 0.2 } else { 0.14 })));
    theme.set_line(toward_text(0.1));
    theme.set_text(color(base.text));
    theme.set_muted(color(base.muted));
    theme.set_accent(color(accent));
    theme.set_accent_soft(color(mix(base.panel, accent, 0.16)));
    theme.set_on_accent(color(on_accent(accent)));
    theme.set_bubble_mine(color(base.mine));
    theme.set_bubble_theirs(color(base.theirs));
    theme.set_seen(color(if base.dark { 0x8ad4f2 } else { 0x17658a }));
    theme.set_online(color(if base.dark { 0x7fc795 } else { 0x2f7d49 }));
    theme.set_danger(color(if base.dark { 0xffa3a3 } else { 0xa82329 }));
    theme.set_backdrop(preferences.backdrop);

    let accents: Vec<Color> =
        (0..ACCENT_COUNT).map(|choice| color(self::accent(base, choice))).collect();
    window.set_accents(ModelRc::new(VecModel::from(accents)));
}

pub fn cards() -> ModelRc<ThemeCard> {
    let card = |theme: &Base| ThemeCard {
        name: theme.name.into(),
        rail: color(theme.rail),
        panel: color(theme.panel),
        canvas: color(theme.canvas),
        mine: color(theme.mine),
        theirs: color(theme.theirs),
        text: color(theme.text),
        accent: color(theme.accent),
    };
    ModelRc::new(VecModel::from(THEMES.iter().map(card).collect::<Vec<_>>()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixing_reaches_both_ends() {
        assert_eq!(mix(0x102030, 0xf0e0d0, 0.0), 0x102030);
        assert_eq!(mix(0x102030, 0xf0e0d0, 1.0), 0xf0e0d0);
        assert!((contrast(0, 0xffffff) - 21.0).abs() < 0.01);
    }

    /// 4.5 to 1 is the accessibility minimum for normal text.
    #[test]
    fn every_theme_is_readable() {
        let mut problems = Vec::new();
        for theme in &THEMES {
            let mut check = |what: String, a, b, least: f32| {
                let found = contrast(a, b);
                if found < least {
                    problems.push(format!("{}: {what} {found:.2}", theme.name));
                }
            };
            for (surface, rgb) in [
                ("panel", theme.panel),
                ("canvas", theme.canvas),
                ("their bubble", theme.theirs),
                ("my bubble", theme.mine),
            ] {
                check(format!("text on {surface}"), theme.text, rgb, 7.0);
                check(format!("muted on {surface}"), theme.muted, rgb, 4.5);
            }
            check("rail text".into(), mix(theme.rail, 0xffffff, 0.8), theme.rail, 4.5);
            let rail_selected = mix(theme.rail, 0xffffff, 0.14);
            check("rail current".into(), theme.rail_current, rail_selected, 4.5);
            for choice in 0..ACCENT_COUNT {
                let accent = accent(theme, choice);
                check(format!("accent {choice} on panel"), accent, theme.panel, 4.5);
                check(format!("text on accent {choice}"), on_accent(accent), accent, 4.5);
                let selected = mix(theme.panel, accent, if theme.dark { 0.2 } else { 0.14 });
                check(format!("muted on selected {choice}"), theme.muted, selected, 4.5);
            }
        }
        assert!(problems.is_empty(), "{problems:#?}");
    }

    #[test]
    fn theme_ids_are_unique() {
        for (position, theme) in THEMES.iter().enumerate() {
            assert_eq!(index(theme.id), Some(position as i32));
        }
    }
}
