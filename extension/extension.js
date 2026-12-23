// Starts the `deskicons` program and pins its window to the desktop.
// Everything else (icons, menus, drag and drop) happens in that program and its helpers.
import Clutter from 'gi://Clutter';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import GObject from 'gi://GObject';
import Meta from 'gi://Meta';

import {Extension, InjectionManager} from 'resource:///org/gnome/shell/extensions/extension.js';
import * as Main from 'resource:///org/gnome/shell/ui/main.js';
import {WorkspaceBackground} from 'resource:///org/gnome/shell/ui/workspace.js';

const MAX_RESTART_DELAY = 60; // seconds
const STABLE_AFTER = 30 * GLib.USEC_PER_SEC;

// Lays out a clone of the desktop window over the (scaled) wallpaper that the
// overview shows for each workspace.
const ScaledDesktopLayout = GObject.registerClass(
class ScaledDesktopLayout extends Clutter.LayoutManager {
    _init(window, monitorIndex) {
        super._init();
        this._window = window;
        this._monitorIndex = monitorIndex;
    }

    vfunc_get_preferred_width() {
        return [0, 0];
    }

    vfunc_get_preferred_height() {
        return [0, 0];
    }

    vfunc_allocate(container, box) {
        const monitor = Main.layoutManager.monitors[this._monitorIndex];
        if (!monitor)
            return;
        const rect = this._window.get_frame_rect();
        const sx = box.get_width() / monitor.width;
        const sy = box.get_height() / monitor.height;
        const child = new Clutter.ActorBox();
        child.set_origin((rect.x - monitor.x) * sx, (rect.y - monitor.y) * sy);
        child.set_size(rect.width * sx, rect.height * sy);
        for (const actor of container.get_children())
            actor.allocate(child);
    }
});

export default class DeskIconsExtension extends Extension {
    enable() {
        this._enabled = true;
        this._window = null;
        this._restartDelay = 1;

        global.window_manager.connectObject(
            'map', (_wm, actor) => this._onMap(actor), this);
        global.display.connectObject(
            'workareas-changed', () => this._place(), this);
        this._showIconsInOverview();
        this._watchSettings();

        if (Main.layoutManager._startingUp)
            Main.layoutManager.connectObject('startup-complete', () => this._start(), this);
        else
            this._start();
    }

    // Also active on the lock screen ('unlock-dialog'), so that the program
    // is not stopped and started again every time the screen locks.
    disable() {
        this._enabled = false;
        global.window_manager.disconnectObject(this);
        global.display.disconnectObject(this);
        Main.layoutManager.disconnectObject(this);
        this._settings.forEach(settings => settings.disconnectObject(this));
        this._settings = null;
        this._injections.clear();
        this._injections = null;
        if (this._restartId)
            GLib.source_remove(this._restartId);
        this._restartId = 0;
        this._window?.disconnectObject(this);
        this._window = null;
        this._process?.send_signal(15);
        this._process = null;
        this._client = null;
    }

    _start() {
        if (!this._enabled || this._process)
            return;

        const area = this._workArea();
        const launcher = new Gio.SubprocessLauncher({flags: Gio.SubprocessFlags.STDIN_PIPE});
        launcher.set_cwd(GLib.get_home_dir());
        const argv = [
            GLib.build_filenamev([this.path, 'deskicons']),
            '--dir', GLib.get_user_special_dir(GLib.UserDirectory.DIRECTORY_DESKTOP) ??
                GLib.build_filenamev([GLib.get_home_dir(), 'Desktop']),
        ];
        if (area)
            argv.push('--area', [area.x, area.y, area.width, area.height].join(','));

        const startedAt = GLib.get_monotonic_time();
        try {
            this._client = Meta.WaylandClient.new_subprocess(global.context, launcher, argv);
            this._process = this._client.get_subprocess();
        } catch (e) {
            console.error(`Desk Icons: could not start: ${e.message}`);
            this._scheduleRestart();
            return;
        }

        const process = this._process;
        process.wait_async(null, () => {
            if (this._process !== process)
                return; // stopped by disable()
            this._process = null;
            this._client = null;
            if (GLib.get_monotonic_time() - startedAt > STABLE_AFTER)
                this._restartDelay = 1;
            console.warn(`Desk Icons: program ended, restarting in ${this._restartDelay} s`);
            this._scheduleRestart();
        });
    }

