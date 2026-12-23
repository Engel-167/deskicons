//! Talking to the compositor: surfaces, pictures, input events, the main loop.

use crate::desktop::Desktop;
use crate::keymap;
use crate::wire::Picture;
use crate::{Options, Watcher};
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::os::unix::fs::FileExt as _;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{
    wl_buffer::WlBuffer,
    wl_compositor::WlCompositor,
    wl_data_device::{self, WlDataDevice},
    wl_data_device_manager::{DndAction, WlDataDeviceManager},
    wl_data_offer::{self, WlDataOffer},
    wl_data_source::{self, WlDataSource},
    wl_keyboard::{self, WlKeyboard},
    wl_pointer::{self, WlPointer},
    wl_region::WlRegion,
    wl_registry::{self, WlRegistry},
    wl_seat::{self, WlSeat},
    wl_shm::{self, WlShm},
    wl_shm_pool::WlShmPool,
    wl_subcompositor::WlSubcompositor,
    wl_subsurface::WlSubsurface,
    wl_surface::WlSurface,
};
use wayland_client::{Connection, Dispatch, QueueHandle, WEnum, delegate_noop, event_created_child};
use wayland_protocols::wp::cursor_shape::v1::client::{
    wp_cursor_shape_device_v1::{Shape, WpCursorShapeDeviceV1},
    wp_cursor_shape_manager_v1::WpCursorShapeManagerV1,
};
use wayland_protocols::wp::fractional_scale::v1::client::{
    wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
    wp_fractional_scale_v1::{self, WpFractionalScaleV1},
};
use wayland_protocols::wp::single_pixel_buffer::v1::client::wp_single_pixel_buffer_manager_v1::WpSinglePixelBufferManagerV1;
use wayland_protocols::wp::viewporter::client::{wp_viewport::WpViewport, wp_viewporter::WpViewporter};
use wayland_protocols::xdg::activation::v1::client::{
    xdg_activation_token_v1::{self, XdgActivationTokenV1},
    xdg_activation_v1::XdgActivationV1,
};
use wayland_protocols::xdg::shell::client::{
    xdg_popup::{self, XdgPopup},
    xdg_positioner::{Anchor, ConstraintAdjustment, Gravity, XdgPositioner},
    xdg_surface::{self, XdgSurface},
    xdg_toplevel::{self, XdgToplevel},
    xdg_wm_base::{self, XdgWmBase},
};

type Queue = QueueHandle<Desktop>;

pub struct Globals {
    queue: Queue,
    compositor: WlCompositor,
    subcompositor: WlSubcompositor,
    shm: WlShm,
    viewporter: WpViewporter,
    pixels: WpSinglePixelBufferManagerV1,
    wm: XdgWmBase,
    seat: WlSeat,
    data_manager: WlDataDeviceManager,
    pub data_device: WlDataDevice,
    activation: Option<XdgActivationV1>,
    cursor: Option<WpCursorShapeManagerV1>,
    cursor_device: Option<WpCursorShapeDeviceV1>,
    keyboard: Option<WlKeyboard>,
    pub surface: WlSurface,
    viewport: WpViewport,
    xdg_surface: XdgSurface,
}

/// Keeps the size of a surface that isn't a layer. Drop it before the surface.
pub struct Fit(WpViewport);

impl Drop for Fit {
    fn drop(&mut self) {
        self.0.destroy();
    }
}

/// A drawn picture, held by the compositor.
pub struct Image {
    buffer: WlBuffer,
    pub size: (i32, i32),
}

impl Drop for Image {
    fn drop(&mut self) {
        self.buffer.destroy();
    }
}

impl Image {
    /// Shows the picture on a surface, with the given point at the pointer.
    #[must_use]
    pub fn attach_at(&self, surface: &WlSurface, hold: (i32, i32), wl: &Globals) -> Fit {
        let viewport = wl.viewporter.get_viewport(surface, &wl.queue, ());
        viewport.set_destination(self.size.0, self.size.1);
        surface.attach(Some(&self.buffer), -hold.0, -hold.1);
        surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
        Fit(viewport)
    }
}

/// A picture on top of the window. Changes show with the parent's next commit.
pub struct Layer {
    viewport: WpViewport,
    position: WlSubsurface,
    surface: WlSurface,
}

