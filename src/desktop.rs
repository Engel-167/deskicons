//! What the desktop does: icons, selection, menus, drag and drop, clipboard.

use crate::grid::{Grid, Slot};
use crate::keymap::{Letters, QWERTY};
use crate::wayland::{Fit, Globals, Image, Layer, OfferData};
use crate::wire::{self, Kind, Line, Picture};
use crate::{Changes, Job, Options, Task};
use std::collections::HashSet;
use std::io::Write;
use std::os::fd::{AsFd, OwnedFd};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use wayland_client::Connection;
use wayland_client::protocol::{wl_data_device_manager::DndAction, wl_data_offer::WlDataOffer, wl_data_source::WlDataSource, wl_surface::WlSurface};
use wayland_protocols::xdg::activation::v1::client::xdg_activation_token_v1::XdgActivationTokenV1;
use wayland_protocols::xdg::shell::client::{xdg_popup::XdgPopup, xdg_surface::XdgSurface};

const COPIED_FILES: &str = "x-special/gnome-copied-files";
const URI_LIST: &str = "text/uri-list";
const PLAIN_TEXT: &str = "text/plain;charset=utf-8";
const DOUBLE_CLICK: u32 = 400;
const DRAG_DISTANCE: f64 = 8.0;

pub struct Item {
    kind: Kind,
    uri: String,
    /// Position as fractions of the work area; none until first placed.
    at: Option<(f64, f64)>,
    slot: Slot,
    lines: usize,
    selected: bool,
    highlight: Option<(Look, Layer)>,
    layer: Layer,
    image: Image,
}

#[derive(Clone, Copy, PartialEq)]
enum Look {
    Hover,
    Selected,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Action {
    NewFolder,
    Paste,
    SelectAll,
    OpenDesktop,
    Terminal,
    Background,
    Display,
    Open,
    OpenWith,
    Trust,
    Cut,
    Copy,
    Rename,
    Trash,
    EmptyTrash,
    Show,
    Properties,
}

/// A menu that is being drawn.
struct MenuRequest {
    at: (f64, f64),
    serial: u32,
    /// None for separators and disabled entries.
    actions: Vec<Option<Action>>,
}

pub struct Menu {
    at: (f64, f64),
    rows: Vec<(i32, i32, Option<Action>)>,
    current: Option<usize>,
    /// Where the pointer first was on the menu. Until it moves, the menu may
    /// just have opened under it, and letting go of the button chooses nothing.
    entered: Option<(f64, f64)>,
    armed: bool,
    highlight: Image,
    marker: Option<Layer>,
    image: Image,
    fit: Option<Fit>,
    // Destroyed in this order, as the protocol demands.
    pub popup: XdgPopup,
    pub xdg_surface: XdgSurface,
    pub surface: WlSurface,
}

impl Drop for Menu {
    fn drop(&mut self) {
        self.marker = None;
        self.fit = None;
        self.popup.destroy();
        self.xdg_surface.destroy();
        self.surface.destroy();
    }
}

struct Press {
    at: (f64, f64),
    item: Option<usize>,
    serial: u32,
    /// What was selected before a selection box was started.
    before: Vec<usize>,
}

/// Files offered to other apps, through the clipboard or a drag.
pub struct Offered {
    source: WlDataSource,
    uris: Vec<String>,
    cut: bool,
}

impl Drop for Offered {
    fn drop(&mut self) {
        self.source.destroy();
    }
}

pub struct Desktop {
    pub wl: Globals,
    connection: Connection,
    dir: PathBuf,
    origin: (i32, i32),
    grid: Grid,
    pub scale: f64,
    accent: [u8; 3],
    items: Vec<Item>,
    /// Backgrounds by lines of text: hovered and selected.
    highlights: Vec<(Image, Image)>,
    hovered: Option<usize>,
    /// The main surface needs a commit for changes to show.
    pub dirty: bool,
    pub closed: bool,

    pub pointer: (f64, f64),
    pub pointer_on_menu: bool,
    press: Option<Press>,
    last_click: Option<(u32, usize)>,
    band: Vec<Layer>,
    pub letters: Letters,
    pub modifiers: u32,
    pub serial: u32,

    request: Option<MenuRequest>,
    pub menu: Option<Menu>,

    pub selection_offer: Option<WlDataOffer>,
    pub drag_offer: Option<WlDataOffer>,
    clipboard: Option<Offered>,
    drag: Option<Offered>,
    drag_icon: Option<(WlSurface, Fit)>,
    /// Where a drag of our own icons started.
    dragging: Option<(f64, f64)>,
    /// Where new files should appear, and until when.
    new_at: Option<((f64, f64), Option<Instant>)>,
    renamed: Vec<(Vec<u8>, Vec<u8>)>,

