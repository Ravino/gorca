"""gorca-settings application: GTK4 + libadwaita client of org.gorca.Control1.

The UI is generated from Settings.GetSchema(lang); every edit goes to an explicit target
(global or profile:<id>) through Settings.Set, debounced 100 ms and serialized per key.
No settings file is ever read or written by this process (ADR-0011).
"""

from __future__ import annotations

import copy
import queue
import sys
import threading
import traceback
from typing import Any, Callable

import gi

gi.require_version("Gtk", "4.0")
gi.require_version("Gdk", "4.0")
gi.require_version("Adw", "1")
from gi.repository import Adw, Gdk, Gio, GLib, Gtk, Pango  # noqa: E402

from . import APP_ID, APP_NAME  # noqa: E402
from . import schema as S  # noqa: E402
from .control import ControlClient, ControlError  # noqa: E402
from .i18n import _, language, set_language  # noqa: E402
from .pages.advanced import AdvancedPage  # noqa: E402
from .pages.base import Page  # noqa: E402
from .pages.cues import CuesPage  # noqa: E402
from .pages.diagnostics import DiagnosticsPage  # noqa: E402
from .pages.dictionaries import DictionariesPage  # noqa: E402
from .pages.echo import EchoPage  # noqa: E402
from .pages.extensions import ExtensionsPage  # noqa: E402
from .pages.general import GeneralPage  # noqa: E402
from .pages.keyboard import KeyboardPage  # noqa: E402
from .pages.profiles import ProfilesPage  # noqa: E402
from .pages.speech import SpeechPage  # noqa: E402
from .pages.symbols import SymbolsPage  # noqa: E402
from .pages.verbosity import VerbosityPage  # noqa: E402
from .pages.viewer import ViewerPage  # noqa: E402
from .rows import RowEditor, descendants, make_dropdown, set_a11y  # noqa: E402

APP_VERSION = "0.1"

# Page kinds whose cached data must be re-fetched for a Changed(kinds) set. Only the six
# Control1 Changed kinds (ADR-0011 section 2.2) are used; root properties are fetched on every
# refresh and delivered through PropertiesChanged, so the diagnostics page needs no fetch.
PAGE_FETCH_KINDS: dict[str, set[str]] = {
    "speech": {"settings"},
    "profiles": {"profiles", "settings"},
    "dictionaries": {"dictionaries"},
    "symbols": {"symbols"},
    "keyboard": {"commands"},
    "cues": {"settings"},
    "extensions": {"extensions", "settings"},
}

EDIT_BLOCK_OPS = {"save", "revert", "reload"}
WORKER_COUNT = 6
WORKER_QUEUE_LIMIT = 64


class WorkerPool:
    """Bounded daemon-thread pool for Control1 calls (no unbounded thread creation).

    Daemon threads never keep the process alive if a worker is still blocked in a call when
    the window closes; queued work is capped so repeated clicks cannot grow memory without
    bound. Worker callables marshal their results back with GLib.idle_add themselves.
    """

    def __init__(self, size: int = WORKER_COUNT, limit: int = WORKER_QUEUE_LIMIT) -> None:
        self._queue: queue.Queue = queue.Queue(maxsize=limit)
        self._closed = False
        self._threads = [
            threading.Thread(target=self._run, daemon=True, name="gorca-settings-worker-%d" % i)
            for i in range(size)
        ]
        for thread in self._threads:
            thread.start()

    def submit(self, fn: Callable[[], Any]) -> bool:
        if self._closed:
            return False
        try:
            self._queue.put_nowait(fn)
            return True
        except queue.Full:
            return False

    def close(self) -> None:
        self._closed = True
        for _ in self._threads:
            try:
                self._queue.put_nowait(None)
            except queue.Full:
                break

    def _run(self) -> None:
        while True:
            fn = self._queue.get()
            if fn is None:
                return
            try:
                fn()
            except BaseException:  # noqa: BLE001 - worker bodies catch and dispatch errors
                traceback.print_exc()

ERROR_KIND_KEYS = {
    "unavailable": "err-unavailable",
    "busy": "err-busy",
    "timeout": "err-busy",
    "access-denied": "err-access-denied",
    "invalid": "err-invalid",
    "not-found": "err-not-found",
    "forbidden": "err-forbidden",
    "conflict": "err-conflict",
    "failed": "err-failed",
    "protocol": "err-protocol",
}


def _norm_lang(raw: str | None) -> str:
    base = (raw or "en").strip().lower().replace("_", "-").split("-")[0]
    return base if base in ("en", "ru") else "en"


def _slug(text: str) -> str:
    out = "".join(ch if ch.isalnum() else "-" for ch in text.lower())
    while "--" in out:
        out = out.replace("--", "-")
    return out.strip("-") or "other"