impl Drop for Layer {
    fn drop(&mut self) {
        self.viewport.destroy();
        self.position.destroy();
        self.surface.destroy();
    }
}

impl Layer {
    pub fn show(&self, image: &Image) {
        self.viewport.set_destination(image.size.0, image.size.1);
        self.show_dot(&image.buffer);
    }

    pub fn show_dot(&self, buffer: &WlBuffer) {
        self.surface.attach(Some(buffer), 0, 0);
        self.surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
        self.surface.commit();
    }

    pub fn stretch(&self, width: i32, height: i32) {
        self.viewport.set_destination(width, height);
        self.surface.commit();
    }

    pub fn move_to(&self, x: i32, y: i32) {
        self.position.set_position(x, y);
    }

    pub fn below(&self, other: &Layer) {
        self.position.place_below(&other.surface);
    }
}

impl Globals {
    pub fn new_surface(&self) -> WlSurface {
        self.compositor.create_surface(&self.queue, ())
    }

    pub fn layer(&self, parent: &WlSurface) -> Layer {
        let surface = self.new_surface();
        // Let the pointer through to the window.
        let nothing = self.compositor.create_region(&self.queue, ());
        surface.set_input_region(Some(&nothing));
        nothing.destroy();
        Layer {
            viewport: self.viewporter.get_viewport(&surface, &self.queue, ()),
            position: self.subcompositor.get_subsurface(&surface, parent, &self.queue, ()),
            surface,
        }
    }

    pub fn pool(&self, memory: &OwnedFd) -> Option<WlShmPool> {
        let size = std::fs::File::from(memory.try_clone().ok()?).metadata().ok()?.len();
        let size = i32::try_from(size).ok().filter(|size| *size > 0)?;
        Some(self.shm.create_pool(memory.as_fd(), size, &self.queue, ()))
    }

    pub fn image(&self, pool: &WlShmPool, picture: Picture) -> Image {
        let (width, height) = picture.pixels;
        let buffer = pool.create_buffer(picture.offset, width, height, width * 4, wl_shm::Format::Argb8888, &self.queue, ());
        Image { buffer, size: picture.size }
    }

    /// One pixel, to be stretched.
    pub fn dot(&self, color: [u8; 3], alpha: f64) -> WlBuffer {
        let channel = |value: f64| (value * alpha * u32::MAX as f64) as u32;
        let [r, g, b] = color.map(|value| channel(value as f64 / 255.0));
        self.pixels.create_u32_rgba_buffer(r, g, b, channel(1.0), &self.queue, ())
    }

    pub fn popup(&self, at: (f64, f64), size: (i32, i32), margin: i32, serial: u32) -> (XdgPopup, XdgSurface, WlSurface) {
        let surface = self.new_surface();
        let (width, height) = (size.0 - margin * 2, size.1 - margin * 2);
        let xdg_surface = self.wm.get_xdg_surface(&surface, &self.queue, ());
        let input = self.compositor.create_region(&self.queue, ());
        input.add(margin, margin, width, height);
        surface.set_input_region(Some(&input));
        input.destroy();

        let positioner = self.wm.create_positioner(&self.queue, ());
        positioner.set_size(width, height);
        positioner.set_anchor_rect(at.0 as i32, at.1 as i32, 1, 1);
        positioner.set_anchor(Anchor::BottomRight);
        positioner.set_gravity(Gravity::BottomRight);
        positioner.set_constraint_adjustment(
            ConstraintAdjustment::FlipX | ConstraintAdjustment::FlipY | ConstraintAdjustment::SlideX | ConstraintAdjustment::SlideY,
        );
        let popup = xdg_surface.get_popup(Some(&self.xdg_surface), &positioner, &self.queue, ());
        positioner.destroy();
        xdg_surface.set_window_geometry(margin, margin, width, height);
        popup.grab(&self.seat, serial);
        surface.commit();
        (popup, xdg_surface, surface)
    }

    pub fn new_source(&self) -> WlDataSource {
        self.data_manager.create_data_source(&self.queue, ())
    }