    pub jobs: Vec<Job>,
    pub reload_at: Option<Instant>,
    loading: bool,
    /// Commands waiting for permission to bring a window to the front.
    launches: Vec<(XdgActivationTokenV1, Vec<String>)>,
}

impl Desktop {
    pub fn new(connection: Connection, wl: Globals, options: Options) -> Self {
        let [x, y, width, height] = options.area;
        Self {
            wl,
            connection,
            dir: options.dir,
            origin: (x, y),
            grid: Grid::new(width, height, (120, 106)),
            scale: 1.0,
            accent: [0x35, 0x84, 0xe4],
            items: Vec::new(),
            highlights: Vec::new(),
            hovered: None,
            dirty: false,
            closed: false,
            pointer: (-1.0, -1.0),
            pointer_on_menu: false,
            press: None,
            last_click: None,
            band: Vec::new(),
            letters: QWERTY,
            modifiers: 0,
            serial: 0,
            request: None,
            menu: None,
            selection_offer: None,
            drag_offer: None,
            clipboard: None,
            drag: None,
            drag_icon: None,
            dragging: None,
            new_at: None,
            renamed: Vec::new(),
            jobs: Vec::new(),
            reload_at: Some(Instant::now()),
            loading: false,
            launches: Vec::new(),
        }
    }

    pub fn size(&self) -> (i32, i32) {
        (self.grid.width, self.grid.height)
    }

    pub fn resize(&mut self, width: i32, height: i32) {
        if (width, height) != self.size() {
            self.grid = Grid::new(width, height, self.grid.cell);
            self.arrange();
        }
    }

    // ---- Loading ----

    /// Groups bursts of changes into one reload.
    pub fn reload_soon(&mut self) {
        self.reload_at.get_or_insert(Instant::now() + Duration::from_millis(150));
    }

    pub fn files_changed(&mut self, changes: Changes) {
        if changes.any {
            self.renamed.extend(changes.renamed);
            self.reload_soon();
        }
    }

    pub fn reload(&mut self) {
        // A reload that is due stays due while another one runs.
        if self.loading || self.reload_at.is_none_or(|at| at > Instant::now()) {
            return;
        }
        self.reload_at = None;
        let dir = self.dir.to_string_lossy().into_owned();
        self.loading = self.paint(vec!["icons".into(), self.scale.to_string(), dir], Task::Icons);
    }

    /// When to wake up without any event.
    pub fn next_wake(&self) -> Option<Instant> {
        self.reload_at.filter(|_| !self.loading)
    }

    fn paint(&mut self, args: Vec<String>, task: fn(OwnedFd) -> Task) -> bool {
        let job = crate::shared_memory()
            .and_then(|memory| Ok((memory.try_clone()?, memory)))
            .and_then(|(copy, memory)| crate::start("deskicons-paint", &args, Some(copy), None, task(memory)));
        match job {
            Ok(job) => {
                self.jobs.push(job);
                true
            }
            Err(error) => {
                eprintln!("deskicons: can't run deskicons-paint: {error}");
                false
            }
        }
    }

    pub fn job_done(&mut self, job: Job) {
        let (task, status, text) = job.finish();
        match task {
            Task::Icons(memory) => {
                self.loading = false;
                if status == 0 {
                    self.show_icons(memory, &text);
                }
            }
            Task::Menu(memory) if status == 0 => self.show_menu(memory, &text),
            Task::Menu(_) => self.request = None,
            Task::Paste if status == 10 => {
                // The cut files have moved, so they can't be pasted again.
                self.wl.data_device.set_selection(None, self.serial);
                self.clipboard = None;
            }
            Task::Paste | Task::Other => {}
            Task::Drop(offer) => {
                offer.finish();
                offer.destroy();
            }
        }
        if let Some((_, until @ None)) = &mut self.new_at
            && self.jobs.iter().all(|job| matches!(job.task, Task::Icons(_) | Task::Menu(_))) {
                *until = Some(Instant::now() + Duration::from_secs(2));
            }
        crate::trim_heap();
    }

