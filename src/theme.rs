//! Colours: follows the KDE colour scheme (~/.config/kdeglobals) when present, then GNOME's
//! light/dark preference, otherwise a Fluent-style dark palette like Files' default.

use std::{collections::HashMap, fs};

use crate::fsops::home_dir;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ThemeMode {
    System,
    Dark,
    Light,
}

#[derive(Clone, Copy)]
pub struct Theme {
    pub bg: u32,
    pub tabbar: u32,
    pub surface: u32,
    pub sidebar: u32,
    pub hover: u32,
    pub selected: u32,
    pub border: u32,
    pub text: u32,
    pub dim: u32,
    pub accent: u32,
    pub menu: u32,
}

impl Theme {
    pub fn dark() -> Self {
        Self::derive(0x202020, 0x2b2b2b, 0xf2f2f2, 0x60cdff, true)
    }

    pub fn light() -> Self {
        Self::derive(0xeff0f1, 0xfcfcfc, 0x232627, 0x3daee9, false)
    }

    fn derive(bg: u32, view: u32, text: u32, accent: u32, dark: bool) -> Self {
        Self {
            bg,
            tabbar: mix(bg, 0x000000, if dark { 0.25 } else { 0.06 }),
            surface: view,
            sidebar: mix(bg, 0x000000, if dark { 0.10 } else { 0.02 }),
            hover: mix(view, text, 0.08),
            selected: mix(view, accent, 0.28),
            border: mix(bg, text, 0.10),
            text,
            dim: mix(text, bg, 0.46),
            accent,
            menu: mix(view, text, 0.04),
        }
    }

    /// Returns the theme and the KDE UI font family, if configured.
    pub fn load(mode: ThemeMode) -> (Self, Option<String>) {
        let (theme, font) = Self::load_system();
        match mode {
            ThemeMode::System => (theme, font),
            ThemeMode::Dark => (Self::dark(), font),
            ThemeMode::Light => (Self::light(), font),
        }
    }

    fn load_system() -> (Self, Option<String>) {
        let Ok(raw) = fs::read_to_string(home_dir().join(".config/kdeglobals")) else {
            return Self::load_gnome_or_dark();
        };
        let mut sections: HashMap<String, HashMap<String, String>> = HashMap::new();
        let mut cur = String::new();
        for line in raw.lines() {
            let line = line.trim();
            if line.starts_with('[') && line.ends_with(']') {
                cur = line[1..line.len() - 1].to_string();
            } else if let Some((k, v)) = line.split_once('=') {
                sections.entry(cur.clone()).or_default().insert(k.trim().into(), v.trim().into());
            }
        }
        let color = |sec: &str, key: &str| -> Option<u32> {
            let v = sections.get(sec)?.get(key)?;
            let mut it = v.split(',').filter_map(|p| p.trim().parse::<u32>().ok());
            Some((it.next()? << 16) | (it.next()? << 8) | it.next()?)
        };
        let font = sections
            .get("General")
            .and_then(|g| g.get("font"))
            .and_then(|f| f.split(',').next())
            .map(str::to_string);
        let (Some(bg), Some(view), Some(text)) = (
            color("Colors:Window", "BackgroundNormal"),
            color("Colors:View", "BackgroundNormal"),
            color("Colors:Window", "ForegroundNormal"),
        ) else {
            let (theme, gnome_font) = Self::load_gnome_or_dark();
            return (theme, font.or(gnome_font));
        };
        let accent = color("Colors:Selection", "BackgroundNormal").unwrap_or(0x3daee9);
        (Self::derive(bg, view, text, accent, luma(bg) < 0.5), font)
    }

    fn load_gnome_or_dark() -> (Self, Option<String>) {
        let font = crate::desktop::gnome_ui_font();
        match crate::desktop::gnome_prefers_dark() {
            Some(false) => (Self::light(), font),
            _ => (Self::dark(), font),
        }
    }
}

pub fn luma(c: u32) -> f32 {
    let (r, g, b) = ((c >> 16) & 255, (c >> 8) & 255, c & 255);
    (0.299 * r as f32 + 0.587 * g as f32 + 0.114 * b as f32) / 255.0
}

pub fn on_accent(accent: u32) -> u32 {
    if luma(accent) > 0.62 { 0x101214 } else { 0xffffff }
}

/// A theme colour with the given opacity. Text stays fully opaque; only fills use this.
pub fn wash(color: u32, alpha: f32) -> gpui::Rgba {
    gpui::rgb(color).alpha(alpha.clamp(0.0, 1.0))
}

pub fn mix(a: u32, b: u32, t: f32) -> u32 {
    let ch = |s: u32| {
        let (x, y) = (((a >> s) & 255) as f32, ((b >> s) & 255) as f32);
        ((x + (y - x) * t).round() as u32).min(255)
    };
    (ch(16) << 16) | (ch(8) << 8) | ch(0)
}
