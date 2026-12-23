//! Draws icons and menus for `deskicons`, then exits. It runs for a moment
//! whenever something changes, so that the resident program doesn't need any
//! font, SVG or settings library.
//!
//! Pixels go to the shared memory file on stdin (premultiplied ARGB); a
//! description of them goes to stdout, see `wire`.

#[path = "../files.rs"]
mod files;
#[path = "../wire.rs"]
mod wire;

use cairo::{Context, Format, ImageSurface};
use gio::prelude::*;
use std::f64::consts::{FRAC_PI_2, PI};
use std::fs::File;
use std::os::fd::AsFd;
use std::os::unix::fs::FileExt as _;
use std::path::{Path, PathBuf};
use wire::{Kind, Line, Picture};

type Error = Box<dyn std::error::Error>;

/// Space between neighbouring icons.
const GAP: i32 = 12;
const PADDING: i32 = 5;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args[..] {
        ["icons", scale, dir] => scale.parse().map_err(Error::from).and_then(|scale| icons(scale, Path::new(dir))),
        ["menu", scale, ref labels @ ..] => scale.parse().map_err(Error::from).and_then(|scale| menu(scale, labels)),
        ["save", origin, area, ref positions @ ..] => save(origin, area, positions),
        _ => Err("usage: deskicons-paint icons|menu|save …".into()),
    };
    if let Err(error) = result {
        eprintln!("deskicons-paint: {error}");
        std::process::exit(1);
    }
}

// ---- Output ----

struct Output {
    memory: File,
    end: i32,
    scale: f64,
    text: String,
}

impl Output {
    fn new(scale: f64) -> Result<Self, Error> {
        let memory = File::from(std::io::stdin().as_fd().try_clone_to_owned()?);
        Ok(Self { memory, end: 0, scale: scale.clamp(0.5, 8.0), text: String::new() })
    }

    /// Draws a picture of a logical size and stores it.
    fn picture(&mut self, size: (i32, i32), draw: impl FnOnce(&Context) -> Result<(), Error>) -> Result<Picture, Error> {
        let pixels = ((size.0 as f64 * self.scale).ceil() as i32, (size.1 as f64 * self.scale).ceil() as i32);
        let mut surface = ImageSurface::create(Format::ARgb32, pixels.0, pixels.1)?;
        {
            let cr = Context::new(&surface)?;
            cr.scale(pixels.0 as f64 / size.0 as f64, pixels.1 as f64 / size.1 as f64);
            draw(&cr)?;
        }
        // Cairo's rows are 4 bytes per pixel without padding for this format.
        let data = surface.data()?;
        self.memory.write_all_at(&data, self.end as u64)?;
        let picture = Picture { offset: self.end, pixels, size };
        self.end += data.len() as i32;
        Ok(picture)
    }

    fn line(&mut self, line: Line) {
        self.text += &format!("{line}\n");
    }

    fn finish(self) {
        print!("{}", self.text);
    }
}

fn rounded_rectangle(cr: &Context, x: f64, y: f64, width: f64, height: f64, radius: f64) {
    cr.new_sub_path();
    cr.arc(x + width - radius, y + radius, radius, -FRAC_PI_2, 0.0);
    cr.arc(x + width - radius, y + height - radius, radius, 0.0, FRAC_PI_2);
    cr.arc(x + radius, y + height - radius, radius, FRAC_PI_2, PI);
    cr.arc(x + radius, y + radius, radius, PI, PI + FRAC_PI_2);
    cr.close_path();
}

fn text_layout(cr: &Context, interface: &gio::Settings, text: &str) -> pango::Layout {
    let layout = pangocairo::functions::create_layout(cr);
    let context = layout.context();
    pangocairo::functions::context_set_resolution(&context, 96.0 * interface.double("text-scaling-factor"));
    layout.set_font_description(Some(&pango::FontDescription::from_string(&interface.string("font-name"))));
    layout.set_text(text);
    layout
}