    fn show_icons(&mut self, memory: OwnedFd, text: &str) {
        let lines: Vec<Line> = text.lines().filter_map(wire::parse).collect();
        let Some(pool) = self.wl.pool(&memory) else { return };
        let mut old = std::mem::take(&mut self.items);
        let old_highlights = std::mem::take(&mut self.highlights);
        let renamed = std::mem::take(&mut self.renamed);
        self.hovered = None;
        self.press = None;
        self.last_click = None;
        for line in lines {
            match line {
                Line::Cell(width, height) => {
                    self.grid = Grid::new(self.grid.width, self.grid.height, (width.max(1), height.max(1)));
                }
                Line::Accent(accent) => self.accent = accent,
                Line::Highlight { hover, selected, .. } => {
                    self.highlights.push((self.wl.image(&pool, hover), self.wl.image(&pool, selected)));
                }
                Line::Item { kind, uri, saved, lines, picture } => {
                    let name = file_name(&uri);
                    // Our own idea of where an icon is comes first: saving it
                    // may not be finished yet.
                    let before = old.iter().find(|item| item.uri == uri).or_else(|| {
                        let (from, _) = renamed.iter().rev().find(|(_, to)| *to == name)?;
                        old.iter().find(|item| item.kind != Kind::Home && file_name(&item.uri) == *from)
                    });
                    let moved = before.is_some_and(|item| item.uri != uri);
                    let at = before.and_then(|item| item.at).or(saved);
                    let selected = before.is_some_and(|item| item.selected);
                    if moved && let Some(at) = at {
                        self.save_positions(vec![(uri.clone(), at)]);
                    }
                    let layer = self.wl.layer(&self.wl.surface);
                    let image = self.wl.image(&pool, picture);
                    layer.show(&image);
                    self.items.push(Item {
                        kind, uri, at, slot: (0, 0), lines: lines.clamp(1, 2), selected, highlight: None, layer, image,
                    });
                }
                _ => {}
            }
        }
        pool.destroy();
        self.arrange();
        self.hovered = if self.pointer_on_menu { None } else { self.item_at(self.pointer) };
        self.update_highlights();
        // Show the new icons before removing the old ones, so nothing flickers.
        self.wl.surface.commit();
        old.clear();
        drop(old_highlights);
    }

    // ---- Layout ----

    /// Puts every icon in a slot: known positions first, then new icons.
    fn arrange(&mut self) {
        let grid = self.grid;
        let mut taken = HashSet::new();
        for item in &mut self.items {
            if let Some((x, y)) = item.at {
                item.slot = grid.nearest_free(x * grid.width as f64, y * grid.height as f64, &taken);
                taken.insert(item.slot);
            }
        }
        let new_at = self.new_at.filter(|(_, until)| until.is_none_or(|until| until > Instant::now()));
        let mut save = Vec::new();
        for item in self.items.iter_mut().filter(|item| item.at.is_none()) {
            item.slot = match new_at {
                Some(((x, y), _)) => grid.nearest_free(x, y, &taken),
                None => grid.first_free(&taken),
            };
            taken.insert(item.slot);
            // Remember it, so icons don't shift when another one goes away.
            let at = grid.fractions(item.slot);
            item.at = Some(at);
            save.push((item.uri.clone(), at));
        }
        if !save.is_empty() {
            self.new_at = None;
            self.save_positions(save);
        }
        self.place();
    }

    fn place(&mut self) {
        for index in 0..self.items.len() {
            let (x, y, ..) = self.bounds(index);
            let item = &self.items[index];
            item.layer.move_to(x, y);
            if let Some((_, layer)) = &item.highlight {
                layer.move_to(x, y);
            }
        }
        self.dirty = true;
    }

    fn save_positions(&mut self, positions: Vec<(String, (f64, f64))>) {
        // Not too many for one command line.
        for some in positions.chunks(200) {
            let mut args = vec![
                "save".into(),
                format!("{},{}", self.origin.0, self.origin.1),
                format!("{},{}", self.grid.width, self.grid.height),
            ];
            for (uri, (x, y)) in some {
                args.extend([uri.clone(), x.to_string(), y.to_string()]);
            }
            self.start("deskicons-paint", args, None, None, Task::Other);
        }
    }

    fn start(&mut self, program: &str, args: Vec<String>, input: Option<OwnedFd>, token: Option<&str>, task: Task) {
        match crate::start(program, &args, input, token, task) {
            Ok(job) => self.jobs.push(job),
            Err(error) => eprintln!("deskicons: can't run {program}: {error}"),
        }
    }

    /// An icon's x, y, width and height.
    fn bounds(&self, index: usize) -> (i32, i32, i32, i32) {
        let item = &self.items[index];
        let (x, y) = self.grid.position(item.slot);
        let (width, height) = item.image.size;
        let next = self.grid.position((item.slot.0 + 1, 0)).0;
        (x + ((next - x - width) / 2).max(0), y, width, height)
    }

    fn item_at(&self, (x, y): (f64, f64)) -> Option<usize> {
        (0..self.items.len()).find(|index| {
            let (left, top, width, height) = self.bounds(*index);
            x >= left as f64 && y >= top as f64 && x < (left + width) as f64 && y < (top + height) as f64
        })
    }

    // ---- Selection ----

    fn selection(&self) -> impl Iterator<Item = &Item> {
        self.items.iter().filter(|item| item.selected)
    }

    /// The selected files, without Home and Trash, which can't be moved or deleted.
    fn selected_files(&self) -> Vec<String> {
        self.selection().filter(|item| !item.is_special()).map(|item| item.uri.clone()).collect()
    }

    fn select_only(&mut self, only: Option<usize>) {
        for (index, item) in self.items.iter_mut().enumerate() {
            item.selected = only == Some(index);
        }
        self.update_highlights();
    }

