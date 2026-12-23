//! Does one thing for `deskicons` that needs dialogs or other apps, then exits.

#[path = "../files.rs"]
mod files;

use gio::prelude::*;
use gtk::prelude::*;
use std::cell::Cell;
use std::io::Read;
use std::rc::Rc;

type Result<T = ()> = std::result::Result<T, glib::Error>;

/// Exit status that tells `deskicons` the cut files were moved.
const MOVED: i32 = 10;
const NO_CANCEL: Option<&gio::Cancellable> = gio::Cancellable::NONE;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let token = std::env::var("XDG_ACTIVATION_TOKEN").unwrap_or_default();
    let result = match args[..] {
        ["open", ref uris @ ..] => uris.iter().try_for_each(|uri| open(uri, &token)),
        ["open-with", uri] => open_with(uri),
        ["trust", uri] => trust(&gio::File::for_uri(uri)),
        ["terminal", dir] => terminal(dir),
        ["settings", panel] => spawn(&["gnome-control-center", panel], None),
        ["show", ref uris @ ..] => manager("ShowItems", uris, &token),
        ["properties", ref uris @ ..] => manager("ShowItemProperties", uris, &token),
        ["trash", ref uris @ ..] => trash(uris.iter().map(|uri| uri.to_string()).collect()),
        ["empty-trash"] => operation("EmptyTrash", &[true.to_variant()]),
        ["new-folder", dir] => new_folder(&gio::File::for_path(dir)),
        ["rename", uri] => rename(&gio::File::for_uri(uri)),
        ["paste", dir] => paste(&gio::File::for_path(dir)),
        ["drop", action, target] => drop_on(&gio::File::for_commandline_arg(target), action == "move"),
        _ => {
            eprintln!("deskicons-ui: bad arguments");
            std::process::exit(2);
        }
    };
    if let Err(error) = result {
        eprintln!("deskicons-ui: {error}");
        if !error.matches(gio::IOErrorEnum::Cancelled) && !error.matches(gtk::DialogError::Dismissed) {
            show_error(&error);
        }
        std::process::exit(1);
    }
}

// ---- Opening ----

fn open(uri: &str, token: &str) -> Result {
    let file = gio::File::for_uri(uri);
    let info = file.query_info(files::ATTRIBUTES, gio::FileQueryInfoFlags::NONE, NO_CANCEL)?;
    if files::is_trusted_launcher(&info)
        && let Some(app) = file.path().and_then(gio_unix::DesktopAppInfo::from_filename) {
            return app.launch(&[], gio::AppLaunchContext::NONE);
        }
    let app = file.query_default_handler(NO_CANCEL)?;
    // Apps started over D-Bus don't see our environment, so pass the token that
    // lets them come to the front ourselves.
    let desktop = app.downcast_ref::<gio_unix::DesktopAppInfo>();
    if let Some(id) = desktop.filter(|app| app.boolean("DBusActivatable")).and_then(|app| app.id()) {
        let id = id.trim_end_matches(".desktop");
        let path = format!("/{}", id.replace('.', "/").replace('-', "_"));
        let platform = glib::VariantDict::new(None);
        if !token.is_empty() {
            platform.insert("activation-token", token);
            platform.insert("desktop-startup-id", token);
        }
        let args = glib::Variant::tuple_from_iter([vec![uri].to_variant(), platform.end()]);
        if call((id, &path, "org.freedesktop.Application"), "Open", &args).is_ok() {
            return Ok(());
        }
    }
    app.launch_uris(&[uri], gio::AppLaunchContext::NONE)
}

fn open_with(uri: &str) -> Result {
    start_gtk()?;
    let launcher = gtk::FileLauncher::new(Some(&gio::File::for_uri(uri)));
    launcher.set_always_ask(true);
    glib::MainContext::default().block_on(launcher.launch_future(gtk::Window::NONE))
}