fn accent(interface: &gio::Settings) -> [u8; 3] {
    let known = interface.settings_schema().is_some_and(|schema| schema.has_key("accent-color"));
    let name = if known { interface.string("accent-color") } else { "blue".into() };
    match name.as_str() {
        "teal" => [0x21, 0x90, 0xa4],
        "green" => [0x3a, 0x94, 0x4a],
        "yellow" => [0xc8, 0x88, 0x00],
        "orange" => [0xed, 0x5b, 0x00],
        "red" => [0xe6, 0x2d, 0x42],
        "pink" => [0xd5, 0x61, 0x99],
        "purple" => [0x91, 0x41, 0xac],
        "slate" => [0x6f, 0x83, 0x96],
        _ => [0x35, 0x84, 0xe4],
    }
}

// ---- Icons ----

/// Choices from the extension's settings page, or the defaults without its schema.
struct Options {
    icon: i32,
    cell: (i32, i32),
    shadow: bool,
    home: bool,
    trash: bool,
}

impl Options {
    fn load() -> Self {
        const SCHEMA: &str = "org.gnome.shell.extensions.deskicons";
        let settings = || {
            // The schema is installed next to the program.
            let dir = std::env::current_exe().ok()?.parent()?.join("schemas");
            let parent = gio::SettingsSchemaSource::default();
            let source = gio::SettingsSchemaSource::from_directory(dir, parent.as_ref(), true).ok()?;
            let schema = source.lookup(SCHEMA, false)?;
            Some(gio::Settings::new_full(&schema, None::<&gio::SettingsBackend>, None))
        };
        let settings = settings();
        let on = |key: &str, default: bool| settings.as_ref().map_or(default, |s| s.boolean(key));
        let (icon, cell) = match settings.as_ref().map(|s| s.string("icon-size")).as_deref() {
            Some("small") => (48, (96, 90)),
            Some("large") => (96, (136, 140)),
            _ => (64, (120, 106)),
        };
        Self { icon, cell, shadow: on("label-shadow", false), home: on("show-home", true), trash: on("show-trash", true) }
    }
}

fn icons(scale: f64, dir: &Path) -> Result<(), Error> {
    let options = Options::load();
    let interface = gio::Settings::new("org.gnome.desktop.interface");
    let theme = IconTheme::load(&interface.string("icon-theme"));
    let mut output = Output::new(scale)?;
    output.line(Line::Cell(options.cell.0, options.cell.1));

    let width = options.cell.0 - GAP;
    let line_height = {
        let surface = ImageSurface::create(Format::ARgb32, 1, 1)?;
        text_layout(&Context::new(&surface)?, &interface, "Ag").pixel_size().1
    };
    let height = |lines: usize| PADDING * 2 + options.icon + line_height * lines as i32;
    let color = accent(&interface);
    output.line(Line::Accent(color));
    let [r, g, b] = color.map(|value| value as f64 / 255.0);
    for lines in [1, 2] {
        let mut background = |fill: (f64, f64, f64, f64), border: f64| {
            output.picture((width, height(lines)), |cr| {
                rounded_rectangle(cr, 0.5, 0.5, width as f64 - 1.0, height(lines) as f64 - 1.0, 10.0);
                cr.set_source_rgba(fill.0, fill.1, fill.2, fill.3);
                cr.fill_preserve()?;
                cr.set_source_rgba(fill.0, fill.1, fill.2, border);
                cr.set_line_width(1.0);
                Ok(cr.stroke()?)
            })
        };
        let hover = background((1.0, 1.0, 1.0, 0.08), 0.0)?;
        let selected = background((r, g, b, 0.35), 0.4)?;
        output.line(Line::Highlight { lines, hover, selected });
    }

    for (file, info, kind) in list(dir, &options)? {
        let launcher = files::is_trusted_launcher(&info)
            .then(|| gio_unix::DesktopAppInfo::from_filename(file.path()?))
            .flatten();
        let name = match (kind, &launcher) {
            (Kind::Home, _) => "Home".into(),
            (Kind::Trash, _) => "Trash".into(),
            (_, Some(app)) => app.name(),
            _ => info.display_name(),
        };

        let surface = ImageSurface::create(Format::ARgb32, 1, 1)?;
        let label = |cr: &Context| {
            let layout = text_layout(cr, &interface, &name);
            layout.set_width((width - 8) * pango::SCALE);
            layout.set_height(-2);
            layout.set_wrap(pango::WrapMode::WordChar);
            layout.set_ellipsize(pango::EllipsizeMode::End);
            layout.set_alignment(pango::Alignment::Center);
            layout
        };
        let lines = (label(&Context::new(&surface)?).line_count() as usize).clamp(1, 2);

        let picture = output.picture((width, height(lines)), |cr| {
            cr.save()?;
            cr.translate(((width - options.icon) / 2) as f64, PADDING as f64);
            draw_icon(cr, &theme, &info, launcher.as_ref(), options.icon, scale);
            cr.restore()?;

            let layout = label(cr);
            let at = (4.0, (PADDING + options.icon) as f64);
            if options.shadow {
                // A soft shadow: faint copies in a circle around a point just below.
                cr.set_source_rgba(0.0, 0.0, 0.0, 0.13);
                for (radius, copies) in [(0.7, 6), (1.8, 10)] {
                    for copy in 0..copies {
                        let angle = 2.0 * PI * copy as f64 / copies as f64;
                        cr.move_to(at.0 + radius * angle.cos(), at.1 + 1.0 + radius * angle.sin());
                        pangocairo::functions::show_layout(cr, &layout);
                    }
                }
            }
            cr.set_source_rgb(1.0, 1.0, 1.0);
            cr.move_to(at.0, at.1);
            pangocairo::functions::show_layout(cr, &layout);
            Ok(())
        })?;
        let kind = match kind {
            Kind::File if info.file_type() == gio::FileType::Directory => Kind::Folder,
            Kind::File if files::is_launcher(&info) && launcher.is_none() => Kind::UntrustedLauncher,
            kind => kind,
        };
        output.line(Line::Item { kind, uri: file.uri().into(), saved: files::saved_position(&info), lines, picture });
    }
    output.finish();
    Ok(())
}