    /// Asks for a token that lets another app's window come to the front.
    pub fn request_token(&self, serial: u32) -> Option<XdgActivationTokenV1> {
        let token = self.activation.as_ref()?.get_activation_token(&self.queue, ());
        token.set_serial(serial, &self.seat);
        token.set_surface(&self.surface);
        token.commit();
        Some(token)
    }
}

pub fn run(options: Options) -> Result<(), Box<dyn std::error::Error>> {
    let watcher = Watcher::new(&options.dir)?;
    let connection = Connection::connect_to_env()?;
    let (globals, mut events) = registry_queue_init::<Desktop>(&connection)?;
    let queue = events.handle();

    // Version 4: its `attach` takes the offset that drag icons need.
    let compositor: WlCompositor = globals.bind(&queue, 4..=4, ())?;
    let viewporter: WpViewporter = globals.bind(&queue, 1..=1, ())?;
    let pixels: WpSinglePixelBufferManagerV1 = globals.bind(&queue, 1..=1, ())?;
    let wm: XdgWmBase = globals.bind(&queue, 1..=1, ())?;
    let seat: WlSeat = globals.bind(&queue, 1..=5, ())?;
    let data_manager: WlDataDeviceManager = globals.bind(&queue, 3..=3, ())?;
    let fractional: Option<WpFractionalScaleManagerV1> = globals.bind(&queue, 1..=1, ()).ok();

    let surface = compositor.create_surface(&queue, ());
    let viewport = viewporter.get_viewport(&surface, &queue, ());
    if let Some(fractional) = &fractional {
        fractional.get_fractional_scale(&surface, &queue, ());
    }
    let xdg_surface = wm.get_xdg_surface(&surface, &queue, ());
    let toplevel = xdg_surface.get_toplevel(&queue, ());
    toplevel.set_title("Desktop Icons".into());
    toplevel.set_app_id("local.deskicons.Desktop".into());
    surface.commit();

    let wl = Globals {
        compositor,
        subcompositor: globals.bind(&queue, 1..=1, ())?,
        shm: globals.bind(&queue, 1..=1, ())?,
        viewporter,
        pixels,
        wm,
        data_device: data_manager.get_data_device(&seat, &queue, ()),
        seat,
        data_manager,
        activation: globals.bind(&queue, 1..=1, ()).ok(),
        cursor: globals.bind(&queue, 1..=1, ()).ok(),
        cursor_device: None,
        keyboard: None,
        surface,
        viewport,
        xdg_surface,
        queue,
    };
    let mut desktop = Desktop::new(connection.clone(), wl, options);
    let mut commands = Some(std::io::stdin());

    while !desktop.closed {
        events.dispatch_pending(&mut desktop)?;
        desktop.reload();
        if std::mem::take(&mut desktop.dirty) {
            desktop.wl.surface.commit();
        }
        connection.flush().ok();
        let Some(guard) = events.prepare_read() else { continue };

        let mut fds = vec![
            guard.connection_fd().as_raw_fd(),
            watcher.fd(),
            commands.as_ref().map_or(-1, |stdin| stdin.as_raw_fd()),
        ];
        fds.extend(desktop.jobs.iter().map(|job| job.fd()));
        let ready = crate::wait(&fds, desktop.next_wake());
        if ready[0] {
            guard.read()?;
        } else {
            drop(guard);
        }
        if ready[1] {
            desktop.files_changed(watcher.read());
        }
        if ready[2] {
            // The extension writes something whenever a setting changes.
            let mut buffer = [0u8; 64];
            // SAFETY: the buffer is valid for its whole length.
            if unsafe { libc::read(0, buffer.as_mut_ptr().cast(), buffer.len()) } > 0 {
                desktop.reload_soon();
            } else {
                commands = None;
            }
        }
        for index in (0..desktop.jobs.len()).rev().filter(|index| ready.get(3 + index) == Some(&true)) {
            let job = desktop.jobs.remove(index);
            desktop.job_done(job);
        }
    }
    Ok(())
}

// ---- Events ----

impl Dispatch<WlRegistry, GlobalListContents> for Desktop {
    fn event(_: &mut Self, _: &WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &Queue) {}
}

impl Dispatch<XdgWmBase, ()> for Desktop {
    fn event(_: &mut Self, wm: &XdgWmBase, event: xdg_wm_base::Event, _: &(), _: &Connection, _: &Queue) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm.pong(serial);
        }
    }
}