fn trust(file: &gio::File) -> Result {
    use std::os::unix::fs::PermissionsExt;
    files::set_metadata(file, "metadata::trusted", "true")?;
    let fail = |e: std::io::Error| glib::Error::new(gio::IOErrorEnum::Failed, &e.to_string());
    let path = file.path().ok_or(glib::Error::new(gio::IOErrorEnum::NotSupported, "Not a local file"))?;
    let mut permissions = std::fs::metadata(&path).map_err(fail)?.permissions();
    permissions.set_mode(permissions.mode() | 0o100);
    // This also makes `deskicons` notice the change.
    std::fs::set_permissions(&path, permissions).map_err(fail)
}

fn spawn(argv: &[&str], dir: Option<&str>) -> Result {
    let launcher = gio::SubprocessLauncher::new(gio::SubprocessFlags::NONE);
    if let Some(dir) = dir {
        launcher.set_cwd(dir);
    }
    let argv: Vec<&std::ffi::OsStr> = argv.iter().map(std::ffi::OsStr::new).collect();
    launcher.spawn(&argv).map(|_| ())
}

fn terminal(dir: &str) -> Result {
    let exec = gio::Settings::new("org.gnome.desktop.default-applications.terminal").string("exec");
    spawn(&[&exec], Some(dir))
}

// ---- Requests to Files, which brings progress, conflict dialogs and undo ----

fn call((name, path, interface): (&str, &str, &str), method: &str, args: &glib::Variant) -> Result {
    let bus = gio::bus_get_sync(gio::BusType::Session, NO_CANCEL)?;
    // No timeout: Files may be waiting for the user to answer a dialog.
    bus.call_sync(Some(name), path, interface, method, Some(args), None, gio::DBusCallFlags::NONE, i32::MAX, NO_CANCEL)
        .map(|_| ())
}

fn operation(method: &str, args: &[glib::Variant]) -> Result {
    let options = glib::VariantDict::new(None).end();
    let args = glib::Variant::tuple_from_iter(args.iter().cloned().chain([options]));
    let files = ("org.gnome.Nautilus", "/org/gnome/Nautilus/FileOperations2", "org.gnome.Nautilus.FileOperations2");
    call(files, method, &args)
}

fn manager(method: &str, uris: &[&str], token: &str) -> Result {
    let manager = ("org.freedesktop.FileManager1", "/org/freedesktop/FileManager1", "org.freedesktop.FileManager1");
    call(manager, method, &(uris.to_vec(), token).to_variant())
}

fn trash(uris: Vec<String>) -> Result {
    operation("TrashURIs", &[uris.to_variant()])
}

fn transfer(uris: Vec<String>, to: &gio::File, cut: bool) -> Result {
    let method = if cut { "MoveURIs" } else { "CopyURIs" };
    operation(method, &[uris.to_variant(), to.uri().to_variant()])
}

fn read_uris() -> (bool, Vec<String>) {
    let mut text = Vec::new();
    std::io::stdin().read_to_end(&mut text).ok();
    files::parse_uris(&String::from_utf8_lossy(&text))
}

fn paste(dir: &gio::File) -> Result {
    let (cut, uris) = read_uris();
    if uris.is_empty() {
        return Ok(());
    }
    transfer(uris, dir, cut)?;
    if cut {
        std::process::exit(MOVED);
    }
    Ok(())
}

fn drop_on(target: &gio::File, may_move: bool) -> Result {
    let (_, uris) = read_uris();
    let Some(first) = uris.first() else { return Ok(()) };
    if target.has_uri_scheme("trash") {
        return trash(uris);
    }
    let disk = |file: &gio::File| {
        file.query_info("id::filesystem", gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS, NO_CANCEL)
            .ok()
            .and_then(|info| info.attribute_string("id::filesystem"))
    };
    // Like Files: move within a disk, copy between disks.
    let source = disk(&gio::File::for_uri(first));
    let cut = may_move && source.is_some() && source == disk(target);
    transfer(uris, target, cut)
}