fn list(dir: &Path, options: &Options) -> Result<Vec<(gio::File, gio::FileInfo, Kind)>, Error> {
    let mut items = Vec::new();
    let special = [
        (options.home, gio::File::for_path(glib::home_dir()), Kind::Home),
        (options.trash, gio::File::for_uri("trash:///"), Kind::Trash),
    ];
    for (_, file, kind) in special.into_iter().filter(|(shown, ..)| *shown) {
        // The trash is missing when gvfs isn't running; do without it.
        if let Ok(info) = file.query_info(files::ATTRIBUTES, gio::FileQueryInfoFlags::NONE, gio::Cancellable::NONE) {
            items.push((file, info, kind));
        }
    }
    let dir = gio::File::for_path(dir);
    let mut found = Vec::new();
    for info in dir.enumerate_children(files::ATTRIBUTES, gio::FileQueryInfoFlags::NONE, gio::Cancellable::NONE)? {
        let info = info?;
        if !info.is_hidden() && !info.is_backup() {
            found.push(info);
        }
    }
    found.sort_by_cached_key(|info| info.display_name().to_lowercase());
    items.extend(found.into_iter().map(|info| (dir.child(info.name()), info, Kind::File)));
    Ok(items)
}

/// Draws the first of these that works: preview, custom icon, launcher icon, type icon.
fn draw_icon(
    cr: &Context, theme: &IconTheme, info: &gio::FileInfo,
    launcher: Option<&gio_unix::DesktopAppInfo>, size: i32, scale: f64,
) {
    let mut candidates = Vec::new();
    if info.boolean("thumbnail::is-valid") {
        candidates.extend(info.attribute_byte_string("thumbnail::path").map(|path| PathBuf::from(path.as_str())));
    }
    if let Some(uri) = info.attribute_string("metadata::custom-icon") {
        candidates.extend(gio::File::for_uri(&uri).path());
    }
    let pixels = size as f64 * scale;
    for icon in [launcher.and_then(|app| app.icon()), info.icon()].into_iter().flatten() {
        if let Some(icon) = icon.downcast_ref::<gio::FileIcon>() {
            candidates.extend(icon.file().path());
        } else if let Some(icon) = icon.downcast_ref::<gio::ThemedIcon>() {
            candidates.extend(icon.names().iter().find_map(|name| theme.find(name, pixels)));
        }
    }
    candidates.extend(theme.find("text-x-generic", pixels));
    for path in candidates {
        match draw_image(cr, &path, size as f64, pixels) {
            Ok(()) => return,
            Err(error) => eprintln!("deskicons-paint: can't draw {}: {error}", path.display()),
        }
    }
}

