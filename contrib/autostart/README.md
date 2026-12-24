# GNOME screen-reader switch takeover (ADR-0012 §2.7)

Files owned by the takeover slice:

- `orca-autostart.desktop` — replacement for `/etc/xdg/autostart/orca-autostart.desktop`
  shipped by the `gorca` package. It mirrors Orca 48.1's keys (`AutostartCondition`,
  `OnlyShowIn`, `X-GNOME-AutoRestart`, `NoDisplay`) and points `Exec` at the dispatcher.
- `preinst` / `postrm` — maintainer-script content for `debian/preinst` and
  `debian/postrm` (packaging wiring belongs to the release-engineer): `preinst` runs
  `dpkg-divert --package gorca --add --rename --divert
  /etc/xdg/autostart/orca-autostart.desktop.gorca-diverted
  /etc/xdg/autostart/orca-autostart.desktop`; `postrm` on `remove`/`purge` reverses it so
  Orca's original file returns byte-identically. If another package or a local admin (`LOCAL`)
  already diverts that path, `preinst` refuses before unpack with the owner and target in the
  diagnostic instead of clobbering the existing diversion or failing inside `dpkg-divert`.
- `tools/gorca-autostart` — POSIX dispatcher installed as
  `/usr/libexec/gorca/screen-reader-autostart` (deb) or
  `/usr/local/libexec/gorca/screen-reader-autostart` (portable).

The per-user marker is `~/.config/gorca/takeover-enabled` (mode 0644), managed by
`gorca takeover enable|disable|status`. Marker absent: the dispatcher `exec`s Orca.
Marker present: it stops only `gorca-fallback.service` if active, resets the start limit,
starts `gorca.service`, stays foreground while the unit runs, and on TERM/INT/HUP stops
our own units only.

For portable/tarball installs (no dpkg), `gorca takeover enable` also writes
`~/.config/autostart/orca-autostart.desktop` (`Hidden=true`) and
`~/.config/autostart/gorca-autostart.desktop` pointing at the dispatcher; `disable`
removes both. Uninstall the portable install only after `gorca takeover disable`.