impl Dispatch<XdgSurface, ()> for Desktop {
    fn event(this: &mut Self, surface: &XdgSurface, event: xdg_surface::Event, _: &(), _: &Connection, _: &Queue) {
        let xdg_surface::Event::Configure { serial } = event else { return };
        surface.ack_configure(serial);
        if *surface == this.wl.xdg_surface {
            let (width, height) = this.size();
            let dot = this.wl.dot([0, 0, 0], 0.0);
            this.wl.viewport.set_destination(width, height);
            this.wl.surface.attach(Some(&dot), 0, 0);
            this.wl.surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
            this.dirty = true;
        } else {
            this.menu_ready();
        }
    }
}

impl Dispatch<XdgToplevel, ()> for Desktop {
    fn event(this: &mut Self, _: &XdgToplevel, event: xdg_toplevel::Event, _: &(), _: &Connection, _: &Queue) {
        match event {
            xdg_toplevel::Event::Configure { width, height, .. } if width > 0 && height > 0 => this.resize(width, height),
            xdg_toplevel::Event::Close => this.closed = true,
            _ => {}
        }
    }
}

impl Dispatch<XdgPopup, ()> for Desktop {
    fn event(this: &mut Self, popup: &XdgPopup, event: xdg_popup::Event, _: &(), _: &Connection, _: &Queue) {
        if let xdg_popup::Event::PopupDone = event
            && this.menu.take_if(|menu| menu.popup == *popup).is_some() {
                this.pointer_on_menu = false;
            }
    }
}

impl Dispatch<WpFractionalScaleV1, ()> for Desktop {
    fn event(this: &mut Self, _: &WpFractionalScaleV1, event: wp_fractional_scale_v1::Event, _: &(), _: &Connection, _: &Queue) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
            let scale = scale as f64 / 120.0;
            if scale != this.scale {
                this.scale = scale;
                this.reload_soon();
            }
        }
    }
}

impl Dispatch<XdgActivationTokenV1, ()> for Desktop {
    fn event(this: &mut Self, token: &XdgActivationTokenV1, event: xdg_activation_token_v1::Event, _: &(), _: &Connection, _: &Queue) {
        if let xdg_activation_token_v1::Event::Done { token: text } = event {
            this.token_ready(token, &text);
        }
    }
}

impl Dispatch<WlSeat, ()> for Desktop {
    fn event(this: &mut Self, seat: &WlSeat, event: wl_seat::Event, _: &(), _: &Connection, queue: &Queue) {
        let wl_seat::Event::Capabilities { capabilities: WEnum::Value(has) } = event else { return };
        if has.contains(wl_seat::Capability::Pointer) && this.wl.cursor_device.is_none() {
            let pointer = seat.get_pointer(queue, ());
            this.wl.cursor_device = this.wl.cursor.as_ref().map(|cursor| cursor.get_pointer(&pointer, queue, ()));
        }
        if has.contains(wl_seat::Capability::Keyboard) && this.wl.keyboard.is_none() {
            this.wl.keyboard = Some(seat.get_keyboard(queue, ()));
        }
    }
}