fn draw_image(cr: &Context, path: &Path, size: f64, pixels: f64) -> Result<(), Error> {
    if path.extension().is_some_and(|extension| extension == "svg") {
        return svg::draw(cr, path, size);
    }
    let surface = if path.extension().is_some_and(|extension| extension == "png") {
        ImageSurface::create_from_png(&mut File::open(path)?)?
    } else {
        let pixbuf = gdk_pixbuf::Pixbuf::from_file_at_scale(path, pixels as i32, pixels as i32, true)?;
        from_pixbuf(&pixbuf)?
    };
    let (width, height) = (surface.width() as f64, surface.height() as f64);
    let factor = size / width.max(height);
    cr.save()?;
    cr.translate((size - width * factor) / 2.0, (size - height * factor) / 2.0);
    cr.scale(factor, factor);
    cr.set_source_surface(&surface, 0.0, 0.0)?;
    cr.source().set_filter(cairo::Filter::Best);
    cr.paint()?;
    Ok(cr.restore()?)
}

fn from_pixbuf(pixbuf: &gdk_pixbuf::Pixbuf) -> Result<ImageSurface, Error> {
    let (width, height) = (pixbuf.width(), pixbuf.height());
    let mut surface = ImageSurface::create(Format::ARgb32, width, height)?;
    let stride = surface.stride() as usize;
    let (source, channels) = (pixbuf.read_pixel_bytes(), pixbuf.n_channels() as usize);
    {
        let mut data = surface.data()?;
        for y in 0..height as usize {
            for x in 0..width as usize {
                let from = &source[y * pixbuf.rowstride() as usize + x * channels..][..channels];
                let alpha = if channels == 4 { from[3] as u32 } else { 255 };
                let scaled = |value: u8| (value as u32 * alpha + 127) / 255;
                let pixel = alpha << 24 | scaled(from[0]) << 16 | scaled(from[1]) << 8 | scaled(from[2]);
                data[y * stride + x * 4..][..4].copy_from_slice(&pixel.to_ne_bytes());
            }
        }
    }
    Ok(surface)
}

mod svg {
    use super::{Context, Error, Path};
    use std::ffi::{CString, c_char, c_int, c_void};
    use std::os::unix::ffi::OsStrExt;

    #[repr(C)]
    struct Rectangle {
        x: f64,
        y: f64,
        width: f64,
        height: f64,
    }

    #[link(name = "rsvg-2")]
    unsafe extern "C" {
        fn rsvg_handle_new_from_file(filename: *const c_char, error: *mut *mut c_void) -> *mut c_void;
        fn rsvg_handle_render_document(
            handle: *mut c_void, cr: *mut c_void, viewport: *const Rectangle, error: *mut *mut c_void,
        ) -> c_int;
    }

    pub fn draw(cr: &Context, path: &Path, size: f64) -> Result<(), Error> {
        let name = CString::new(path.as_os_str().as_bytes())?;
        let viewport = Rectangle { x: 0.0, y: 0.0, width: size, height: size };
        // SAFETY: all pointers are valid for the calls, and librsvg accepts null
        // for the errors. The handle is a GObject we own, freed once.
        unsafe {
            let handle = rsvg_handle_new_from_file(name.as_ptr(), std::ptr::null_mut());
            if handle.is_null() {
                return Err("not a usable SVG".into());
            }
            let drawn = rsvg_handle_render_document(handle, cr.to_raw_none().cast(), &viewport, std::ptr::null_mut());
            glib::gobject_ffi::g_object_unref(handle.cast());
            if drawn == 0 { Err("can't render SVG".into()) } else { Ok(()) }
        }
    }
}

