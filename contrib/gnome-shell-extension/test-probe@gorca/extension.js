// Test-only companion for test-clipboard.sh (never installed in the live session).
// Exposes org.gorca.TestProbe: a direct St.Clipboard write (not through the helper) and a toggle
// of Main.sessionMode.isLocked (set directly: pushMode('unlock-dialog') reloads every extension).
import Gio from 'gi://Gio';
import St from 'gi://St';
import * as Main from 'resource:///org/gnome/shell/ui/main.js';
import {Extension} from 'resource:///org/gnome/shell/extensions/extension.js';

const IFACE = `
<node>
  <interface name="org.gorca.TestProbe">
    <method name="SetClipboardText">
      <arg type="s" direction="in" name="text"/>
    </method>
    <method name="Lock"/>
    <method name="Unlock"/>
  </interface>
</node>`;

export default class TestProbeExtension extends Extension {
    enable() {
        this._obj = Gio.DBusExportedObject.wrapJSObject(IFACE, this);
        this._obj.export(Gio.DBus.session, '/org/gorca/TestProbe');
        this._own = Gio.bus_own_name_on_connection(Gio.DBus.session, 'org.gorca.TestProbe',
            Gio.BusNameOwnerFlags.NONE, null, null);
        console.log('test-probe: ready');
    }

    disable() {
        if (this._own) {
            Gio.bus_unown_name(this._own);
            this._own = 0;
        }
        this._obj?.unexport();
        this._obj = null;
    }

    SetClipboardText(text) {
        St.Clipboard.get_default().set_text(St.ClipboardType.CLIPBOARD, text);
    }

    Lock() {
        Main.sessionMode.isLocked = true;
    }

    Unlock() {
        Main.sessionMode.isLocked = false;
    }
}