    fn update_highlights(&mut self) {
        for index in 0..self.items.len() {
            let item = &self.items[index];
            let look = match (item.selected, self.hovered == Some(index)) {
                (true, _) => Some(Look::Selected),
                (_, true) => Some(Look::Hover),
                _ => None,
            };
            if item.highlight.as_ref().map(|(look, _)| *look) == look {
                continue;
            }
            let highlight = look.and_then(|look| {
                let (hover, selected) = self.highlights.get(item.lines - 1)?;
                let layer = self.wl.layer(&self.wl.surface);
                layer.below(&item.layer);
                let (x, y, ..) = self.bounds(index);
                layer.move_to(x, y);
                layer.show(if look == Look::Selected { selected } else { hover });
                Some((look, layer))
            });
            self.items[index].highlight = highlight;
            self.dirty = true;
        }
    }

    // ---- Pointer ----

    fn extending(&self) -> bool {
        const SHIFT: u32 = 1;
        const CONTROL: u32 = 4;
        self.modifiers & (SHIFT | CONTROL) != 0
    }

    pub fn pointer_moved(&mut self) {
        if self.pointer_on_menu {
            let Some(menu) = &mut self.menu else { return };
            let from = *menu.entered.get_or_insert(self.pointer);
            menu.armed |= (self.pointer.0 - from.0).hypot(self.pointer.1 - from.1) > 3.0;
            let row = menu.row_at(self.pointer);
            self.mark_row(row);
            return;
        }
        let hovered = self.item_at(self.pointer);
        if hovered != self.hovered {
            self.hovered = hovered;
            self.update_highlights();
        }
        let Some(press) = &self.press else { return };
        let (dx, dy) = (self.pointer.0 - press.at.0, self.pointer.1 - press.at.1);
        if self.band.is_empty() && dx.hypot(dy) < DRAG_DISTANCE {
            return;
        }
        if press.item.is_some() { self.start_drag() } else { self.stretch_band() }
    }

    pub fn pointer_left(&mut self) {
        self.pointer = (-1.0, -1.0);
        if self.pointer_on_menu {
            self.pointer_on_menu = false;
            self.mark_row(None);
        } else if self.hovered.take().is_some() {
            self.update_highlights();
        }
    }

    pub fn pressed(&mut self, right: bool, time: u32, serial: u32) {
        if self.pointer_on_menu {
            if let Some(menu) = &mut self.menu {
                menu.armed = true;
            }
            return;
        }
        self.request = None;
        if self.menu.take().is_some() && !right {
            return;
        }
        let item = self.item_at(self.pointer);
        let extend = self.extending();
        if !right && !extend && let Some(index) = item {
            let double = self.last_click.take().is_some_and(|(at, last)| last == index && time.wrapping_sub(at) < DOUBLE_CLICK);
            if double {
                self.press = None;
                self.select_only(item);
                self.perform(Action::Open);
                return;
            }
            self.last_click = Some((time, index));
        }
        if extend && !right {
            if let Some(index) = item {
                self.items[index].selected ^= true;
                self.update_highlights();
            }
        } else if !item.is_some_and(|index| self.items[index].selected) {
            // Pressing on a selected icon may start dragging them all.
            self.select_only(item);
        }
        if right {
            self.request_menu(item, serial);
        } else {
            let before = (0..self.items.len()).filter(|index| self.items[*index].selected).collect();
            self.press = Some(Press { at: self.pointer, item, serial, before });
        }
    }

    pub fn released(&mut self, right: bool) {
        if self.pointer_on_menu {
            let chosen = self.menu.as_ref().filter(|menu| menu.armed).and_then(|menu| menu.rows[menu.row_at(self.pointer)?].2);
            if let Some(action) = chosen {
                self.choose(action);
            }
            return;
        }
        if right {
            return;
        }
        if let Some(press) = self.press.take() {
            if !self.band.is_empty() {
                self.band.clear();
                self.dirty = true;
            } else if press.item.is_some() && !self.extending() {
                self.select_only(press.item);
            }
        }
    }

    fn stretch_band(&mut self) {
        let Some(press) = &self.press else { return };
        let limit = |value: f64, max: i32| value.clamp(0.0, max as f64) as i32;
        let (x1, x2) = (limit(press.at.0, self.grid.width), limit(self.pointer.0, self.grid.width));
        let (y1, y2) = (limit(press.at.1, self.grid.height), limit(self.pointer.1, self.grid.height));
        let (x, y, width, height) = (x1.min(x2), y1.min(y2), (x1 - x2).abs().max(1), (y1 - y2).abs().max(1));

        let touched: Vec<bool> = (0..self.items.len())
            .map(|index| {
                let (left, top, w, h) = self.bounds(index);
                press.before.contains(&index) || (left < x + width && x < left + w && top < y + height && y < top + h)
            })
            .collect();
        if self.band.is_empty() {
            // The inside and four edges, each a stretched pixel.
            for edge in 0..5 {
                let layer = self.wl.layer(&self.wl.surface);
                layer.show_dot(&self.wl.dot(self.accent, if edge == 0 { 0.25 } else { 0.8 }));
                self.band.push(layer);
            }
        }
        let parts = [
            (x, y, width, height),
            (x, y, width, 1),
            (x, y + height - 1, width, 1),
            (x, y, 1, height),
            (x + width - 1, y, 1, height),
        ];
        for (layer, (x, y, width, height)) in self.band.iter().zip(parts) {
            layer.move_to(x, y);
            layer.stretch(width, height);
        }
        for (item, touched) in self.items.iter_mut().zip(touched) {
            item.selected = touched;
        }
        self.update_highlights();
        self.dirty = true;
    }

