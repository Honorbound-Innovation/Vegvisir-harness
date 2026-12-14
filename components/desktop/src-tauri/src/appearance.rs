use serde::Serialize;
use std::{
    collections::BTreeMap,
    env, fs,
    io::Read,
    path::{Path, PathBuf},
};

#[derive(Serialize)]
pub struct DesktopPalette {
    name: String,
    colors: BTreeMap<String, String>,
}

// Only read the desktop's published palette. No caller-supplied paths or commands.
#[tauri::command]
pub async fn desktop_palette() -> Option<DesktopPalette> {
    tauri::async_runtime::spawn_blocking(|| {
        let home = PathBuf::from(env::var_os("HOME")?);
        let root = |key: &str, fallback: &str| {
            env::var_os(key)
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .unwrap_or_else(|| home.join(fallback))
                .join("omarchy/current")
        };
        read_palette(&root("XDG_STATE_HOME", ".local/state"))
            .or_else(|| read_palette(&root("XDG_CONFIG_HOME", ".config")))
    })
    .await
    .ok()
    .flatten()
}

fn read_palette(current: &Path) -> Option<DesktopPalette> {
    let mut text = String::new();
    fs::File::open(current.join("theme/colors.toml"))
        .ok()?
        .take(65536)
        .read_to_string(&mut text)
        .ok()?;
    let mut palette = parse_palette(&text)?;
    if let Ok(name) = fs::read_to_string(current.join("theme.name")) {
        let name = name.trim();
        if !name.is_empty()
            && name.len() <= 64
            && name
                .chars()
                .all(|c| c.is_alphanumeric() || " -_.".contains(c))
        {
            palette.name = name.replace(['-', '_'], " ");
        }
    }
    Some(palette)
}

fn parse_palette(text: &str) -> Option<DesktopPalette> {
    let table: toml::Table = text.parse().ok()?;
    let mut colors = BTreeMap::new();
    for key in [
        "background",
        "foreground",
        "accent",
        "dark_background",
        "lighter_background",
        "selection",
        "red",
        "green",
        "yellow",
        "cyan",
        "magenta",
    ] {
        if let Some(hex) = table
            .get(key)
            .and_then(toml::Value::as_str)
            .and_then(|color| color.strip_prefix('#'))
            .filter(|hex| hex.len() == 6 && hex.bytes().all(|c| c.is_ascii_hexdigit()))
        {
            colors.insert(key.to_owned(), format!("#{hex}"));
        }
    }
    for key in ["background", "foreground", "accent"] {
        colors.get(key)?;
    }
    Some(DesktopPalette {
        name: "Omarchy".into(),
        colors,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_exports_palette_colors() {
        let palette = parse_palette("accent = '#b6ff2e'\nbackground = '#080a12'\nforeground = '#d8e4ef'\nother = '#123456'\nred = 'url(invalid)'").unwrap();
        assert_eq!(palette.colors.len(), 3);
        assert_eq!(palette.colors["accent"], "#b6ff2e");
    }

    #[test]
    fn missing_or_invalid_colors_fall_back_to_system_appearance() {
        assert!(parse_palette("accent='#000000'").is_none());
        assert!(
            parse_palette("background='#ffffff'\nforeground='#000000'\naccent='bad'").is_none()
        );
    }
}