impl Dispatch<WlPointer, ()> for Desktop {
    fn event(this: &mut Self, _: &WlPointer, event: wl_pointer::Event, _: &(), _: &Connection, _: &Queue) {
        const LEFT: u32 = 0x110;
        const RIGHT: u32 = 0x111;
        match event {
            wl_pointer::Event::Enter { serial, surface, surface_x, surface_y } => {
                if let Some(cursor) = &this.wl.cursor_device {
                    cursor.set_shape(serial, Shape::Default);
                }
                this.pointer = (surface_x, surface_y);
                this.pointer_on_menu = this.menu.as_ref().is_some_and(|menu| menu.surface == surface);
                this.pointer_moved();
            }
            wl_pointer::Event::Leave { .. } => this.pointer_left(),
            wl_pointer::Event::Motion { surface_x, surface_y, .. } => {
                this.pointer = (surface_x, surface_y);
                this.pointer_moved();
            }
            wl_pointer::Event::Button { serial, time, button: button @ (LEFT | RIGHT), state } => {
                this.serial = serial;
                if state == WEnum::Value(wl_pointer::ButtonState::Pressed) {
                    this.pressed(button == RIGHT, time, serial);
                } else {
                    this.released(button == RIGHT);
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<WlKeyboard, ()> for Desktop {
    fn event(this: &mut Self, _: &WlKeyboard, event: wl_keyboard::Event, _: &(), _: &Connection, _: &Queue) {
        match event {
            wl_keyboard::Event::Keymap { fd, size, .. } => {
                let mut text = vec![0; size as usize];
                if std::fs::File::from(fd).read_exact_at(&mut text, 0).is_ok() {
                    this.letters = keymap::find_letters(&String::from_utf8_lossy(&text));
                }
            }
            wl_keyboard::Event::Key { serial, key, state: WEnum::Value(wl_keyboard::KeyState::Pressed), .. } => {
                this.key(key, serial);
            }
            wl_keyboard::Event::Modifiers { mods_depressed, .. } => this.modifiers = mods_depressed,
            _ => {}
        }
    }
}

/// What is known about files (or other data) offered by an app.
#[derive(Default)]
pub struct OfferData {
    pub formats: Mutex<Vec<String>>,
    /// The user asked to copy, by holding Ctrl.
    pub copy: AtomicBool,
}

impl Dispatch<WlDataOffer, OfferData> for Desktop {
    fn event(_: &mut Self, _: &WlDataOffer, event: wl_data_offer::Event, data: &OfferData, _: &Connection, _: &Queue) {
        match event {
            wl_data_offer::Event::Offer { mime_type } => data.formats.lock().expect("never poisoned").push(mime_type),
            wl_data_offer::Event::Action { dnd_action: WEnum::Value(action) } => {
                data.copy.store(action.contains(DndAction::Copy), Ordering::Relaxed);
            }
            _ => {}
        }
    }
}

impl Dispatch<WlDataDevice, ()> for Desktop {
    fn event(this: &mut Self, _: &WlDataDevice, event: wl_data_device::Event, _: &(), _: &Connection, _: &Queue) {
        match event {
            wl_data_device::Event::Enter { serial, x, y, id, .. } => {
                this.pointer = (x, y);
                this.drag_entered(id, serial);
                this.pointer_moved();
            }
            wl_data_device::Event::Motion { x, y, .. } => {
                this.pointer = (x, y);
                this.pointer_moved();
            }
            wl_data_device::Event::Leave => {
                this.drag_left();
                this.pointer_left();
            }
            wl_data_device::Event::Drop => this.dropped(),
            wl_data_device::Event::Selection { id } => {
                if let Some(old) = std::mem::replace(&mut this.selection_offer, id) {
                    old.destroy();
                }
            }
            _ => {}
        }
    }

    event_created_child!(Desktop, WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (WlDataOffer, OfferData::default()),
    ]);
}

impl Dispatch<WlDataSource, ()> for Desktop {
    fn event(this: &mut Self, source: &WlDataSource, event: wl_data_source::Event, _: &(), _: &Connection, _: &Queue) {
        match event {
            wl_data_source::Event::Send { mime_type, fd } => this.send(source, &mime_type, fd),
            wl_data_source::Event::Cancelled | wl_data_source::Event::DndFinished => this.source_gone(source),
            _ => {}
        }
    }
}

delegate_noop!(Desktop: ignore WlBuffer);
delegate_noop!(Desktop: ignore WlShm);
delegate_noop!(Desktop: ignore WlSurface);
delegate_noop!(Desktop: WlCompositor);
delegate_noop!(Desktop: WlRegion);
delegate_noop!(Desktop: WlShmPool);
delegate_noop!(Desktop: WlSubcompositor);
delegate_noop!(Desktop: WlSubsurface);
delegate_noop!(Desktop: WlDataDeviceManager);
delegate_noop!(Desktop: WpViewporter);
delegate_noop!(Desktop: WpViewport);
delegate_noop!(Desktop: WpSinglePixelBufferManagerV1);
delegate_noop!(Desktop: WpFractionalScaleManagerV1);
delegate_noop!(Desktop: WpCursorShapeManagerV1);
delegate_noop!(Desktop: WpCursorShapeDeviceV1);
delegate_noop!(Desktop: XdgPositioner);
delegate_noop!(Desktop: XdgActivationV1);