    // ---- Keyboard ----

    pub fn key(&mut self, key: u32, serial: u32) {
        const ESCAPE: u32 = 1;
        const ENTER: [u32; 2] = [28, 96];
        const DELETE: [u32; 2] = [111, 83];
        const F2: u32 = 60;
        const UP: u32 = 103;
        const LEFT: u32 = 105;
        const RIGHT: u32 = 106;
        const DOWN: u32 = 108;
        self.serial = serial;
        if self.menu.is_some() {
            match key {
                ESCAPE => self.menu = None,
                UP => self.step_row(-1),
                DOWN => self.step_row(1),
                key if ENTER.contains(&key) => {
                    let chosen = self.menu.as_ref().and_then(|menu| menu.rows[menu.current?].2);
                    if let Some(action) = chosen {
                        self.choose(action);
                    }
                }
                _ => {}
            }
            return;
        }
        let (control, shift) = (self.modifiers & 4 != 0, self.modifiers & 1 != 0);
        self.new_at = None;
        match key {
            key if control && key == self.letters.c => self.perform(Action::Copy),
            key if control && key == self.letters.x => self.perform(Action::Cut),
            key if control && key == self.letters.v => self.perform(Action::Paste),
            key if control && key == self.letters.a => self.perform(Action::SelectAll),
            key if control && shift && key == self.letters.n => self.perform(Action::NewFolder),
            key if ENTER.contains(&key) => self.perform(Action::Open),
            key if DELETE.contains(&key) => self.perform(Action::Trash),
            F2 => self.perform(Action::Rename),
            ESCAPE => self.select_only(None),
            LEFT => self.move_selection(-1, 0),
            RIGHT => self.move_selection(1, 0),
            UP => self.move_selection(0, -1),
            DOWN => self.move_selection(0, 1),
            _ => {}
        }
    }

    /// Selects the closest icon in a direction.
    fn move_selection(&mut self, dx: i32, dy: i32) {
        let slots = || self.items.iter().map(|item| item.slot).enumerate();
        let next = match self.selection().next().map(|item| item.slot) {
            None => slots().min_by_key(|(_, slot)| *slot),
            Some((column, row)) => slots()
                .filter(|(_, (c, r))| (c - column) * dx + (r - row) * dy > 0)
                .min_by_key(|(_, (c, r))| {
                    let along = (c - column) * dx + (r - row) * dy;
                    along + 3 * (((c - column) * dy).abs() + ((r - row) * dx).abs())
                }),
        };
        if let Some((index, _)) = next {
            self.select_only(Some(index));
        }
    }

    // ---- Menus ----

    fn request_menu(&mut self, item: Option<usize>, serial: u32) {
        use Action::*;
        let mut entries: Vec<(&str, Option<Action>)> = Vec::new();
        const LINE: (&str, Option<Action>) = ("-", None);
        match item.map(|index| self.items[index].kind) {
            None => {
                let can_paste = self.selection_offer.as_ref().is_some_and(|offer| files_format(offer).is_some());
                entries.extend([
                    ("New Folder…", Some(NewFolder)),
                    if can_paste { ("Paste", Some(Paste)) } else { ("~Paste", None) },
                    ("Select All", Some(SelectAll)),
                    LINE,
                    ("Open Desktop in Files", Some(OpenDesktop)),
                    ("Open in Terminal", Some(Terminal)),
                    LINE,
                    ("Change Background…", Some(Background)),
                    ("Display Settings", Some(Display)),
                ]);
            }
            Some(kind) => {
                let single = self.selection().count() == 1;
                entries.push(("Open", Some(Open)));
                if single && matches!(kind, Kind::File | Kind::UntrustedLauncher) {
                    entries.push(("Open With…", Some(OpenWith)));
                }
                if single && kind == Kind::UntrustedLauncher {
                    entries.extend([LINE, ("Allow Launching", Some(Trust))]);
                }
                if self.selection().any(|item| !item.is_special()) {
                    entries.extend([LINE, ("Cut", Some(Cut)), ("Copy", Some(Copy)), LINE]);
                    if single {
                        entries.push(("Rename…", Some(Rename)));
                    }
                    entries.push(("Move to Trash", Some(Trash)));
                }
                if single && kind == Kind::Trash {
                    entries.extend([LINE, ("Empty Trash…", Some(EmptyTrash))]);
                } else {
                    entries.extend([LINE, ("Show in Files", Some(Show)), ("Properties", Some(Properties))]);
                }
            }
        }
        let mut args = vec!["menu".to_owned(), self.scale.to_string()];
        args.extend(entries.iter().map(|(label, _)| (*label).to_owned()));
        self.request = Some(MenuRequest {
            at: self.pointer,
            serial,
            actions: entries.into_iter().map(|(_, action)| action).collect(),
        });
        self.paint(args, Task::Menu);
    }