/// A theme's subfolder, and the smallest and largest size its icons are for.
type Subfolder = (String, f64, f64);

/// Finds icon files, following the freedesktop.org icon theme rules.
struct IconTheme {
    /// Theme folders in order of preference, each with its subfolders and their sizes.
    themes: Vec<(Vec<PathBuf>, Vec<Subfolder>)>,
    bases: Vec<PathBuf>,
}

impl IconTheme {
    fn load(name: &str) -> Self {
        let mut bases = vec![glib::home_dir().join(".icons"), glib::user_data_dir().join("icons")];
        bases.extend(glib::system_data_dirs().into_iter().map(|dir| dir.join("icons")));
        let mut this = Self { themes: Vec::new(), bases };
        let mut queue = std::collections::VecDeque::from([name.to_owned()]);
        let mut seen = Vec::new();
        while let Some(name) = queue.pop_front() {
            if seen.contains(&name) || name == "hicolor" {
                continue;
            }
            queue.extend(this.add(&name));
            seen.push(name);
        }
        for name in ["Adwaita", "hicolor"] {
            if !seen.iter().any(|seen| seen == name) {
                this.add(name);
            }
        }
        this
    }

    /// Adds a theme and returns the ones it inherits from.
    fn add(&mut self, name: &str) -> Vec<String> {
        let folders: Vec<PathBuf> = self.bases.iter().map(|base| base.join(name)).filter(|dir| dir.is_dir()).collect();
        let index = glib::KeyFile::new();
        let loaded = folders
            .iter()
            .any(|dir| index.load_from_file(dir.join("index.theme"), glib::KeyFileFlags::NONE).is_ok());
        if !loaded {
            return Vec::new();
        }
        let list = |key: &str| -> Vec<String> {
            let text = index.string("Icon Theme", key).unwrap_or_default();
            text.split(',').map(str::trim).filter(|item| !item.is_empty()).map(str::to_owned).collect()
        };
        let mut directories = list("Directories");
        directories.extend(list("ScaledDirectories"));
        let sizes = directories
            .into_iter()
            .filter_map(|dir| {
                let number = |key: &str| index.integer(&dir, key).ok().map(f64::from);
                let size = number("Size")?;
                let scale = number("Scale").unwrap_or(1.0);
                let (min, max) = match index.string(&dir, "Type").as_deref() {
                    Ok("Fixed") => (size, size),
                    Ok("Scalable") => (number("MinSize").unwrap_or(size), number("MaxSize").unwrap_or(size)),
                    _ => {
                        let threshold = number("Threshold").unwrap_or(2.0);
                        (size - threshold, size + threshold)
                    }
                };
                Some((dir, min * scale, max * scale))
            })
            .collect();
        self.themes.push((folders, sizes));
        list("Inherits")
    }

    fn find(&self, name: &str, pixels: f64) -> Option<PathBuf> {
        for (folders, sizes) in &self.themes {
            let mut best: Option<(f64, PathBuf)> = None;
            for (dir, min, max) in sizes {
                // How far this folder's icons are from the wanted size; smaller ones
                // look worse when stretched than larger ones do when shrunk.
                let distance = if pixels < *min { min - pixels } else { (pixels - max).max(0.0) * 4.0 };
                if best.as_ref().is_some_and(|(other, _)| *other <= distance) {
                    continue;
                }
                let file = folders.iter().flat_map(|folder| {
                    ["svg", "png"].map(|extension| folder.join(dir).join(format!("{name}.{extension}")))
                });
                if let Some(path) = file.into_iter().find(|path| path.exists()) {
                    best = Some((distance, path));
                }
            }
            if let Some((_, path)) = best {
                return Some(path);
            }
        }
        glib::system_data_dirs()
            .into_iter()
            .flat_map(|dir| ["svg", "png"].map(|extension| dir.join("pixmaps").join(format!("{name}.{extension}"))))
            .find(|path| path.exists())
    }
}

// ---- Menus ----