class SettingsWindow(Adw.ApplicationWindow):
    """Main settings window (and unavailable view)."""

    def __init__(self, application: "SettingsApplication", initial_page: str | None = None) -> None:
        super().__init__(application=application)
        self.app = application
        self._initial_page = initial_page
        self.client: ControlClient | None = None
        self.schema: S.Schema | None = None
        self.ui_lang = "en"
        self.target = "global"
        self.profiles: list[S.ProfileInfo] = []
        self.dirty_map: dict[str, list[str]] = {}
        self.values: dict[str, Any] = {}
        self.safe_mode = False
        self.dirty_flag = False
        self.available = False
        self.final_exit_code = 0

        self.pages: list[Page] = []
        self.page_by_id: dict[str, Page] = {}
        self.row_page: dict[str, Page] = {}
        self.rows_by_key: dict[str, RowEditor] = {}
        self.current_page_id: str | None = None
        self._sidebar_rows: dict[str, Gtk.ListBoxRow] = {}
        self._row_pages: dict[Gtk.ListBoxRow, str] = {}
        self._page_counts: dict[str, int] = {}
        self._target_options: list[tuple[str, str]] = []
        self._updating_target = False
        self._updating_sidebar = False
        self._has_main = False
        self._alive = True
        self._first_activation = False
        self._restarting = False
        self._startup_error: Exception | None = None

        self._edits: dict[str, dict[str, Any]] = {}
        self._edit_waiters: list[Callable[[], None]] = []
        self._edit_rev = 0
        self._state_rev = 0
        self._pool = WorkerPool()
        self._retry_in_progress = False
        self._retry_gen = 0
        self._signals_client: ControlClient | None = None
        self._target_gen = 0
        self._refresh_epoch = 0
        self._refresh_worker_active = False
        self._refresh_timer = 0
        self._refresh_all = False
        self._refresh_kinds: set[str] = set()
        self._busy_ops: set[str] = set()
        self._delete_dialog_opener: Gtk.Widget | None = None

        self._status_text: str | None = None
        self._status_kind = "idle"
        self._status_detail = ""
        self._accel_pages: list[str] = []

        self.toolbar: Adw.ToolbarView | None = None
        self.header: Adw.HeaderBar | None = None
        self.title_widget: Adw.WindowTitle | None = None
        self.target_dropdown: Gtk.DropDown | None = None
        self.search_entry: Gtk.SearchEntry | None = None
        self.save_button: Gtk.Button | None = None
        self.revert_button: Gtk.Button | None = None
        self.menu_button: Gtk.MenuButton | None = None
        self.popover: Gtk.Popover | None = None
        self.banner: Adw.Banner | None = None
        self.sidebar_list: Gtk.ListBox | None = None
        self.stack: Gtk.Stack | None = None
        self.status_button: Gtk.Button | None = None
        self._status_label: Gtk.Label | None = None
        self._retry_button: Gtk.Button | None = None
        self._actions: dict[str, Gio.SimpleAction] = {}

        self.set_default_size(1100, 760)
        self.set_size_request(360, 320)
        self.connect("close-request", self._on_close_request)
        self.connect("notify::is-active", self._on_is_active)
        self.connect("map", self._on_map)

        self._install_actions()
        self._startup_settled = False
        self._build_loading()
        self._start_connect()

    # ---- startup / schema -----------------------------------------------------------------------
    def _load_initial(self) -> None:
        assert self.client is not None
        props = self.client.get_properties()
        raw = props.get("UiLanguage") or props.get("ui_language") or "en"
        self.ui_lang = set_language(raw)
        self.safe_mode = bool(props.get("SafeMode", props.get("safe_mode", False)))
        self.dirty_flag = bool(props.get("Dirty", props.get("dirty", False)))
        self.schema = self.client.get_schema(self.ui_lang)
        self.profiles = self.client.profiles_list()
        self.dirty_map = self.client.dirty()
        ids = {p.id for p in self.profiles}
        if self.target.startswith("profile:"):
            pid = self.target[len("profile:"):]
            if pid not in ids:
                self.target = "global"
                self._target_gen += 1
        self.values = self._fetch_values_sync(self.target)

    def _connect_pack(self, client: ControlClient, target: str) -> tuple:
        props = client.get_properties()
        raw = props.get("UiLanguage") or props.get("ui_language") or "en"
        lang = _norm_lang(str(raw))
        schema = client.get_schema(lang)
        profiles = client.profiles_list()
        dirty = client.dirty()
        effective_target = target
        ids = {p.id for p in profiles}
        if effective_target.startswith("profile:"):
            pid = effective_target[len("profile:"):]
            if pid not in ids:
                effective_target = "global"
        values = self._fetch_values_with_client(client, effective_target, schema)
        return (props, lang, schema, profiles, dirty, effective_target, values)

    def _connect_worker(self, target: str) -> tuple:
        client = ControlClient()
        try:
            pack = self._connect_pack(client, target)
        except BaseException:
            try:
                client.close()
            except Exception:
                pass
            raise
        return (client, *pack)

    def _apply_connected(self, pack: tuple) -> None:
        client, props, lang, schema, profiles, dirty, effective_target, values = pack
        self.client = client
        self._bind_client_signals()
        self.ui_lang = set_language(lang)
        self.safe_mode = bool(props.get("SafeMode", props.get("safe_mode", False)))
        self.dirty_flag = bool(props.get("Dirty", props.get("dirty", False)))
        self.schema = schema
        self.profiles = profiles
        self.dirty_map = dirty
        if effective_target != self.target:
            self.target = effective_target
            self._target_gen += 1
        self.values = values
        self.available = True
        self._restarting = False
        self.final_exit_code = 0
        self._startup_error = None

    def _build_loading(self) -> None:
        toolbar = Adw.ToolbarView()
        header = Adw.HeaderBar()
        toolbar.add_top_bar(header)
        page = Adw.StatusPage()
        page.set_title(_("app-name"))
        page.set_icon_name("preferences-system-symbolic")
        page.set_description(_("retry-connecting"))
        set_a11y(page, _("app-name"), _("retry-connecting"))
        toolbar.set_content(page)
        self.toolbar = toolbar
        self.header = header
        self.status_button = None
        self._status_label = None
        self._retry_button = None
        self.set_content(toolbar)
        self.set_title(_("app-name"))

    def _start_connect(self) -> None:
        def work():
            return self._connect_worker(self.target)

        def done(pack):
            if not self._alive:
                return
            self._apply_connected(pack)
            self._startup_settled = True
            self._build_main()
            GLib.idle_add(self.focus_initial)

        def fail(exc):
            if not self._alive:
                return
            self._startup_error = exc
            self.available = False
            self.final_exit_code = 3
            self._startup_settled = True
            self._build_unavailable(self._error_text(exc))
            if not isinstance(exc, ControlError):
                traceback.print_exc()

        self.run_async(work, done, fail)

    def _fetch_values_with_client(self, client: ControlClient, target: str,
                                  schema: S.Schema) -> dict[str, Any]:
        eff = client.get_effective({}, [], schema)
        values = {path: r.value for path, r in eff.items()}
        if target.startswith("profile:"):
            layer = client.get_layer(target, schema)
            values.update(layer)
        return values

    def _fetch_values_sync(self, target: str) -> dict[str, Any]:
        assert self.client is not None and self.schema is not None
        return self._fetch_values_with_client(self.client, target, self.schema)

    # ---- chrome / build -------------------------------------------------------------------------
    def _teardown_pages(self) -> None:
        for page in self.pages:
            try:
                page.shutdown()
            except Exception:
                traceback.print_exc()
        self.pages = []
        self.page_by_id = {}
        self.row_page = {}
        self.rows_by_key = {}
        self._sidebar_rows = {}
        self._row_pages = {}
        self._page_counts = {}
        self._cancel_all_edit_timers()
        self._edits = {}
        self._edit_waiters = []

    def _build_main(self) -> None:
        self._teardown_pages()
        self._refresh_epoch += 1
        self._has_main = True
        self.final_exit_code = 0
        self._status_text = None
        self._status_kind = "idle"
        self._status_detail = ""
        self.set_language_now()

        self.toolbar = Adw.ToolbarView()
        self.header = Adw.HeaderBar()
        self.title_widget = Adw.WindowTitle(title="", subtitle=None)
        self.header.set_title_widget(self.title_widget)

        self.target_dropdown = make_dropdown([])
        self.target_dropdown.set_valign(Gtk.Align.CENTER)
        self.target_dropdown.set_size_request(220, -1)
        set_a11y(self.target_dropdown, _("target-label"), _("target-description"))
        self.target_dropdown.set_tooltip_text(_("target-description"))
        self.target_dropdown.connect("notify::selected", self._on_target_selected)
        self.target_dropdown.connect("map", lambda _d: self._sync_target_a11y())
        self.header.pack_start(self.target_dropdown)

        self.search_entry = Gtk.SearchEntry()
        self.search_entry.set_placeholder_text(_("search-placeholder"))
        self.search_entry.set_size_request(200, -1)
        self.search_entry.set_valign(Gtk.Align.CENTER)
        set_a11y(self.search_entry, _("search-label"), _("search-help"))
        self.search_entry.set_tooltip_text(_("search-help"))
        self.search_entry.connect("search-changed", self._on_search_changed)
        self.search_entry.connect("activate", self._on_search_activate)
        self.search_entry.connect("stop-search", self._on_search_stop)
        self.header.pack_start(self.search_entry)

        self.save_button = Gtk.Button(label=_("save"))
        self.save_button.set_action_name("win.save")
        self.save_button.set_tooltip_text(_("save-help"))
        set_a11y(self.save_button, _("save"), _("save-help"))
        self.header.pack_end(self.save_button)

        self.revert_button = Gtk.Button(label=_("revert"))
        self.revert_button.set_action_name("win.revert")
        self.revert_button.set_tooltip_text(_("revert-help"))
        set_a11y(self.revert_button, _("revert"), _("revert-help"))
        self.header.pack_end(self.revert_button)

        self.menu_button = Gtk.MenuButton()
        self.menu_button.set_icon_name("open-menu-symbolic")
        self.menu_button.set_tooltip_text(_("menu"))
        set_a11y(self.menu_button, _("menu"), _("menu-help"))
        pop = Gtk.Popover()
        box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=4)
        box.set_margin_top(8)
        box.set_margin_bottom(8)
        box.set_margin_start(8)
        box.set_margin_end(8)
        box.append(self._popover_button(_("reload"), _("reload-help"), self._on_reload))
        box.append(self._popover_button(_("diagnostics-menu"), _("diagnostics-menu-help"), self._open_diagnostics))
        box.append(self._popover_button(_("about"), _("about-help"), self._show_about))
        pop.set_child(box)
        self.menu_button.set_popover(pop)
        self.popover = pop
        self.header.pack_end(self.menu_button)

        self.banner = Adw.Banner(title=_("safe-mode-banner"))
        set_a11y(self.banner, _("safe-mode-banner"), _("safe-mode-banner"))

        self.toolbar.add_top_bar(self.header)
        self.toolbar.add_top_bar(self.banner)
        self._set_banner(bool(self.safe_mode and not self._restarting))

        self.sidebar_list = Gtk.ListBox()
        self.sidebar_list.set_selection_mode(Gtk.SelectionMode.SINGLE)
        sidebar_key = Gtk.EventControllerKey()
        sidebar_key.set_propagation_phase(Gtk.PropagationPhase.CAPTURE)
        sidebar_key.connect("key-pressed", self._on_sidebar_key)
        self.sidebar_list.add_controller(sidebar_key)
        self.sidebar_list.add_css_class("navigation-sidebar")
        set_a11y(self.sidebar_list, _("pages-label"), _("pages-help"))
        self.sidebar_list.connect("row-selected", self._on_sidebar_selected)
        self.sidebar_list.connect("row-activated", self._on_sidebar_activated)
        sidebar_scroll = Gtk.ScrolledWindow()
        sidebar_scroll.set_policy(Gtk.PolicyType.NEVER, Gtk.PolicyType.AUTOMATIC)
        sidebar_scroll.set_size_request(210, -1)
        sidebar_scroll.set_vexpand(True)
        sidebar_scroll.set_child(self.sidebar_list)

        self.stack = Gtk.Stack()
        self.stack.set_transition_type(Gtk.StackTransitionType.CROSSFADE)
        self.stack.set_hexpand(True)
        self.stack.set_vexpand(True)

        content = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=0)
        content.append(sidebar_scroll)
        sep = Gtk.Separator(orientation=Gtk.Orientation.VERTICAL)
        content.append(sep)
        content.append(self.stack)
        self.toolbar.set_content(content)

        status_box = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=6)
        status_box.set_margin_top(4)
        status_box.set_margin_bottom(4)
        status_box.set_margin_start(8)
        status_box.set_margin_end(8)
        self.status_button = Gtk.Button()
        self.status_button.add_css_class("flat")
        self.status_button.set_halign(Gtk.Align.START)
        self.status_button.set_hexpand(True)
        lbl = Gtk.Label(xalign=0.0)
        lbl.set_ellipsize(Pango.EllipsizeMode.END)
        lbl.set_hexpand(True)
        self._status_label = lbl
        self.status_button.set_child(lbl)
        self.status_button.connect("clicked", lambda _b: self._show_status_dialog())
        status_box.append(self.status_button)
        self.toolbar.add_bottom_bar(status_box)

        self._build_pages()
        self._update_target_options(self.profiles)
        self._apply_initial_values()
        self._update_status_button()
        self._update_actions()
        # Page-specific data (profiles pins/layers, dictionaries, symbols, commands, cues,
        # extensions, voices) is fetched off the UI thread after the window is built.
        self.request_refresh(None, immediate=True)

        self.set_content(self.toolbar)
        self.set_title(_("window-title", page=_( "app-name"), app=_("app-name")))

        page_id = None
        if self._initial_page:
            page_id = self._resolve_page_id(self._initial_page)
        if page_id is None:
            if self.current_page_id in self.page_by_id:
                page_id = self.current_page_id
            elif self.pages:
                page_id = self.pages[0].id
        if page_id:
            self._show_page_by_id(page_id, from_sidebar=False, focus=False)
        self._install_page_accels()
        self._initial_page = None

    def set_language_now(self) -> None:
        self.ui_lang = set_language(self.ui_lang)

    def _bind_client_signals(self) -> None:
        if self.client is None:
            return
        if self._signals_client is self.client:
            return
        self._signals_client = self.client
        self.client.on_changed(self._on_changed)
        self.client.on_properties(self._on_properties)
        self.client.on_owner_changed(self._on_owner_changed)

    def _close_client(self) -> None:
        client = self.client
        self.client = None
        self._signals_client = None
        if client is not None:
            try:
                client.close()
            except Exception:
                pass

    def _set_banner(self, on: bool) -> None:
        if self.banner is None:
            return
        self.banner.set_revealed(bool(on))
        self.banner.set_visible(bool(on))

    def _popover_button(self, label: str, description: str, callback) -> Gtk.Button:
        btn = Gtk.Button(label=label)
        btn.add_css_class("flat")
        set_a11y(btn, label, description)
        btn.set_tooltip_text(description)

        def clicked(_b):
            try:
                if self.popover is not None:
                    self.popover.popdown()
            except Exception:
                pass
            callback()

        btn.connect("clicked", clicked)
        return btn

    # ---- page allocation ------------------------------------------------------------------------
    def _build_pages(self) -> None:
        assert self.schema is not None
        schema = self.schema
        fixed = [
            GeneralPage(self), SpeechPage(self), EchoPage(self), VerbosityPage(self),
            KeyboardPage(self), ProfilesPage(self), DictionariesPage(self), SymbolsPage(self),
            CuesPage(self), ExtensionsPage(self),
        ]
        adv_page = AdvancedPage(self)
        after = [DiagnosticsPage(self), ViewerPage(self)]
        known_fixed = fixed + after + [adv_page]

        claims: dict[str, Page] = {}
        for page in known_fixed:
            for path in page.claim_paths:
                claims.setdefault(path, page)
        hosts: dict[str, Page] = {}
        for page in known_fixed:
            for section in page.host_sections:
                hosts.setdefault(section, page)
        ext_page = next(p for p in fixed if p.id == "extensions")

        buckets: dict[str, list[S.KeyDef]] = {p.id: [] for p in known_fixed}
        auto_sections: dict[str, list[S.KeyDef]] = {}
        for defn in schema.keys:
            page = claims.get(defn.path)
            if page is None:
                page = hosts.get(defn.section)
            if page is None and defn.path.startswith("ext."):
                page = ext_page
            if page is None and defn.is_advanced:
                page = adv_page
            if page is not None:
                buckets[page.id].append(defn)
            else:
                auto_sections.setdefault(defn.section, []).append(defn)

        auto_pages: list[Page] = []
        for section in schema.sections:
            keys = auto_sections.get(section)
            if not keys:
                continue
            title = schema.section_title(section) or _("group-other")
            pid = "auto-" + _slug(section)
            if pid in buckets or pid in self.page_by_id:
                pid += "-section"
            page = Page(self, page_id=pid, title=title)
            page.host_sections = {section}
            page.schema_keys = keys
            auto_pages.append(page)
            buckets[pid] = keys

        order: list[Page] = list(fixed) + auto_pages + list(after) + [adv_page]
        for page in order:
            keys = buckets.get(page.id, [])
            if (page.id in ("echo", "verbosity", "advanced") or page.id.startswith("auto-")) and not keys:
                continue
            if page.id == "advanced" and not keys:
                continue
            page.build(keys)
            self.pages.append(page)
            self.page_by_id[page.id] = page
            if self.stack is not None:
                self.stack.add_named(page.widget, page.id)
            row = Gtk.ListBoxRow()
            label = Gtk.Label(xalign=0.0)
            label.set_text(page.title())
            label.set_margin_top(9)
            label.set_margin_bottom(9)
            label.set_margin_start(12)
            label.set_margin_end(12)
            row.set_child(label)
            title = page.title()
            set_a11y(row, title, _("page-open-description", page=title))
            if self.sidebar_list is not None:
                self.sidebar_list.append(row)
            self._sidebar_rows[page.id] = row
            self._row_pages[row] = page.id

    # ---- initial values / target ----------------------------------------------------------------
    def _apply_initial_values(self) -> None:
        dirty_keys = set((self.dirty_map or {}).get(self.target, []))
        for page in self.pages:
            page.apply_values(self.values, dirty_keys, set())
        self._apply_target_state()
        diag_page = self.page_by_id.get("diagnostics")
        if diag_page is not None:
            diag_page.apply(self.safe_mode)
        self._set_banner(bool(self.safe_mode and not self._restarting))

    def _update_target_options(self, profiles: list[S.ProfileInfo]) -> bool:
        dropdown = self.target_dropdown
        if dropdown is None:
            return False
        opts: list[tuple[str, str]] = [("", _("target-global"))]
        for p in profiles:
            opts.append((p.id, _("target-profile", name=p.name)))
        self._target_options = opts
        labels = [label for _value, label in opts]
        target_id = self.target[len("profile:"):] if self.target.startswith("profile:") else ""
        idx = 0
        for i, (val, _label) in enumerate(opts):
            if val == target_id:
                idx = i
                break
        reset = False
        if target_id and not any(val == target_id for val, _l in opts):
            self.target = "global"
            self._target_gen += 1
            idx = 0
            reset = True
        self._updating_target = True
        try:
            dropdown.set_model(Gtk.StringList.new(labels))
            if opts:
                dropdown.set_selected(idx)
        finally:
            self._updating_target = False
        self._sync_target_a11y()
        return reset

    def _sync_target_a11y(self) -> None:
        dropdown = self.target_dropdown
        if dropdown is None:
            return
        idx = int(dropdown.get_selected())
        cur = self._target_options[idx][1] if 0 <= idx < len(self._target_options) else ""
        name = f"{_('target-label')}: {cur}" if cur else _("target-label")
        set_a11y(dropdown, name, _("target-description"))
        dropdown.set_tooltip_text(_("target-description"))

    def _on_target_selected(self, dropdown, _pspec) -> None:
        if self._updating_target:
            return
        idx = int(dropdown.get_selected())
        if not (0 <= idx < len(self._target_options)):
            return
        value = self._target_options[idx][0]
        new_target = "global" if value == "" else "profile:" + value
        if new_target == self.target:
            return
        self.target = new_target
        self._target_gen += 1
        self._sync_target_a11y()
        self._apply_target_state()
        self.request_refresh({"settings"}, immediate=True)

    def _apply_target_state(self) -> None:
        is_global = self.target == "global"
        allowed = bool(self.available)
        for page in self.pages:
            try:
                page.set_target_state(is_global, self.safe_mode, allowed)
            except Exception:
                traceback.print_exc()

    def _skip_keys(self) -> set[str]:
        skip: set[str] = set()
        for key, rec in self._edits.items():
            if rec.get("pending") is not None or rec.get("inflight"):
                if rec.get("target") == self.target and rec.get("gen") == self._target_gen:
                    skip.add(key)
        return skip

    # ---- rows / edit pipeline -------------------------------------------------------------------
    def attach_row(self, page: Page, row: RowEditor) -> None:
        key = row.defn.path
        if key in self.rows_by_key:
            print(f"gorca-settings: duplicate schema row {key}", file=sys.stderr)
            return
        self.row_page[key] = page
        self.rows_by_key[key] = row

    def on_row_change(self, row: RowEditor, value: Any, immediate: bool) -> None:
        if not self.available or self.editing_blocked(row):
            row.set_value(row.server_value)
            return
        key = row.defn.path
        rec = self._edits.get(key)
        if rec is None:
            rec = {"timer": 0, "pending": None, "inflight": False, "target": None,
                   "gen": 0, "rev": 0}
            self._edits[key] = rec
        self._edit_rev += 1
        self._state_rev += 1
        rec["pending"] = copy.deepcopy(value)
        rec["target"] = self.target
        rec["gen"] = self._target_gen
        rec["rev"] = self._edit_rev
        if rec["timer"]:
            try:
                GLib.source_remove(rec["timer"])
            except Exception:
                pass
            rec["timer"] = 0
        if immediate and not rec["inflight"] and not self._edits_blocked():
            self._send_edit(key)
        else:
            rec["timer"] = GLib.timeout_add(100, self._flush_edit, key)

    def editing_blocked(self, row: RowEditor) -> bool:
        if self.safe_mode and self.target != "global":
            return True
        if self.target != "global" and row.defn.is_base:
            return True
        return False

    def _edits_blocked(self) -> bool:
        return bool(self._busy_ops & EDIT_BLOCK_OPS)

    def _has_busy_edits(self) -> bool:
        return any(
            rec.get("pending") is not None or rec.get("inflight") or rec.get("timer")
            for rec in self._edits.values()
        )

    def _flush_edit(self, key: str) -> bool:
        rec = self._edits.get(key)
        if rec is None:
            return False
        rec["timer"] = 0
        if self._edits_blocked():
            rec["timer"] = GLib.timeout_add(100, self._flush_edit, key)
            return False
        if rec.get("pending") is not None and not rec.get("inflight"):
            self._send_edit(key)
        return False

    def _schedule_pending_edits(self) -> None:
        if self._edits_blocked():
            return
        for key, rec in list(self._edits.items()):
            if rec.get("pending") is not None and not rec.get("inflight") and not rec.get("timer"):
                rec["timer"] = GLib.timeout_add(100, self._flush_edit, key)

    def _clear_committed_dirty(self, committed_rev: int | None = None) -> None:
        """Clear dirty state for committed edits while preserving edits made during the call."""
        self.dirty_map = {}
        keep: set[str] = set()
        for key, rec in list(self._edits.items()):
            rev = int(rec.get("rev", 0))
            pending = rec.get("pending") is not None
            inflight = bool(rec.get("inflight"))
            if (committed_rev is not None and rev > committed_rev) or pending or inflight:
                keep.add(key)
                continue
            rec["pending"] = None
            if not rec.get("timer"):
                self._edits.pop(key, None)
        for key, row in self.rows_by_key.items():
            row.set_dirty(key in keep)
        self._set_dirty(bool(keep))
        self._schedule_pending_edits()

    def _send_edit(self, key: str) -> None:
        rec = self._edits.get(key)
        if rec is None:
            return
        value = rec.get("pending")
        if value is None or rec.get("inflight") or self._edits_blocked():
            return
        target = rec.get("target") or self.target
        gen = rec.get("gen", self._target_gen)
        row = self.rows_by_key.get(key)
        if row is None or self.client is None:
            rec["pending"] = None
            return
        ty = row.defn.ty
        rec["pending"] = None
        rec["inflight"] = True
        client = self.client

        def work():
            return client.set_value(target, key, ty, copy.deepcopy(value))

        def done(diags):
            rec["inflight"] = False
            self._state_rev += 1
            current = self.target == target and self._target_gen == gen
            if self.app is not None and self._alive:
                err = self.handle_diags(diags)
                if err:
                    if current and row is not None:
                        row.set_value(row.server_value)
                        row.set_dirty(path_dirty(self.dirty_map, target, key))
                else:
                    if current and row is not None:
                        row.server_value = copy.deepcopy(value)
                        row.set_dirty(True)
                        if not self.dirty_flag:
                            self._set_dirty(True)
                    if self._status_kind == "error":
                        self._status_text = None
                        self._status_kind = "idle"
                        self._status_detail = ""
                        self._update_status_button()
                    self.request_refresh({"settings"})
                if rec.get("pending") is not None:
                    if not rec["inflight"] and not rec["timer"]:
                        rec["timer"] = GLib.timeout_add(100, self._flush_edit, key)
                else:
                    if not rec["inflight"] and not rec["timer"]:
                        self._edits.pop(key, None)
                self._check_edit_waiters()

        def fail(exc):
            rec["inflight"] = False
            self._state_rev += 1
            if self.target == target and self._target_gen == gen and row is not None:
                row.set_value(row.server_value)
            self._handle_exception(exc, focus_status=True)
            if rec.get("pending") is not None and not rec["inflight"]:
                self._send_edit(key)
            else:
                if not rec["inflight"]:
                    self._edits.pop(key, None)
            self._check_edit_waiters()

        self.run_async(work, done, fail)

    def _cancel_all_edit_timers(self) -> None:
        for rec in self._edits.values():
            if rec.get("timer"):
                try:
                    GLib.source_remove(rec["timer"])
                except Exception:
                    pass
                rec["timer"] = 0

    def _flush_all_edits(self) -> None:
        for key, rec in list(self._edits.items()):
            if rec.get("timer"):
                try:
                    GLib.source_remove(rec["timer"])
                except Exception:
                    pass
                rec["timer"] = 0
            if rec.get("pending") is not None and not rec.get("inflight"):
                self._send_edit(key)

    def _discard_pending_edits(self) -> None:
        for key, rec in list(self._edits.items()):
            if rec.get("timer"):
                try:
                    GLib.source_remove(rec["timer"])
                except Exception:
                    pass
                rec["timer"] = 0
            rec["pending"] = None
            if not rec.get("inflight"):
                self._edits.pop(key, None)

    def _edits_idle(self) -> bool:
        return all(
            rec.get("pending") is None and not rec.get("inflight") and not rec.get("timer")
            for rec in self._edits.values()
        )

    def _check_edit_waiters(self) -> None:
        if self._edit_waiters and self._edits_idle():
            waiters = self._edit_waiters
            self._edit_waiters = []
            for cb in waiters:
                try:
                    cb()
                except Exception:
                    traceback.print_exc()

    def _run_after_edits(self, fn: Callable[[], None], flush: bool) -> None:
        if flush:
            self._flush_all_edits()
        else:
            self._discard_pending_edits()
        if self._edits_idle():
            fn()
        else:
            self._edit_waiters.append(fn)

    # ---- async plumbing -------------------------------------------------------------------------
    def run_async(self, fn: Callable[[], Any], on_ok: Callable[[Any], None] | None = None,
                  on_err: Callable[[BaseException], None] | None = None) -> None:
        def worker():
            try:
                result = fn()
            except BaseException as exc:  # noqa: BLE001
                GLib.idle_add(self._dispatch_err, on_err, exc)
            else:
                GLib.idle_add(self._dispatch_ok, on_ok, result)

        if not self._pool.submit(worker):
            GLib.idle_add(
                self._dispatch_err,
                on_err,
                ControlError("busy", "settings worker queue is full", "Busy"),
            )

    def _dispatch_ok(self, on_ok, result) -> bool:
        if not self._alive:
            return False
        if on_ok is not None:
            try:
                on_ok(result)
            except ControlError as exc:
                self._handle_exception(exc, focus_status=True)
            except Exception as exc:  # noqa: BLE001
                self._handle_exception(exc, focus_status=True)
        return False

    def _dispatch_err(self, on_err, exc) -> bool:
        if not self._alive:
            return False
        if on_err is not None:
            try:
                on_err(exc)
            except Exception as exc2:  # noqa: BLE001
                self._handle_exception(exc2, focus_status=True)
        else:
            self._handle_exception(exc, focus_status=True)
        return False

    def _error_text(self, exc: BaseException) -> str:
        if isinstance(exc, ControlError):
            key = ERROR_KIND_KEYS.get(exc.kind, "err-failed")
            return _(key)
        return _("err-failed")

    def show_exception(self, exc: BaseException, focus_status: bool = True) -> None:
        self._handle_exception(exc, focus_status=focus_status)

    def _handle_exception(self, exc: BaseException, focus_status: bool = True) -> None:
        if isinstance(exc, ControlError):
            text = self._error_text(exc)
            detail = f"{exc.kind}: {exc.message}" if exc.message else exc.kind
            if exc.kind == "unavailable":
                self.available = False
                self.final_exit_code = 3
                self._apply_target_state()
                self._update_actions()
                if not self._has_main:
                    self._build_unavailable(text)
                    return
                if self._restarting:
                    return
                self.show_status(_("status-error", message=text), kind="error",
                                 detail=detail, focus=focus_status)
                return
            self.show_status(_("status-error", message=text), kind="error",
                             detail=detail, focus=focus_status)
            if exc.kind in ("busy", "timeout") and self.available:
                self.request_refresh({"settings"}, immediate=False)
            return
        traceback.print_exception(type(exc), exc, exc.__traceback__)
        self.show_status(_("status-error", message=str(exc)), kind="error",
                         detail=str(exc), focus=focus_status)

    # ---- diagnostics / status -------------------------------------------------------------------
    @staticmethod
    def _diag_line(d: S.Diag) -> str:
        return f"{d.path}: {d.message}" if d.path else d.message

    def handle_diags(self, diags, success_text: str | None = None,
                     success_kind: str = "info") -> bool:
        items = list(diags or [])
        errors = S.diag_errors(items)
        warnings = S.diag_warnings(items)
        detail = "\n".join(self._diag_line(d) for d in items)
        if errors:
            self.show_status(_("status-error", message=errors[0].message), kind="error",
                             detail=detail or errors[0].message, focus=True)
            return True
        if warnings:
            self.show_status(_("status-warning", message=warnings[0].message), kind="warning",
                             detail=detail or warnings[0].message, focus=False)
            return False
        if success_text:
            self.show_status(success_text, kind=success_kind, detail=detail or success_text)
        return False

    def show_status(self, text: str, kind: str = "info", detail: str | None = None,
                    focus: bool = False) -> None:
        self._status_text = text
        self._status_kind = kind
        self._status_detail = detail if detail is not None else ""
        self._update_status_button()
        if focus:
            self._focus_status()

    def _focus_status(self) -> None:
        btn = self.status_button
        if btn is None or not self._alive:
            return

        def do_focus():
            try:
                btn.grab_focus()
            except Exception:
                pass
            return False

        try:
            btn.grab_focus()
        except Exception:
            pass
        GLib.idle_add(do_focus)

    def _update_status_button(self) -> None:
        btn = self.status_button
        if btn is None:
            return
        if self._status_text is not None:
            text = self._status_text
            detail = self._status_detail
        else:
            text = _("status-unsaved") if self.dirty_flag else _("status-ready")
            detail = ""
        if self._status_label is not None:
            self._status_label.set_text(text)
        desc = _("status-help")
        if detail:
            desc += " " + detail
        set_a11y(btn, text, desc)
        btn.set_tooltip_text(desc)

    def _set_dirty(self, dirty: bool) -> None:
        old = self.dirty_flag
        self.dirty_flag = bool(dirty)
        if self.dirty_flag != old:
            if self.dirty_flag and self._status_kind in ("idle", "info"):
                self._status_text = None
                self._status_kind = "idle"
                self._status_detail = ""
            elif not self.dirty_flag and self._status_text == _("status-unsaved"):
                self._status_text = None
                self._status_kind = "idle"
                self._status_detail = ""
            self._update_status_button()
            self._update_actions()

    def _show_status_dialog(self) -> None:
        if self._status_text is not None:
            text = self._status_text
            detail = self._status_detail
        else:
            text = _("status-unsaved") if self.dirty_flag else _("status-ready")
            detail = ""
        body = text
        if detail and detail != text:
            body = text + "\n\n" + detail
        dialog = Adw.AlertDialog()
        dialog.set_title(_("status-dialog-title"))
        dialog.set_body(body)
        dialog.add_response("close", _("close"))
        dialog.set_close_response("close")
        dialog.set_default_response("close")
        set_a11y(dialog, _("status-dialog-title"), body)
        self._decorate_dialog_button(dialog, _("close"), _("dialog-close-help"))
        self._present_dialog(dialog, self.status_button)

    def _decorate_dialog_button(self, dialog: Adw.AlertDialog, label: str, desc: str) -> None:
        try:
            child = dialog.get_child()
        except Exception:
            child = None
        if child is None:
            return
        for w in descendants(child):
            if isinstance(w, Gtk.Button):
                try:
                    if w.get_label() == label:
                        set_a11y(w, label, desc)
                except Exception:
                    pass

    def _present_dialog(self, dialog: Adw.AlertDialog, opener: Gtk.Widget | None = None) -> None:
        if opener is None:
            try:
                opener = self.get_focus()
            except Exception:
                opener = None

        def closed(_d):
            if opener is not None and self._alive:
                def refocus():
                    try:
                        opener.grab_focus()
                    except Exception:
                        pass
                    return False

                GLib.idle_add(refocus)

        dialog.connect("closed", closed)
        dialog.present(self)

    def show_confirm(self, title: str, body: str, confirm_label: str,
                     on_confirm: Callable[[], None], opener: Gtk.Widget | None = None,
                     confirm_desc: str | None = None) -> None:
        dialog = Adw.AlertDialog()
        dialog.set_title(title)
        dialog.set_body(body)
        dialog.add_response("cancel", _("cancel"))
        dialog.add_response("confirm", confirm_label)
        dialog.set_close_response("cancel")
        dialog.set_default_response("cancel")
        set_a11y(dialog, title, body)
        self._decorate_dialog_button(dialog, _("cancel"), _("dialog-cancel-help"))
        self._decorate_dialog_button(dialog, confirm_label, confirm_desc or _("dialog-confirm-help"))

        def response(_d, resp):
            if resp == "confirm":
                on_confirm()

        dialog.connect("response", response)
        self._present_dialog(dialog, opener)

    def _show_about(self) -> None:
        dialog = Adw.AlertDialog()
        dialog.set_title(_("about-title"))
        dialog.set_body(_("about-body") + "\n" + f"{APP_NAME} {APP_VERSION}")
        dialog.add_response("close", _("close"))
        dialog.set_close_response("close")
        dialog.set_default_response("close")
        set_a11y(dialog, _("about-title"), _("about-body"))
        self._decorate_dialog_button(dialog, _("close"), _("dialog-close-help"))
        self._present_dialog(dialog, self.menu_button)

    def confirm_restart(self) -> None:
        opener = None
        try:
            opener = self.get_focus()
        except Exception:
            pass
        self.show_confirm(
            _("diag-restart-title"), _("diag-restart-body"),
            _("diag-restart-confirm"), self.restart_service, opener,
            confirm_desc=_("diag-restart-help"),
        )

    def restart_service(self) -> None:
        if not self.available or self.client is None:
            return
        if "restart" in self._busy_ops:
            return
        self._busy_ops.add("restart")
        self._update_actions()
        client = self.client

        def done(diags):
            self._busy_ops.discard("restart")
            self._update_actions()
            if self.handle_diags(diags):
                self._restarting = False
                return
            self._restarting = True
            self.show_status(_("diag-restarting"), kind="warning",
                             detail=_("diag-restart-body"), focus=False)
            self._set_banner(bool(self.safe_mode))

        self.run_async(client.restart, done)

    # ---- refresh pipeline -----------------------------------------------------------------------
    def request_refresh(self, kinds: set[str] | None = None, immediate: bool = False) -> None:
        if not self._alive or not self.available:
            return
        if kinds is None:
            self._refresh_all = True
        else:
            self._refresh_kinds |= set(kinds)
        if self._refresh_worker_active:
            return
        if self._refresh_timer:
            if not immediate:
                return
            try:
                GLib.source_remove(self._refresh_timer)
            except Exception:
                pass
            self._refresh_timer = 0
        self._refresh_timer = GLib.timeout_add(0 if immediate else 60, self._start_refresh)

    def _start_refresh(self) -> bool:
        self._refresh_timer = 0
        if not self._alive or not self.available or self._refresh_worker_active:
            return False
        kinds = None if self._refresh_all else set(self._refresh_kinds)
        self._refresh_all = False
        self._refresh_kinds = set()
        self._refresh_worker_active = True
        client = self.client
        schema = self.schema
        target = self.target
        gen = self._target_gen
        epoch = self._refresh_epoch
        state_rev = self._state_rev
        lang = self.ui_lang
        pages = list(self.pages)
        assert client is not None and schema is not None

        def work():
            props = client.get_properties()
            profiles = client.profiles_list()
            dirty = client.dirty()
            values: dict[str, Any] = {}
            values_error: BaseException | None = None
            try:
                values = self._fetch_values_with_client(client, target, schema)
            except BaseException as exc:  # noqa: BLE001
                values_error = exc
            page_data: dict[str, Any] = {}
            page_errors: dict[str, BaseException] = {}
            for page in pages:
                if not self._page_needs_fetch(page, kinds):
                    continue
                fetch = getattr(page, "fetch", None)
                if fetch is None:
                    continue
                try:
                    page_data[page.id] = fetch(client)
                except BaseException as exc:  # noqa: BLE001
                    page_errors[page.id] = exc
            return {
                "epoch": epoch, "state_rev": state_rev, "kinds": kinds,
                "lang": lang, "target": target, "gen": gen,
                "props": props, "profiles": profiles, "dirty": dirty,
                "values": values, "values_error": values_error,
                "page_data": page_data, "page_errors": page_errors,
            }

        def done(result):
            self._refresh_worker_active = False
            if not self._alive:
                return
            self._apply_refresh(result)
            self._maybe_schedule_refresh()

        def fail(exc):
            self._refresh_worker_active = False
            if not self._alive:
                return
            self._handle_exception(exc, focus_status=False)
            self._maybe_schedule_refresh()

        self.run_async(work, done, fail)
        return False

    def _maybe_schedule_refresh(self) -> None:
        if not self._alive or not self.available or self._refresh_worker_active:
            return
        if (self._refresh_all or self._refresh_kinds) and not self._refresh_timer:
            self._refresh_timer = GLib.timeout_add(0, self._start_refresh)

    @staticmethod
    def _page_needs_fetch(page: Page, kinds: set[str] | None) -> bool:
        needed = PAGE_FETCH_KINDS.get(page.id)
        if needed is None:
            return False
        if kinds is None:
            return True
        return bool(needed & kinds)

    def _apply_refresh(self, result: dict[str, Any]) -> None:
        if result.get("epoch") != self._refresh_epoch:
            return
        if result.get("state_rev") != self._state_rev:
            # A local edit/save changed state while this refresh was in flight; refetch instead
            # of applying a stale snapshot over the newer local state.
            self.request_refresh(result.get("kinds"), immediate=True)
            return
        props = result.get("props") or {}
        raw_lang = props.get("UiLanguage") or props.get("ui_language")
        if raw_lang is not None and _norm_lang(str(raw_lang)) != self.ui_lang:
            self._relanguage(str(raw_lang))
            return
        if "SafeMode" in props or "safe_mode" in props:
            self.safe_mode = bool(props.get("SafeMode", props.get("safe_mode", False)))
            self._set_banner(bool(self.safe_mode and not self._restarting))
            diag_page = self.page_by_id.get("diagnostics")
            if diag_page is not None:
                try:
                    diag_page.apply(self.safe_mode)
                except Exception:
                    pass
        profiles = list(result.get("profiles") or [])
        self.profiles = profiles
        reset_target = self._update_target_options(profiles)
        if reset_target:
            self.request_refresh({"settings"}, immediate=True)
            return
        if result.get("target") != self.target or result.get("gen") != self._target_gen:
            self.request_refresh({"settings"}, immediate=False)
            return
        for pid, data in (result.get("page_data") or {}).items():
            page = self.page_by_id.get(pid)
            if page is None:
                continue
            try:
                page.apply(data)
            except Exception:
                traceback.print_exc()
        page_errors = result.get("page_errors") or {}
        if page_errors:
            first = next(iter(page_errors.values()))
            if isinstance(first, ControlError) and first.kind == "unavailable":
                self._handle_exception(first, focus_status=False)
                return
            if isinstance(first, ControlError) and first.kind in ("not-found", "invalid"):
                pass
            else:
                self.show_status(_("status-error", message=self._error_text(first)), kind="error",
                                 detail=str(first), focus=False)
        values_error = result.get("values_error")
        if values_error is not None:
            if isinstance(values_error, ControlError) and values_error.kind in ("invalid", "not-found"):
                if self.target != "global":
                    self.target = "global"
                    self._target_gen += 1
                    self._update_target_options(self.profiles)
                    self.request_refresh({"settings"}, immediate=True)
                    return
            self._handle_exception(values_error, focus_status=False)
            return
        self.dirty_map = dict(result.get("dirty") or {})
        self.values = dict(result.get("values") or {})
        dirty_keys = set((self.dirty_map or {}).get(self.target, []))
        skip = self._skip_keys()
        for page in self.pages:
            page.apply_values(self.values, dirty_keys, skip)
        # Root properties are authoritative for safe mode; re-apply after page data so a page
        # fetch can never flip the banner-dependent switch back.
        diag_page = self.page_by_id.get("diagnostics")
        if diag_page is not None and ("SafeMode" in props or "safe_mode" in props):
            try:
                diag_page.apply(self.safe_mode)
            except Exception:
                pass
        self._apply_target_state()
        busy_edits = any(
            rec.get("pending") is not None or rec.get("inflight") for rec in self._edits.values()
        )
        server_dirty = bool(props.get("Dirty", self.dirty_flag))
        self._set_dirty(server_dirty or busy_edits)
        if "Dirty" not in props:
            self._update_status_button()
        self._update_actions()

    # ---- signal handlers ------------------------------------------------------------------------
    def _on_changed(self, kinds: list[str]) -> None:
        if not self._alive or not self.available:
            return
        self.request_refresh(set(kinds))

    def _on_properties(self, props: dict[str, Any]) -> None:
        if not self._alive:
            return
        raw_lang = props.get("UiLanguage") or props.get("ui_language")
        if raw_lang is not None and _norm_lang(str(raw_lang)) != self.ui_lang:
            self._relanguage(str(raw_lang))
            return
        if "SafeMode" in props or "safe_mode" in props:
            self.safe_mode = bool(props.get("SafeMode", props.get("safe_mode", False)))
            self._set_banner(bool(self.safe_mode and not self._restarting))
            diag_page = self.page_by_id.get("diagnostics")
            if diag_page is not None:
                try:
                    diag_page.apply(self.safe_mode)
                except Exception:
                    pass
            self._apply_target_state()
        if "Dirty" in props:
            self._set_dirty(bool(props["Dirty"]) or self._has_busy_edits())

    def _on_owner_changed(self, owner: str | None) -> None:
        if not self._alive:
            return
        if owner:
            if not self.available and not self._retry_in_progress:
                self._retry_connection()
        else:
            if self.available:
                self.available = False
                self.final_exit_code = 3
                self._apply_target_state()
                self._update_actions()
                if not self._restarting:
                    self.show_status(_("status-error", message=_("err-unavailable")),
                                     kind="error", detail=_("unavailable-body"), focus=False)

    def _relanguage(self, raw_lang: str) -> None:
        new_lang = _norm_lang(raw_lang)
        if new_lang == self.ui_lang:
            return
        old_page = self.current_page_id
        try:
            self.ui_lang = set_language(new_lang)
            self._load_initial()
            self.ui_lang = set_language(new_lang)
            self.available = True
            self.final_exit_code = 0
            self._build_main()
            if old_page and old_page in self.page_by_id:
                self._show_page_by_id(old_page, from_sidebar=False, focus=False)
            GLib.idle_add(self.focus_initial)
        except Exception as exc:  # noqa: BLE001
            self._handle_exception(exc, focus_status=True)

    # ---- page navigation / search ---------------------------------------------------------------
    def _resolve_page_id(self, spec: str) -> str | None:
        spec = spec.strip()
        if not spec:
            return None
        if spec in self.page_by_id:
            return spec
        low = spec.lower()
        for page in self.pages:
            if page.id.lower() == low or page.title().lower() == low:
                return page.id
        for page in self.pages:
            if low in page.id.lower() or low in page.title().lower():
                return page.id
        return None

    def show_page(self, spec: str, focus: bool = False) -> bool:
        pid = self._resolve_page_id(spec)
        if pid is None:
            return False
        self._show_page_by_id(pid, from_sidebar=False, focus=focus)
        return True

    def _show_page_by_id(self, pid: str, from_sidebar: bool = False, focus: bool = False) -> None:
        page = self.page_by_id.get(pid)
        if page is None:
            return
        self.current_page_id = pid
        if self.stack is not None:
            self.stack.set_visible_child_name(pid)
        if self.title_widget is not None:
            self.title_widget.set_title(page.title())
            self.title_widget.update_property([Gtk.AccessibleProperty.LABEL], [page.title()])
        self.set_title(_("window-title", page=page.title(), app=_("app-name")))
        row = self._sidebar_rows.get(pid)
        if row is not None and self.sidebar_list is not None:
            self._updating_sidebar = True
            try:
                if self.sidebar_list.get_selected_row() is not row:
                    self.sidebar_list.select_row(row)
            finally:
                self._updating_sidebar = False
        try:
            page.on_show()
        except Exception:
            traceback.print_exc()
        if focus:
            row_widget = self.stack
            if row_widget is not None:
                try:
                    row_widget.grab_focus()
                except Exception:
                    pass

    def _on_sidebar_selected(self, _listbox, row) -> None:
        if self._updating_sidebar or row is None:
            return
        pid = self._row_pages.get(row)
        if pid and pid != self.current_page_id:
            self._show_page_by_id(pid, from_sidebar=True)

    def _on_sidebar_activated(self, _listbox, row) -> None:
        if row is None:
            return
        pid = self._row_pages.get(row)
        if pid:
            self._show_page_by_id(pid, from_sidebar=True)
            self._focus_page_content()

    def _on_sidebar_key(self, _controller, keyval, _keycode, state) -> bool:
        if keyval in (Gdk.KEY_Tab, Gdk.KEY_ISO_Left_Tab):
            shift = bool(state & Gdk.ModifierType.SHIFT_MASK) or keyval == Gdk.KEY_ISO_Left_Tab
            if shift:
                self._focus_before_sidebar()
            else:
                self._focus_page_content()
            return True
        return False

    def _focus_before_sidebar(self) -> None:
        if self.menu_button is not None:
            try:
                self.menu_button.grab_focus()
                return
            except Exception:
                pass
        self._focus_search()

    def _focus_page_content(self) -> None:
        page = self.page_by_id.get(self.current_page_id or "")
        if page is not None:
            target = _first_focusable(page.widget)
            if target is not None:
                try:
                    target.grab_focus()
                    return
                except Exception:
                    pass
        if self.status_button is not None:
            try:
                self.status_button.grab_focus()
            except Exception:
                pass

    def _visible_page_ids(self) -> list[str]:
        out: list[str] = []
        for page in self.pages:
            row = self._sidebar_rows.get(page.id)
            if row is not None and row.get_visible():
                out.append(page.id)
        return out

    def _step_page(self, delta: int) -> None:
        ids = self._visible_page_ids()
        if not ids:
            return
        if self.current_page_id in ids:
            idx = (ids.index(self.current_page_id) + delta) % len(ids)
        else:
            idx = 0 if delta >= 0 else len(ids) - 1
        self._show_page_by_id(ids[idx], from_sidebar=False)

    def _open_diagnostics(self) -> None:
        self._show_page_by_id("diagnostics", from_sidebar=False)

    def _on_search_changed(self, entry) -> None:
        query = entry.get_text().strip().lower()
        counts: dict[str, int] = {}
        for page in self.pages:
            try:
                n = page.filter_rows(query)
            except Exception:
                n = 0
            counts[page.id] = n
            row = self._sidebar_rows.get(page.id)
            if row is not None:
                if not query:
                    row.set_visible(True)
                else:
                    title_match = query in page.title().lower()
                    row.set_visible(n > 0 or title_match)
        self._page_counts = counts
        if not query:
            if self._status_text in (_("search-no-results"),):
                self.show_status(_("status-ready") if not self.dirty_flag else _("status-unsaved"),
                                 kind="info", detail="", focus=False)
            else:
                self._update_status_button()
            return
        current_visible = False
        row = self._sidebar_rows.get(self.current_page_id or "")
        if row is not None and row.get_visible():
            current_visible = True
        if not current_visible:
            target_id = None
            for page in self.pages:
                if counts.get(page.id, 0) > 0:
                    target_id = page.id
                    break
            if target_id is None:
                for pid in self._visible_page_ids():
                    target_id = pid
                    break
            if target_id is not None:
                self._show_page_by_id(target_id, from_sidebar=False)
            else:
                self.show_status(_("search-no-results"), kind="warning", detail="", focus=False)
        elif all(counts.get(p.id, 0) == 0 for p in self.pages):
            self.show_status(_("search-no-results"), kind="warning", detail="", focus=False)
        else:
            self._update_status_button()

    def _on_search_activate(self, entry) -> None:
        query = entry.get_text().strip().lower()
        if not query:
            return
        pages = [self.page_by_id.get(self.current_page_id)] + [
            p for p in self.pages if p.id != self.current_page_id
        ]
        for page in pages:
            if page is None:
                continue
            row_visible = self._sidebar_rows.get(page.id)
            if row_visible is None or not row_visible.get_visible():
                continue
            for _group, rows in page.units:
                for row in rows:
                    if query in row.search_text:
                        self._show_page_by_id(page.id, from_sidebar=False)
                        row.focus()
                        return
            for text, focus_cb in page.custom_search_rows():
                if query in text:
                    self._show_page_by_id(page.id, from_sidebar=False)
                    focus_cb()
                    return
        for page in pages:
            if page is None:
                continue
            row_visible = self._sidebar_rows.get(page.id)
            if row_visible is not None and row_visible.get_visible():
                self._show_page_by_id(page.id, from_sidebar=False)
                return
        self.show_status(_("search-no-results"), kind="warning", detail="", focus=False)

    def _on_search_stop(self, entry) -> None:
        if entry.get_text():
            entry.set_text("")

    # ---- actions --------------------------------------------------------------------------------
    def _add_action(self, name: str, handler, param: str | None = None) -> Gio.SimpleAction:
        action = Gio.SimpleAction.new(name, GLib.VariantType.new(param) if param else None)
        action.connect("activate", handler)
        self.add_action(action)
        self._actions[name] = action
        return action

    def _install_actions(self) -> None:
        self._add_action("save", lambda a, p: self._on_save())
        self._add_action("revert", lambda a, p: self._on_revert())
        self._add_action("reload", lambda a, p: self._on_reload())
        self._add_action("focus-search", lambda a, p: self._focus_search())
        self._add_action("page", self._on_page_action, "s")
        self._add_action("page-next", lambda a, p: self._step_page(1))
        self._add_action("page-prev", lambda a, p: self._step_page(-1))
        app = self.get_application()
        if app is not None:
            app.set_accels_for_action("win.save", ["<Control>s"])
            app.set_accels_for_action("win.revert", ["<Control>z"])
            app.set_accels_for_action("win.reload", ["<Control>r"])
            app.set_accels_for_action("win.focus-search", ["<Control>f"])
            app.set_accels_for_action("win.page-next", ["<Control>Page_Down"])
            app.set_accels_for_action("win.page-prev", ["<Control>Page_Up"])
        self._set_action_enabled("save", False)
        self._set_action_enabled("revert", False)
        self._set_action_enabled("reload", False)

    def _install_page_accels(self) -> None:
        app = self.get_application()
        if app is None:
            return
        for pid in self._accel_pages:
            app.set_accels_for_action(f"win.page::{pid}", [])
        self._accel_pages = []
        for i, page in enumerate(self.pages[:9]):
            app.set_accels_for_action(f"win.page::{page.id}", [f"<Alt>{i + 1}"])
            self._accel_pages.append(page.id)

    def _set_action_enabled(self, name: str, enabled: bool) -> None:
        action = self._actions.get(name)
        if action is not None:
            action.set_enabled(bool(enabled))

    def _update_actions(self) -> None:
        busy_save = bool(self._busy_ops & {"save", "revert", "reload", "restart"})
        self._set_action_enabled("save", self.available and self.dirty_flag and not busy_save)
        self._set_action_enabled("revert", self.available and self.dirty_flag and not busy_save)
        self._set_action_enabled("reload", self.available and not busy_save)
        if self.target_dropdown is not None:
            self.target_dropdown.set_sensitive(bool(self.available))

    def _on_page_action(self, _action, param) -> None:
        if param is None:
            return
        try:
            pid = param.get_string()
        except Exception:
            return
        self._show_page_by_id(pid, from_sidebar=False)

    def _focus_search(self) -> None:
        if self.search_entry is not None:
            try:
                self.search_entry.grab_focus()
                self.search_entry.select_region(0, -1)
            except Exception:
                pass

    def focus_initial(self) -> bool:
        if not self._alive:
            return False
        if not self._has_main:
            if self._retry_button is not None:
                try:
                    self.set_focus(self._retry_button)
                except Exception:
                    pass
                try:
                    self._retry_button.grab_focus()
                except Exception:
                    pass
            return False
        if self.search_entry is not None:
            try:
                self.set_focus(self.search_entry)
            except Exception:
                pass
            try:
                self.search_entry.grab_focus()
            except Exception:
                pass
        return False

    # ---- save / revert / reload -----------------------------------------------------------------
    def _on_save(self) -> None:
        if not self.available or self.client is None or "save" in self._busy_ops:
            return
        self._run_after_edits(self._do_save, flush=True)

    def _do_save(self) -> None:
        if not self.available or self.client is None or "save" in self._busy_ops:
            return
        self._busy_ops.add("save")
        self._state_rev += 1
        self._update_actions()
        client = self.client
        committed_rev = self._edit_rev

        def done(diags):
            self._busy_ops.discard("save")
            self._state_rev += 1
            self._update_actions()
            items = list(diags or [])
            errors = S.diag_errors(items)
            warnings = S.diag_warnings(items)
            detail = "\n".join(self._diag_line(d) for d in items)
            if errors:
                self.handle_diags(items)
                self._schedule_pending_edits()
                self.request_refresh({"settings", "profiles"})
                return
            if warnings:
                self.show_status(_("status-saved-warnings"), kind="warning",
                                 detail=detail or _("status-saved-warnings"), focus=False)
            else:
                self.show_status(_("status-saved"), kind="info", detail="", focus=False)
            # Edits made while Save was in flight are not part of this save and must survive.
            self._clear_committed_dirty(committed_rev)
            self.request_refresh(None, immediate=True)

        def fail(exc):
            self._busy_ops.discard("save")
            self._state_rev += 1
            self._update_actions()
            self._handle_exception(exc, focus_status=True)
            self._schedule_pending_edits()

        self.run_async(client.save, done, fail)

    def _on_revert(self) -> None:
        if not self.available or self.client is None or "revert" in self._busy_ops:
            return
        self._run_after_edits(self._do_revert, flush=False)

    def _do_revert(self) -> None:
        if not self.available or self.client is None or "revert" in self._busy_ops:
            return
        self._busy_ops.add("revert")
        self._state_rev += 1
        self._update_actions()
        client = self.client
        committed_rev = self._edit_rev

        def done(diags):
            self._busy_ops.discard("revert")
            self._state_rev += 1
            self._update_actions()
            if self.handle_diags(diags, success_text=_("status-reverted")):
                self._schedule_pending_edits()
                self.request_refresh({"settings", "profiles"})
                return
            self._clear_committed_dirty(committed_rev)
            self.request_refresh(None, immediate=True)

        def fail(exc):
            self._busy_ops.discard("revert")
            self._state_rev += 1
            self._update_actions()
            self._handle_exception(exc, focus_status=True)
            self._schedule_pending_edits()

        self.run_async(client.revert, done, fail)

    def _on_reload(self) -> None:
        if not self.available or self.client is None or "reload" in self._busy_ops:
            return
        self._run_after_edits(self._do_reload, flush=False)

    def _do_reload(self) -> None:
        if not self.available or self.client is None or "reload" in self._busy_ops:
            return
        self._busy_ops.add("reload")
        self._state_rev += 1
        self._update_actions()
        client = self.client
        committed_rev = self._edit_rev

        def done(diags):
            self._busy_ops.discard("reload")
            self._state_rev += 1
            self._update_actions()
            items = list(diags or [])
            if self.handle_diags(items, success_text=_("status-reloaded")):
                self._schedule_pending_edits()
                self.request_refresh(None)
                return
            self.request_refresh(None, immediate=True)
            if not S.diag_warnings(items):
                self._clear_committed_dirty(committed_rev)
            else:
                self._schedule_pending_edits()

        def fail(exc):
            self._busy_ops.discard("reload")
            self._state_rev += 1
            self._update_actions()
            self._handle_exception(exc, focus_status=True)
            self._schedule_pending_edits()

        self.run_async(client.reload, done, fail)

    # ---- unavailable / retry --------------------------------------------------------------------
    def _build_unavailable(self, message: str) -> None:
        self._teardown_pages()
        self._has_main = False
        self.available = False
        self.final_exit_code = 3
        toolbar = Adw.ToolbarView()
        header = Adw.HeaderBar()
        toolbar.add_top_bar(header)
        status = Adw.StatusPage()
        status.set_title(_("err-unavailable"))
        status.set_icon_name("dialog-warning-symbolic")
        detail = _("unavailable-body")
        if message and message != _("err-unavailable"):
            detail += "\n" + message
        status.set_description(detail)
        retry = Gtk.Button(label=_("retry"))
        retry.set_halign(Gtk.Align.CENTER)
        set_a11y(retry, _("retry"), _("retry-help"))
        retry.connect("clicked", lambda _b: self._retry_connection())
        status.set_child(retry)
        set_a11y(status, _("err-unavailable"), detail)
        self._retry_button = retry
        toolbar.set_content(status)
        self.toolbar = toolbar
        self.header = header
        self.status_button = None
        self._status_label = None
        self.set_content(toolbar)
        self.set_title(_("app-name"))
        GLib.idle_add(self.focus_initial)

    def _retry_connection(self) -> None:
        if self._has_main and self.available:
            return
        if self._retry_in_progress:
            return
        self._retry_in_progress = True
        self._retry_gen += 1
        gen = self._retry_gen
        self._set_retry_busy(True)
        self._close_client()
        target = self.target

        def work():
            return self._connect_worker(target)

        def done(pack):
            if not self._alive or gen != self._retry_gen:
                try:
                    pack[0].close()
                except Exception:
                    pass
                return
            self._apply_connected(pack)
            self._retry_in_progress = False
            self._startup_settled = True
            self._build_main()
            GLib.idle_add(self.focus_initial)

        def fail(exc):
            if gen != self._retry_gen:
                return
            self._fail_retry(exc)

        self.run_async(work, done, fail)

    def _set_retry_busy(self, busy: bool) -> None:
        if self._retry_button is not None:
            try:
                self._retry_button.set_sensitive(not busy)
                set_a11y(
                    self._retry_button,
                    _("retry"),
                    _("retry-connecting") if busy else _("retry-help"),
                )
            except Exception:
                pass
        if busy:
            content = self.get_content()
            if isinstance(content, Adw.ToolbarView):
                page = content.get_content()
                if isinstance(page, Adw.StatusPage):
                    text = _("retry-connecting")
                    page.set_description(text)
                    set_a11y(page, _("err-unavailable"), text)

    def _fail_retry(self, exc: BaseException) -> None:
        if not self._alive:
            return
        self._retry_in_progress = False
        self._set_retry_busy(False)
        self._startup_error = exc
        self._update_unavailable_message(self._error_text(exc))

    def _update_unavailable_message(self, message: str) -> None:
        content = self.get_content()
        if isinstance(content, Adw.ToolbarView):
            page = content.get_content()
            if isinstance(page, Adw.StatusPage):
                detail = _("unavailable-body")
                if message and message != _("err-unavailable"):
                    detail += "\n" + message
                page.set_description(detail)
                set_a11y(page, _("err-unavailable"), detail)
        if self._retry_button is not None:
            try:
                self._retry_button.grab_focus()
            except Exception:
                pass

    def _on_map(self, _window) -> None:
        # Presenting a window in a session without an activation token (or before it is mapped)
        # does not fire notify::is-active; make the initial focus stick once the surface exists.
        GLib.idle_add(self.focus_initial)

    def _on_is_active(self, _window, _pspec) -> None:
        if self.is_active() and not self._first_activation:
            self._first_activation = True
            GLib.idle_add(self.focus_initial)

    def _on_close_request(self, _window) -> bool:
        self._alive = False
        self._retry_gen += 1
        self._close_client()
        if self._refresh_timer:
            try:
                GLib.source_remove(self._refresh_timer)
            except Exception:
                pass
            self._refresh_timer = 0
        self._teardown_pages()
        self._pool.close()
        if self.app is not None:
            self.app.exit_code = self.final_exit_code
        return False


