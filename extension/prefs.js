// The settings page. GNOME runs it in a separate process, only while it's open.
import Adw from 'gi://Adw';
import Gio from 'gi://Gio';
import Gtk from 'gi://Gtk';

import {ExtensionPreferences} from 'resource:///org/gnome/Shell/Extensions/js/extensions/prefs.js';

const SIZES = [['small', 'Small'], ['standard', 'Standard'], ['large', 'Large']];

export default class DeskIconsPreferences extends ExtensionPreferences {
    fillPreferencesWindow(window) {
        const settings = this.getSettings('org.gnome.shell.extensions.deskicons');
        const page = new Adw.PreferencesPage();
        window.add(page);

        const addSwitch = (group, key, title, subtitle = '') => {
            const row = new Adw.SwitchRow({title, subtitle});
            settings.bind(key, row, 'active', Gio.SettingsBindFlags.DEFAULT);
            group.add(row);
        };

        const look = new Adw.PreferencesGroup({title: 'Appearance'});
        page.add(look);
        const size = new Adw.ComboRow({
            title: 'Icon Size',
            model: Gtk.StringList.new(SIZES.map(([, label]) => label)),
            selected: settings.get_enum('icon-size'),
        });
        size.connect('notify::selected', () => settings.set_enum('icon-size', size.selected));
        settings.connect('changed::icon-size', () => (size.selected = settings.get_enum('icon-size')));
        look.add(size);
        addSwitch(look, 'label-shadow', 'Label Shadow', 'Makes names easier to read on bright wallpapers');

        const shown = new Adw.PreferencesGroup({title: 'Show on Desktop'});
        page.add(shown);
        addSwitch(shown, 'show-home', 'Home');
        addSwitch(shown, 'show-trash', 'Trash');

        // Keeps `settings` alive as long as the window.
        window._settings = settings;
    }
}