/// Labels in order; "-" is a separator, and a leading "~" marks a disabled entry.
fn menu(scale: f64, labels: &[&str]) -> Result<(), Error> {
    const MARGIN: i32 = 14;
    const INSET: i32 = 6;
    const ROW: i32 = 32;
    const SEPARATOR: i32 = 13;
    let interface = gio::Settings::new("org.gnome.desktop.interface");
    let dark = interface.string("color-scheme") == "prefer-dark";
    let mut output = Output::new(scale)?;

    let surface = ImageSurface::create(Format::ARgb32, 1, 1)?;
    let measure = Context::new(&surface)?;
    let sizes: Vec<(i32, i32)> =
        labels.iter().map(|label| text_layout(&measure, &interface, label.trim_start_matches('~')).pixel_size()).collect();
    let row = sizes.iter().map(|size| size.1 + 12).max().unwrap_or(ROW).max(ROW);
    let width = sizes.iter().map(|size| size.0).max().unwrap_or(0).max(120) + (INSET + 12) * 2;
    let height = INSET * 2 + labels.iter().map(|label| if *label == "-" { SEPARATOR } else { row }).sum::<i32>();

    let (panel, text) = if dark { (0.21, 1.0) } else { (1.0, 0.0) };
    let picture = output.picture((width + MARGIN * 2, height + MARGIN * 2), |cr| {
        let (x, y, w, h) = (MARGIN as f64, MARGIN as f64, width as f64, height as f64);
        for spread in 1..=10 {
            let spread = spread as f64;
            rounded_rectangle(cr, x - spread, y - spread + 2.0, w + spread * 2.0, h + spread * 2.0, 12.0 + spread);
            cr.set_source_rgba(0.0, 0.0, 0.0, 0.022);
            cr.fill()?;
        }
        rounded_rectangle(cr, x, y, w, h, 12.0);
        cr.set_source_rgb(panel, panel, panel + if dark { 0.01 } else { 0.0 });
        cr.fill()?;
        let mut top = y + INSET as f64;
        for (label, size) in labels.iter().zip(&sizes) {
            if *label == "-" {
                cr.rectangle(x + INSET as f64, top + 6.0, w - INSET as f64 * 2.0, 1.0);
                cr.set_source_rgba(text, text, text, 0.15);
                cr.fill()?;
                top += SEPARATOR as f64;
                continue;
            }
            let enabled = !label.starts_with('~');
            cr.set_source_rgba(text, text, text, if enabled { 0.95 } else { 0.4 });
            cr.move_to(x + (INSET + 12) as f64, top + ((row - size.1) / 2) as f64);
            pangocairo::functions::show_layout(cr, &text_layout(cr, &interface, label.trim_start_matches('~')));
            top += row as f64;
        }
        Ok(())
    })?;
    output.line(Line::Panel { margin: MARGIN, picture });

    let mut y = MARGIN + INSET;
    for label in labels {
        let height = if *label == "-" { SEPARATOR } else { row };
        output.line(Line::Row { y, height });
        y += height;
    }
    let size = (width - INSET * 2, row);
    let highlight = output.picture(size, |cr| {
        rounded_rectangle(cr, 0.0, 0.0, size.0 as f64, size.1 as f64, 7.0);
        cr.set_source_rgba(text, text, text, 0.1);
        Ok(cr.fill()?)
    })?;
    output.line(Line::RowHighlight(highlight));
    output.finish();
    Ok(())
}

// ---- Saving positions ----

/// Arguments: "X,Y" and "WIDTH,HEIGHT" of the work area, then URI and two fractions per icon.
fn save(origin: &str, area: &str, positions: &[&str]) -> Result<(), Error> {
    let pair = |text: &str| -> Option<(f64, f64)> {
        let (a, b) = text.split_once(',')?;
        Some((a.parse().ok()?, b.parse().ok()?))
    };
    let origin = pair(origin).ok_or("bad origin")?;
    let area = pair(area).ok_or("bad area")?;
    for position in positions.as_chunks::<3>().0 {
        let at = (position[1].parse()?, position[2].parse()?);
        if let Err(error) = files::save_position(&gio::File::for_uri(position[0]), origin, area, at) {
            eprintln!("deskicons-paint: can't save the position of {}: {error}", position[0]);
        }
    }
    Ok(())
}