    fn show_menu(&mut self, memory: OwnedFd, text: &str) {
        let Some(request) = self.request.take() else { return };
        let Some(pool) = self.wl.pool(&memory) else { return };
        let mut panel: Option<(i32, Picture)> = None;
        let mut marker = None;
        let mut rows = Vec::new();
        for line in text.lines().filter_map(wire::parse) {
            match line {
                Line::Panel { margin, picture } => panel = Some((margin, picture)),
                Line::Row { y, height } => rows.push((y, height)),
                Line::RowHighlight(picture) => marker = Some(picture),
                _ => {}
            }
        }
        if let (Some((margin, picture)), Some(marker)) = (panel, marker) {
            // Rows belong to the request they were drawn for.
            if rows.len() == request.actions.len() {
                let (popup, xdg_surface, surface) = self.wl.popup(request.at, picture.size, margin, request.serial);
                self.menu = Some(Menu {
                    at: request.at,
                    rows: rows.into_iter().zip(request.actions).map(|((y, height), action)| (y, height, action)).collect(),
                    current: None,
                    entered: None,
                    armed: false,
                    highlight: self.wl.image(&pool, marker),
                    marker: None,
                    image: self.wl.image(&pool, picture),
                    fit: None,
                    popup,
                    xdg_surface,
                    surface,
                });
            }
        }
        pool.destroy();
    }

    /// The compositor has placed the menu: fill it.
    pub fn menu_ready(&mut self) {
        if let Some(menu) = &mut self.menu {
            // A surface can only have one, so the old one goes first.
            menu.fit = None;
            menu.fit = Some(menu.image.attach_at(&menu.surface, (0, 0), &self.wl));
            menu.surface.commit();
        }
    }

    fn mark_row(&mut self, row: Option<usize>) {
        let Some(menu) = &mut self.menu else { return };
        let row = row.filter(|row| menu.rows[*row].2.is_some());
        if menu.current == row {
            return;
        }
        menu.current = row;
        match row {
            Some(row) => {
                let marker = menu.marker.get_or_insert_with(|| {
                    let layer = self.wl.layer(&menu.surface);
                    layer.show(&menu.highlight);
                    layer
                });
                marker.move_to((menu.image.size.0 - menu.highlight.size.0) / 2, menu.rows[row].0);
            }
            None => menu.marker = None,
        }
        menu.surface.commit();
    }

    fn step_row(&mut self, step: isize) {
        let Some(menu) = &self.menu else { return };
        let count = menu.rows.len() as isize;
        let start = menu.current.map_or(if step > 0 { -1 } else { count }, |row| row as isize);
        let row = (1..=count)
            .map(|n| (start + n * step).rem_euclid(count) as usize)
            .find(|row| menu.rows[*row].2.is_some());
        self.mark_row(row);
    }

    fn choose(&mut self, action: Action) {
        let at = self.menu.take().map(|menu| menu.at);
        self.pointer_on_menu = false;
        self.new_at = at.filter(|_| matches!(action, Action::NewFolder | Action::Paste)).map(|at| (at, None));
        self.perform(action);
    }

    // ---- Actions ----

    fn perform(&mut self, action: Action) {
        let dir = self.dir.to_string_lossy().into_owned();
        let selected: Vec<String> = self.selection().map(|item| item.uri.clone()).collect();
        let files = self.selected_files();
        let command = |name: &str, args: Vec<String>| std::iter::once(name.to_owned()).chain(args).collect::<Vec<_>>();
        match action {
            Action::NewFolder => self.launch(command("new-folder", vec![dir])),
            Action::Paste => self.paste(dir),
            Action::SelectAll => {
                self.items.iter_mut().for_each(|item| item.selected = true);
                self.update_highlights();
            }
            Action::OpenDesktop => self.launch(vec!["open".into(), uri_from_path(&dir)]),
            Action::Terminal => self.launch(command("terminal", vec![dir])),
            Action::Background => self.launch(vec!["settings".into(), "background".into()]),
            Action::Display => self.launch(vec!["settings".into(), "display".into()]),
            Action::EmptyTrash => self.launch(vec!["empty-trash".into()]),
            _ if selected.is_empty() => {}
            Action::Open => self.launch(command("open", selected)),
            Action::Show => self.launch(command("show", selected)),
            Action::Properties => self.launch(command("properties", selected)),
            _ if files.is_empty() => {}
            Action::Cut => self.copy(files, true),
            Action::Copy => self.copy(files, false),
            Action::Trash => self.launch(command("trash", files)),
            Action::OpenWith | Action::Trust | Action::Rename if files.len() == 1 => {
                let name = match action {
                    Action::OpenWith => "open-with",
                    Action::Trust => "trust",
                    _ => "rename",
                };
                self.launch(command(name, files));
            }
            Action::OpenWith | Action::Trust | Action::Rename => {}
        }
    }