// ---- Dialogs ----

fn start_gtk() -> Result {
    // Software rendering starts faster for a window this small. Only for GTK
    // itself: nothing is launched from a process that shows a dialog, except
    // by "Open With", which goes through the desktop portal.
    // SAFETY: called before GTK starts any thread.
    unsafe { std::env::set_var("GSK_RENDERER", "cairo") };
    gtk::init().map_err(|e| glib::Error::new(gio::IOErrorEnum::Failed, &e.to_string()))
}

fn show_error(error: &glib::Error) {
    if start_gtk().is_err() {
        return;
    }
    let dialog = gtk::AlertDialog::builder().message("That didn’t work").detail(error.message()).buttons(["Close"]).build();
    glib::MainContext::default().block_on(dialog.choose_future(gtk::Window::NONE)).ok();
}

fn new_folder(dir: &gio::File) -> Result {
    let name = (1..)
        .map(|n| if n == 1 { "New Folder".to_owned() } else { format!("New Folder {n}") })
        .find(|name| !dir.child(name).query_exists(NO_CANCEL))
        .expect("some name is free");
    match ask_name("New Folder", "Create", &name, -1)? {
        Some(name) => dir.child(name).make_directory(NO_CANCEL),
        None => Ok(()),
    }
}

fn rename(file: &gio::File) -> Result {
    let info = file.query_info("standard::edit-name,standard::type", gio::FileQueryInfoFlags::NONE, NO_CANCEL)?;
    let old = info.edit_name();
    // Leave the extension out of the selection.
    let stem = match old.rfind('.') {
        Some(dot) if dot > 0 && info.file_type() != gio::FileType::Directory => old[..dot].chars().count() as i32,
        _ => -1,
    };
    match ask_name("Rename", "Rename", &old, stem)? {
        Some(name) if name != old => file.set_display_name(&name, NO_CANCEL).map(|_| ()),
        _ => Ok(()),
    }
}

fn ask_name(title: &str, action: &str, name: &str, select: i32) -> Result<Option<String>> {
    start_gtk()?;
    let entry = gtk::Entry::builder().text(name).width_chars(28).hexpand(true).activates_default(true).build();
    let button = gtk::Button::builder().label(action).css_classes(["suggested-action"]).build();
    let row = gtk::Box::builder().spacing(8).margin_top(12).margin_bottom(12).margin_start(12).margin_end(12).build();
    row.append(&entry);
    row.append(&button);
    let window = gtk::Window::builder().title(title).resizable(false).child(&row).default_widget(&button).build();
    let (done, main_loop) = (Rc::new(Cell::new(false)), glib::MainLoop::new(None, false));

    entry.connect_changed(glib::clone!(
        #[weak]
        button,
        move |entry| {
            let name = entry.text();
            button.set_sensitive(!name.trim().is_empty() && !name.contains('/') && name != "." && name != "..");
        }
    ));
    button.connect_clicked(glib::clone!(
        #[weak]
        window,
        #[strong]
        done,
        move |_| {
            done.set(true);
            window.close();
        }
    ));
    window.connect_close_request(glib::clone!(
        #[strong]
        main_loop,
        move |_| {
            main_loop.quit();
            glib::Propagation::Proceed
        }
    ));
    let keys = gtk::EventControllerKey::new();
    keys.connect_key_pressed(glib::clone!(
        #[weak]
        window,
        #[upgrade_or]
        glib::Propagation::Proceed,
        move |_, key, _, _| {
            if key == gtk::gdk::Key::Escape {
                window.close();
            }
            glib::Propagation::Proceed
        }
    ));
    window.add_controller(keys);
    window.present();
    entry.grab_focus();
    entry.select_region(0, select);
    main_loop.run();
    Ok(done.get().then(|| entry.text().into()))
}