def _first_focusable(widget: Gtk.Widget) -> Gtk.Widget | None:
    stack = [widget.get_first_child()]
    while stack:
        node = stack.pop()
        if node is None:
            continue
        sib = node.get_next_sibling()
        if sib is not None:
            stack.append(sib)
        if node.get_visible() and node.get_sensitive() and node.get_focusable() and node.get_mapped():
            if isinstance(node, (Gtk.ListBox, Gtk.ScrolledWindow, Gtk.TextView)):
                pass
            else:
                return node
        child = node.get_first_child()
        if child is not None:
            stack.append(child)
    return None


def path_dirty(dirty_map: dict[str, list[str]] | None, target: str, key: str) -> bool:
    if not dirty_map:
        return False
    return key in (dirty_map.get(target) or [])


class SettingsApplication(Adw.Application):
    """GApplication with a unique id; a second launch presents the existing window."""

    def __init__(self) -> None:
        super().__init__(application_id=APP_ID, flags=Gio.ApplicationFlags.HANDLES_COMMAND_LINE)
        self.window: SettingsWindow | None = None
        self._initial_page: str | None = None
        self.exit_code: int = 0
        self.add_main_option(
            "page", ord("p"), GLib.OptionFlags.NONE, GLib.OptionArg.STRING,
            "Open a page by id or title", "PAGE",
        )
        self.add_main_option(
            "check", 0, GLib.OptionFlags.NONE, GLib.OptionArg.NONE,
            "Exit 0 when gorca Control1 is reachable, else 3", None,
        )
        self.add_main_option(
            "version", ord("V"), GLib.OptionFlags.NONE, GLib.OptionArg.NONE,
            "Print the version and exit", None,
        )

    def do_command_line(self, command_line) -> int:  # noqa: N802 - GApplication vfunc
        opts = command_line.get_options_dict() or {}
        page: str | None = None
        check = False
        version = False
        try:
            v = opts.lookup_value("page", GLib.VariantType.new("s")) if hasattr(opts, "lookup_value") else None
            if v is not None:
                raw = v.get_string() if v.is_of_type(GLib.VariantType.new("s")) else v.unpack()
                page = str(raw)
        except Exception:
            page = None
        try:
            v = opts.lookup_value("check", GLib.VariantType.new("b")) if hasattr(opts, "lookup_value") else None
            if v is not None:
                check = bool(v.get_boolean() if v.is_of_type(GLib.VariantType.new("b")) else v.unpack())
        except Exception:
            check = False
        try:
            v = opts.lookup_value("version", GLib.VariantType.new("b")) if hasattr(opts, "lookup_value") else None
            if v is not None:
                version = bool(v.get_boolean() if v.is_of_type(GLib.VariantType.new("b")) else v.unpack())
        except Exception:
            version = False
        args = list(command_line.get_arguments() or [])
        positional = args[1:] if len(args) > 1 else []
        if positional and page is None:
            page = positional[0]
        if version:
            print(f"gorca-settings {APP_VERSION}")
            command_line.set_exit_status(0)
            self.exit_code = 0
            self.quit()
            return 0
        if check:
            code = 0
            try:
                client = ControlClient()
                client.get_properties()
            except Exception as exc:  # noqa: BLE001
                code = 3
                print(f"gorca-settings: {_('err-unavailable')}: {exc}", file=sys.stderr)
            command_line.set_exit_status(code)
            self.exit_code = code
            self.quit()
            return code
        self._initial_page = page
        self.activate()
        return 0

    def do_activate(self) -> None:  # noqa: N802 - GApplication vfunc
        if self.window is None:
            self.window = SettingsWindow(self, initial_page=self._initial_page)
            self._initial_page = None
            self.window.present()
            GLib.idle_add(self.window.focus_initial)
        else:
            self.window.present()
            if self._initial_page:
                self.window.show_page(self._initial_page, focus=True)
                self._initial_page = None
            GLib.idle_add(self.window.focus_initial)

    def do_shutdown(self) -> None:  # noqa: N802 - GApplication vfunc
        if self.window is not None:
            self.exit_code = self.window.final_exit_code
        Adw.Application.do_shutdown(self)


def main(argv: list[str] | None = None) -> int:
    args = list(argv) if argv is not None else list(sys.argv)
    # --version and --check must run in the invoking process and never be forwarded to an
    # already-running primary instance (forwarding --check would make the primary quit).
    if any(a in ("--version", "-V") for a in args):
        print(f"gorca-settings {APP_VERSION}")
        return 0
    if "--check" in args:
        try:
            ControlClient().get_properties()
        except Exception as exc:  # noqa: BLE001
            print(f"gorca-settings: {_('err-unavailable')}: {exc}", file=sys.stderr)
            return 3
        return 0
    app = SettingsApplication()
    rc = app.run(args)
    if app.window is not None and app.window.final_exit_code:
        return app.window.final_exit_code
    if app.exit_code:
        return app.exit_code
    return int(rc) if rc else 0


if __name__ == "__main__":
    sys.exit(main())