    /// Runs `deskicons-ui`, once the compositor lets its window come to the front.
    fn launch(&mut self, args: Vec<String>) {
        match self.wl.request_token(self.serial) {
            Some(token) => self.launches.push((token, args)),
            None => self.start("deskicons-ui", args, None, None, Task::Other),
        }
    }

    pub fn token_ready(&mut self, token: &XdgActivationTokenV1, text: &str) {
        if let Some(index) = self.launches.iter().position(|(waiting, _)| waiting == token) {
            let (token, args) = self.launches.swap_remove(index);
            token.destroy();
            self.start("deskicons-ui", args, None, Some(text), Task::Other);
        }
    }

    // ---- Clipboard and drag and drop ----

    fn offer(&self, uris: Vec<String>, cut: bool, drag: bool) -> Offered {
        let source = self.wl.new_source();
        if !drag {
            source.offer(COPIED_FILES.into());
        }
        source.offer(URI_LIST.into());
        source.offer(PLAIN_TEXT.into());
        Offered { source, uris, cut }
    }

    fn copy(&mut self, files: Vec<String>, cut: bool) {
        let offered = self.offer(files, cut, false);
        self.wl.data_device.set_selection(Some(&offered.source), self.serial);
        self.clipboard = Some(offered);
    }

    /// Another app reads what we offered.
    pub fn send(&mut self, source: &WlDataSource, format: &str, fd: OwnedFd) {
        let Some(offered) = [&self.clipboard, &self.drag].into_iter().flatten().find(|o| o.source == *source) else { return };
        let text = match format {
            COPIED_FILES => format!("{}\n{}", if offered.cut { "cut" } else { "copy" }, offered.uris.join("\n")),
            URI_LIST => offered.uris.iter().map(|uri| format!("{uri}\r\n")).collect(),
            _ => {
                let paths: Vec<_> = offered
                    .uris
                    .iter()
                    .map(|uri| uri.strip_prefix("file://").map_or(uri.clone(), |path| String::from_utf8_lossy(&decode(path)).into()))
                    .collect();
                paths.join("\n")
            }
        };
        let mut file = std::fs::File::from(fd);
        // The reader may have gone away; that's its business.
        if text.len() < 60_000 {
            file.write_all(text.as_bytes()).ok(); // fits in the pipe, so doesn't block
        } else {
            std::thread::spawn(move || file.write_all(text.as_bytes()).ok());
        }
    }

    pub fn source_gone(&mut self, source: &WlDataSource) {
        self.clipboard.take_if(|offered| offered.source == *source);
        if self.drag.take_if(|offered| offered.source == *source).is_some() {
            self.dragging = None;
        }
        self.end_drag_icon();
    }

    fn end_drag_icon(&mut self) {
        if let Some((surface, fit)) = self.drag_icon.take() {
            drop(fit);
            surface.destroy();
        }
    }

    fn receive(&self, offer: &WlDataOffer, format: &str) -> std::io::Result<OwnedFd> {
        let (reader, writer) = std::io::pipe()?;
        offer.receive(format.into(), writer.as_fd());
        self.connection.flush().ok();
        Ok(reader.into())
    }

    fn paste(&mut self, dir: String) {
        let Some(offer) = &self.selection_offer else { return };
        let Some(format) = files_format(offer) else { return };
        // The helper reads straight from the other app.
        if let Ok(input) = self.receive(offer, format) {
            self.start("deskicons-ui", vec!["paste".into(), dir], Some(input), None, Task::Paste);
        }
    }

    fn start_drag(&mut self) {
        let Some(press) = self.press.take() else { return };
        let Some(index) = press.item else { return };
        if !self.items[index].selected {
            self.select_only(Some(index));
        }
        let uris: Vec<String> = self.selection().map(|item| item.uri.clone()).collect();
        let offered = self.offer(uris, false, true);
        // Other apps must never be told to move the Home folder.
        let special = self.selection().any(Item::is_special);
        offered.source.set_actions(if special { DndAction::Copy } else { DndAction::Copy | DndAction::Move });

        self.end_drag_icon();
        let icon = self.wl.new_surface();
        self.wl.data_device.start_drag(Some(&offered.source), &self.wl.surface, Some(&icon), press.serial);
        let (x, y, ..) = self.bounds(index);
        let hold = (press.at.0 as i32 - x, press.at.1 as i32 - y);
        let fit = self.items[index].image.attach_at(&icon, hold, &self.wl);
        icon.commit();
        self.drag_icon = Some((icon, fit));
        self.drag = Some(offered);
        self.dragging = Some(press.at);
        self.last_click = None;
    }

