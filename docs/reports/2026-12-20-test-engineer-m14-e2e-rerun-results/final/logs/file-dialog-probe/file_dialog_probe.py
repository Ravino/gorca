
import sys, time
import gi
gi.require_version("Gtk", "4.0")
gi.require_version("Adw", "1")
from gi.repository import Gtk, Adw, GLib, Gio

class App(Adw.Application):
    def __init__(self):
        super().__init__(application_id="org.gorca.FileDialogProbe")
        self.win = None
        self.dialog = None
        self.done = False

    def do_activate(self):
        self.win = Adw.ApplicationWindow(application=self)
        self.win.set_title("FileDialog probe")
        self.win.set_default_size(400, 300)
        self.win.present()
        GLib.timeout_add(500, self.open_dialog)
        GLib.timeout_add(6000, self.timeout)

    def open_dialog(self):
        self.dialog = Gtk.FileDialog()
        self.dialog.set_title("File dialog probe")
        try:
            self.dialog.open(self.win, None, self.on_done)
        except Exception as exc:
            print("OPEN_CALL_ERROR", type(exc).__name__, exc, flush=True)
            self.quit()
            return False
        GLib.timeout_add(1200, self.inspect)
        return False

    def inspect(self):
        tops = []
        for w in Gtk.Window.list_toplevels():
            try:
                tops.append((type(w).__name__, w.get_title() or "", bool(w.get_visible())))
            except Exception:
                pass
        print("TOPLEVELS", tops, flush=True)
        return False

    def on_done(self, dlg, res):
        try:
            gfile = dlg.open_finish(res)
            print("RESULT", gfile.get_path() if gfile else None, flush=True)
        except GLib.Error as exc:
            print("ERROR", exc.domain, exc.code, exc.message, flush=True)
        except Exception as exc:
            print("EXC", type(exc).__name__, exc, flush=True)
        self.done = True
        self.quit()

    def timeout(self):
        if not self.done:
            print("TIMEOUT_NO_RESPONSE", flush=True)
        self.quit()
        return False

app = App()
sys.exit(app.run([sys.argv[0]]))
