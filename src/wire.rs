//! What `deskicons-paint` reports about the pictures it drew: lines of
//! tab-separated fields. The pixels themselves go into a shared memory file.

/// Where a picture is in the shared memory, and the size to show it at.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Picture {
    pub offset: i32,
    /// Size in pixels.
    pub pixels: (i32, i32),
    /// Size on screen, in logical units.
    pub size: (i32, i32),
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    File,
    Folder,
    UntrustedLauncher,
    Home,
    Trash,
}

#[derive(PartialEq, Debug)]
pub enum Line {
    /// The size of a slot.
    Cell(i32, i32),
    /// The user's accent color.
    Accent([u8; 3]),
    /// Backgrounds for icons with this many lines of text: hovered and selected.
    Highlight { lines: usize, hover: Picture, selected: Picture },
    Item { kind: Kind, uri: String, saved: Option<(f64, f64)>, lines: usize, picture: Picture },
    /// A menu, and the margin around it for its shadow.
    Panel { margin: i32, picture: Picture },
    /// A menu entry: its place in the panel.
    Row { y: i32, height: i32 },
    RowHighlight(Picture),
}

const KINDS: [(Kind, &str); 5] = [
    (Kind::File, "file"),
    (Kind::Folder, "folder"),
    (Kind::UntrustedLauncher, "launcher"),
    (Kind::Home, "home"),
    (Kind::Trash, "trash"),
];

impl std::fmt::Display for Picture {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{}\t{}\t{}\t{}\t{}", self.offset, self.pixels.0, self.pixels.1, self.size.0, self.size.1)
    }
}

impl std::fmt::Display for Line {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Line::Cell(width, height) => write!(f, "cell\t{width}\t{height}"),
            Line::Accent([r, g, b]) => write!(f, "accent\t{r}\t{g}\t{b}"),
            Line::Highlight { lines, hover, selected } => write!(f, "highlight\t{lines}\t{hover}\t{selected}"),
            Line::Item { kind, uri, saved, lines, picture } => {
                let kind = KINDS.iter().find(|(k, _)| k == kind).expect("all kinds are listed").1;
                let (x, y) = saved.unwrap_or((-1.0, -1.0));
                write!(f, "item\t{kind}\t{uri}\t{x}\t{y}\t{lines}\t{picture}")
            }
            Line::Panel { margin, picture } => write!(f, "panel\t{margin}\t{picture}"),
            Line::Row { y, height } => write!(f, "row\t{y}\t{height}"),
            Line::RowHighlight(picture) => write!(f, "rowhighlight\t{picture}"),
        }
    }
}

#[allow(dead_code)] // only the resident program reads
pub fn parse(line: &str) -> Option<Line> {
    fn next<'a, T: std::str::FromStr>(fields: &mut impl Iterator<Item = &'a str>) -> Option<T> {
        fields.next()?.parse().ok()
    }
    fn picture<'a>(fields: &mut impl Iterator<Item = &'a str>) -> Option<Picture> {
        Some(Picture {
            offset: next(fields)?,
            pixels: (next(fields)?, next(fields)?),
            size: (next(fields)?, next(fields)?),
        })
    }
    let fields = &mut line.split('\t');
    Some(match fields.next()? {
        "cell" => Line::Cell(next(fields)?, next(fields)?),
        "accent" => Line::Accent([next(fields)?, next(fields)?, next(fields)?]),
        "highlight" => Line::Highlight { lines: next(fields)?, hover: picture(fields)?, selected: picture(fields)? },
        "item" => {
            let name = fields.next()?;
            let kind = KINDS.iter().find(|(_, n)| *n == name)?.0;
            let uri = fields.next()?.to_owned();
            let (x, y): (f64, f64) = (next(fields)?, next(fields)?);
            Line::Item {
                kind,
                uri,
                saved: (x >= 0.0 && y >= 0.0).then_some((x, y)),
                lines: next(fields)?,
                picture: picture(fields)?,
            }
        }
        "panel" => Line::Panel { margin: next(fields)?, picture: picture(fields)? },
        "row" => Line::Row { y: next(fields)?, height: next(fields)? },
        "rowhighlight" => Line::RowHighlight(picture(fields)?),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let picture = Picture { offset: 4096, pixels: (162, 150), size: (108, 100) };
        for line in [
            Line::Cell(120, 106),
            Line::Accent([53, 132, 228]),
            Line::Highlight { lines: 2, hover: picture, selected: picture },
            Line::Item { kind: Kind::Home, uri: "file:///home/a%09b".into(), saved: Some((0.25, 0.5)), lines: 1, picture },
            Line::Item { kind: Kind::File, uri: "file:///x".into(), saved: None, lines: 2, picture },
            Line::Panel { margin: 12, picture },
            Line::Row { y: 6, height: 32 },
            Line::RowHighlight(picture),
        ] {
            assert_eq!(parse(&line.to_string()), Some(line));
        }
        assert_eq!(parse("item\tfile"), None);
        assert_eq!(parse(""), None);
    }
}