    // The program doesn't watch settings itself: that would take more memory
    // than all the rest of it. It draws again when it reads something.
    _watchSettings() {
        const look = new Gio.Settings({schema_id: 'org.gnome.desktop.interface'});
        const own = this.getSettings();
        this._settings = [look, own];
        const redraw = () => {
            try {
                this._process?.get_stdin_pipe().write_bytes(new GLib.Bytes('r'), null);
            } catch {
                // It has just ended, and draws anew when it starts again.
            }
        };
        const keys = ['icon-theme', 'font-name', 'text-scaling-factor', 'accent-color'];
        look.connectObject('changed', (_settings, key) => {
            if (keys.includes(key))
                redraw();
        }, this);
        own.connectObject('changed', redraw, this);
    }

    _scheduleRestart() {
        this._restartId = GLib.timeout_add_seconds(
            GLib.PRIORITY_DEFAULT, this._restartDelay, () => {
                this._restartId = 0;
                this._start();
                return GLib.SOURCE_REMOVE;
            });
        this._restartDelay = Math.min(this._restartDelay * 2, MAX_RESTART_DELAY);
    }

    _workArea() {
        const monitor = Main.layoutManager.primaryIndex;
        if (monitor < 0)
            return null;
        return global.workspace_manager.get_workspace_by_index(0)
            .get_work_area_for_monitor(monitor);
    }

    _onMap(actor) {
        const window = actor.meta_window;
        // Only the program's first main window is the desktop. Its dialogs stay normal windows.
        if (this._window || !this._client?.owns_window(window) || window.get_transient_for())
            return;

        this._window = window;
        window.connectObject(
            'unmanaging', () => {
                window.disconnectObject(this);
                this._window = null;
            },
            'notify::fullscreen', () => {
                if (window.fullscreen)
                    window.unmake_fullscreen();
            }, this);
        window.set_type(Meta.WindowType.DESKTOP);
        window.hide_from_window_list();
        this._place();

        // Mapping it takes the focus; give it back to the window being used.
        const windows = global.display.sort_windows_by_stacking(
            global.display.get_tab_list(Meta.TabList.NORMAL,
                global.workspace_manager.get_active_workspace()));
        windows.filter(w => !w.minimized).at(-1)?.focus(global.get_current_time());
    }

    _place() {
        const area = this._workArea();
        if (this._window && area)
            this._window.move_resize_frame(false, area.x, area.y, area.width, area.height);
    }

    // The overview hides desktop windows. Show a copy on each workspace's
    // wallpaper that fades with the transition, so icons don't just vanish.
    _showIconsInOverview() {
        const extension = this;
        this._injections = new InjectionManager();
        this._injections.overrideMethod(WorkspaceBackground.prototype, '_init',
            original => function (...args) {
                original.call(this, ...args);
                const window = extension._window;
                const source = window?.get_compositor_private();
                if (!source || window.get_monitor() !== this._monitorIndex)
                    return;

                const layer = new Clutter.Actor({
                    layout_manager: new ScaledDesktopLayout(window, this._monitorIndex),
                    clip_to_allocation: true,
                });
                layer.add_child(new Clutter.Clone({source}));
                layer.add_constraint(new Clutter.BindConstraint({
                    source: this._bgManager.backgroundActor,
                    coordinate: Clutter.BindCoordinate.ALL,
                }));
                this._backgroundGroup.insert_child_above(layer, this._bgManager.backgroundActor);

                const fade = () => {
                    layer.opacity = 255 * (1 - Math.min(Math.max(this._stateAdjustment.value, 0), 1));
                };
                this._stateAdjustment.connectObject('notify::value', fade, layer);
                source.connectObject('destroy', () => layer.destroy(), layer);
                fade();
            });
    }
}
