//! What both helpers know about files: metadata and launchers.
#![allow(dead_code)] // each helper uses a part

use gio::prelude::*;

pub const ATTRIBUTES: &str = "standard::*,access::can-execute,metadata::*,thumbnail::path,thumbnail::is-valid";
const POSITION: &str = "metadata::desktop-icon-position";

pub fn is_launcher(info: &gio::FileInfo) -> bool {
    info.content_type().as_deref() == Some("application/x-desktop")
}

/// Launchers can run anything, so they only run once the user allowed it.
/// Same marks as Files and other desktop icon extensions use.
pub fn is_trusted_launcher(info: &gio::FileInfo) -> bool {
    is_launcher(info)
        && info.boolean("access::can-execute")
        && info.attribute_string("metadata::trusted").as_deref() == Some("true")
}

pub fn set_metadata(file: &gio::File, key: &str, value: &str) -> Result<(), glib::Error> {
    file.set_attribute_string(key, value, gio::FileQueryInfoFlags::NONE, gio::Cancellable::NONE)
}

/// Reads a saved position as fractions of the work area.
/// Format (shared with Gtk4 Desktop Icons NG): x,y,fraction x,fraction y,monitor
pub fn saved_position(info: &gio::FileInfo) -> Option<(f64, f64)> {
    parse_position(&info.attribute_string(POSITION)?)
}

fn parse_position(text: &str) -> Option<(f64, f64)> {
    let parts: Vec<f64> = text.split(',').map_while(|p| p.trim().parse().ok()).collect();
    match parts[..] {
        [_, _, x, y, ..] if (0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y) => Some((x, y)),
        _ => None,
    }
}

pub fn save_position(
    file: &gio::File, origin: (f64, f64), area: (f64, f64), at: (f64, f64),
) -> Result<(), glib::Error> {
    let (x, y) = (origin.0 + at.0 * area.0, origin.1 + at.1 * area.1);
    set_metadata(file, POSITION, &format!("{x:.0},{y:.0},{},{},0", at.0, at.1))
}

/// Parses copied files or a URI list into (is cut, URIs).
pub fn parse_uris(text: &str) -> (bool, Vec<String>) {
    let cut = text.lines().next().map(str::trim) == Some("cut");
    let uris = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.starts_with('#') && line.contains(":/"))
        .map(str::to_owned)
        .collect();
    (cut, uris)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_positions_saved_by_ding() {
        assert_eq!(
            parse_position("1794,851,0.934375,0.7795801526717557,0"),
            Some((0.934375, 0.7795801526717557))
        );
        assert_eq!(parse_position(""), None);
        assert_eq!(parse_position("10,20"), None);
        assert_eq!(parse_position("1,2,NaN,0.5,0"), None);
        assert_eq!(parse_position("1,2,7.5,0.5,0"), None);
    }

    #[test]
    fn reads_both_clipboard_formats() {
        let uris = vec!["file:///a%20b".to_owned(), "file:///c".to_owned()];
        assert_eq!(parse_uris("cut\nfile:///a%20b\nfile:///c"), (true, uris.clone()));
        assert_eq!(parse_uris("copy\nfile:///a%20b\nfile:///c"), (false, uris.clone()));
        assert_eq!(parse_uris("# note\r\nfile:///a%20b\r\nfile:///c\r\n"), (false, uris));
    }
}