    pub fn drag_entered(&mut self, offer: Option<WlDataOffer>, serial: u32) {
        self.drag_left();
        if let Some(offer) = &offer {
            let format = files_format(offer);
            offer.accept(serial, format.map(str::to_owned));
            if format.is_some() {
                offer.set_actions(DndAction::Copy | DndAction::Move, DndAction::Move);
            }
        }
        self.drag_offer = offer;
    }

    pub fn drag_left(&mut self) {
        if let Some(offer) = self.drag_offer.take() {
            offer.destroy();
        }
    }

    pub fn dropped(&mut self) {
        let own = self.dragging.take();
        let Some(offer) = self.drag_offer.take() else { return };
        let target = self
            .item_at(self.pointer)
            .map(|index| &self.items[index])
            .filter(|item| matches!(item.kind, Kind::Folder | Kind::Home | Kind::Trash))
            .filter(|item| own.is_none() || !item.selected)
            .map(|item| item.uri.clone());
        if let (Some(start), None) = (own, &target) {
            offer.finish();
            offer.destroy();
            self.move_icons(self.pointer.0 - start.0, self.pointer.1 - start.1);
            return;
        }
        let special = own.is_some() && self.selection().any(Item::is_special);
        let input = files_format(&offer).filter(|_| !special).and_then(|format| self.receive(&offer, format).ok());
        let Some(input) = input else {
            offer.destroy();
            return;
        };
        if target.is_none() {
            self.new_at = Some((self.pointer, None));
        }
        let copy = offer_data(&offer).copy.load(std::sync::atomic::Ordering::Relaxed);
        let target = target.unwrap_or_else(|| self.dir.to_string_lossy().into_owned());
        let args = vec!["drop".into(), if copy { "copy" } else { "move" }.into(), target];
        self.start("deskicons-ui", args, Some(input), None, Task::Drop(offer));
    }

    fn move_icons(&mut self, dx: f64, dy: f64) {
        let grid = self.grid;
        let mut taken: HashSet<Slot> = self.items.iter().filter(|item| !item.selected).map(|item| item.slot).collect();
        let mut save = Vec::new();
        for item in self.items.iter_mut().filter(|item| item.selected) {
            let (x, y) = grid.position(item.slot);
            item.slot = grid.nearest_free(x as f64 + dx, y as f64 + dy, &taken);
            taken.insert(item.slot);
            let at = grid.fractions(item.slot);
            item.at = Some(at);
            save.push((item.uri.clone(), at));
        }
        self.place();
        self.save_positions(save);
    }
}

impl Item {
    fn is_special(&self) -> bool {
        matches!(self.kind, Kind::Home | Kind::Trash)
    }
}

impl Menu {
    fn row_at(&self, (x, y): (f64, f64)) -> Option<usize> {
        let left = (self.image.size.0 - self.highlight.size.0) / 2;
        if x < left as f64 || x >= (left + self.highlight.size.0) as f64 {
            return None;
        }
        self.rows.iter().position(|(top, height, _)| y >= *top as f64 && y < (top + height) as f64)
    }
}

fn offer_data(offer: &WlDataOffer) -> &OfferData {
    use wayland_client::Proxy;
    offer.data().expect("set for every offer")
}

/// The format to read files in, if the offer has any.
fn files_format(offer: &WlDataOffer) -> Option<&'static str> {
    let formats = offer_data(offer).formats.lock().expect("never poisoned");
    [COPIED_FILES, URI_LIST].into_iter().find(|format| formats.iter().any(|offered| offered == format))
}

fn decode(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let hex = (bytes[index] == b'%')
            .then(|| text.get(index + 1..index + 3))
            .flatten()
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        decoded.push(hex.unwrap_or(bytes[index]));
        index += if hex.is_some() { 3 } else { 1 };
    }
    decoded
}

fn file_name(uri: &str) -> Vec<u8> {
    decode(uri.rsplit('/').next().unwrap_or_default())
}

fn uri_from_path(path: &str) -> String {
    let mut uri = String::from("file://");
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
            uri.push(byte as char);
        } else {
            uri += &format!("%{byte:02X}");
        }
    }
    uri
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uris() {
        let path = "/home/me/Mis cosas/ñandú 100%.txt";
        let uri = uri_from_path(path);
        assert!(uri.is_ascii() && !uri.contains(' '));
        assert_eq!(decode(uri.strip_prefix("file://").unwrap()), path.as_bytes());
        assert_eq!(file_name(&uri), "ñandú 100%.txt".as_bytes());
        assert_eq!(decode("50%"), b"50%");
        assert_eq!(decode("%zz%4"), b"%zz%4");
    }
}
