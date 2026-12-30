# Development

## Crates

| Crate | Package | What it holds |
| --- | --- | --- |
| `crates/core` | `rbw-desktop-core` | The `Backend` trait over rbw and `FakeBackend` with demo vaults. No GPUI. |
| `crates/ui` | `rbw-desktop-ui` | The design system: theme tokens, motion, window chrome, the sidebar, components. Its `gallery` example shows every component. |
| `crates/app` | `rbw-desktop` | The app. `window.rs` is the main window, which shows one screen at a time; one module per screen (`sign_in.rs`, `lock.rs`, `vault/`); `settings/` the Settings window, a module per page; `accounts.rs` the shared accounts and the account menu; `reprompt.rs` the master password prompt of protected items; `icons.rs` websites' icons; `generator.rs` the password generator; `panel.rs` the menu bar item's panel and `tray/` the item itself; `preferences.rs` the shared preferences; `recent.rs` notes the items used; `instance.rs` keeps one copy running; `alerts.rs` asks before what can't be undone and says what happened; `dock.rs` takes the app out of the macOS Dock while only the menu bar item is left; `command_line.rs` names the command line tool and another `rbw`, and the main window's notice of one; plus `backend.rs`, `clipboard.rs` and `demo.rs`. |

GPUI comes from `gpui-kit` with its default features off: GPUI itself (the
`gpui-pre` snapshots of Zed's GPUI) and `gpui-base`, the unstyled behaviour
layer (activation, focus, text editing, accessibility roles, transitions,
reduced motion). Nothing from the styled `gpui-component` layer is used. The
workspace names the dependency `gpui`, because GPUI's macros expand to
`gpui::…` paths.

The app runs on `RbwBackend`: the `rbw` in `RBW_DESKTOP_RBW`, else the one
bundled with the app (`crates/core/README.md` says where), else, for a
build without one, the one on `PATH`. When it is missing or too old the
main window says so and offers to look again (`backend::connect`,
`crate::start`). The terminal gets the bundled one through Settings,
General, Command line tool; when another `rbw` of another version is
installed, Settings says so next to it and the main window once
(`command_line.rs`).

`RBW_DESKTOP_DEMO`, set even empty, runs it on `FakeBackend` instead
(`demo.rs`): without words both demo accounts start locked; `first-run`,
`unlocked`, `signed-out`, `touch-id`, `touch-id-cancel`, `slow`, `offline`, `no-rbw`,
`old-rbw`, `other-rbw`, `cli-on`, `cli-off-path`, `no-icons`, `big`, `panel`, `settings`, `new-item` and the
`ssh-*` words, comma-separated, reach the other states (`demo.rs` lists
them); `panel` opens the menu bar panel alone, as a click on the item
would, and `settings` the Settings window over the main one. The demo's
master password is `demo` and its codes `123456`; an email with `+device@`
asks for a new device code and one with `+apikey@` for the API key
`user.d3m0` / `demo-secret`; a self-hosted address with `.invalid` in it has
no Bitwarden server. The Bank login and the Visa card ask for the master
password again. The demo runs beside a copy of the app that is already
running, which an ordinary launch would bring forward instead.

## Build and run

```sh
cargo run -p rbw-desktop
RBW_DESKTOP_THEME=gnome-dark cargo run -p rbw-desktop   # macos, gnome, or either with -light / -dark
cargo run -p rbw-desktop-ui --example gallery
cargo fmt && cargo clippy --all-targets                 # clean before every commit
tools/check-macos                                       # type-check and lint the macOS build from Linux
```

On Ubuntu the build needs `libxkbcommon-dev libxkbcommon-x11-dev
libwayland-dev libx11-xcb-dev libxcb1-dev libfontconfig-dev libfreetype-dev
libvulkan-dev libssl-dev libzstd-dev`; screenshots also need `xvfb xdotool
xcompmgr hsetroot x11-utils mesa-vulkan-drivers imagemagick ffmpeg`, and
`tools/e2e` `xclip`, `dbus-daemon` and Python's `gi`. The packages need
`dpkg-dev`, `desktop-file-utils`, `appstream`, Docker and cargo-about
(`cargo install --locked --features cli cargo-about`); the icons
`librsvg2-bin`.

## Screenshots

Look at a screenshot after every visual change.

```sh
tools/shot vault out.png                          # tools/shot --help lists the states
tools/shot --theme gnome-dark sheet out.png
tools/shot --size 680x470 vault out.png           # a given window size
tools/shot --then 'type "Netflix"' --then 'key ctrl+Return' sheet out.png
tools/shot --record 0.9 sheet out.png             # also out-frames/NNN.png at 30 fps, to check motion
tools/shot --demo slow lock-busy out.png          # more RBW_DESKTOP_DEMO words
tools/shot --theme gnome-dark ssh-other out.png   # settings states shoot the Settings window
tools/shot panel-generator out.png                # panel states shoot the panel, opened alone
tools/shot --keyboard --then 'key Tab Tab' vault out.png   # the keyboard's focus ring
tools/shot --binary target/package/linux/rbw-desktop-*/bin/rbw-desktop vault out.png   # a package's app
```

Each state starts the demo it needs. It runs the app on a private Xvfb with Mesa's software Vulkan at 2x, over a
wallpaper with `xcompmgr`, reaches the state with real keys and clicks, and
crops around the window. `--then` runs `xdotool` with `$window` and `$scale`
set; pointer positions are in device pixels from the window's top-left, which
on Linux includes a 12-point invisible frame border. Without a window manager
GPUI does not see the pointer leave, so the script rests it on an empty spot
before capturing.

The shared X11 setup lives in `tools/lib/x11.sh`, which `tools/shot` and
`tools/e2e` source. It gives the display a session bus of its own, so the
app reaches none of this machine's desktop services, and `x11_tray` adds a
stand-in system tray (`tools/lib/sni-watcher.py`, a StatusNotifierWatcher
as KDE's) for the app's item: `x11_tray_item`, `x11_tray_click` and
`x11_tray_menu LABEL` find it, click it and choose from its menu over D-Bus,
as a tray would. Without a window manager GPUI knows no active window, so
nothing that depends on it, such as the panel closing when it loses the
keyboard, happens under Xvfb.

`--keyboard` rests the pointer before the input rather than after it: any
movement of the pointer hides the keyboard's focus ring, as focus-visible
does on the web.

## Performance

```sh
tools/perf                     # release build with frame timings, demo `big`
tools/perf --demo no-icons     # without the website icons' requests
tools/perf --no-build
```

`tools/perf` runs a release build with the `frame-stats` feature, which
prints how long each window took to draw its frames every second it drew
some, on the demo's `big` vault (5,000 more logins, whose icons take 300 ms
each). It types, hovers and scrolls through the vault and the menu bar
panel and sums each up: frames drawn, the slowest, and how many took over
16 ms; and how long Return takes to copy the panel's first result. Keep
every frame under 16 ms. A main thread so busy that it can't print its
timings shows as no frames at all.

## The real backend, end to end

```sh
RBW_NG=~/src/rbw-ng tools/e2e            # builds rbw-ng into target/rbw-ng
RBW_NG=~/src/rbw-ng tools/e2e --no-build
```

`tools/e2e --app path/to/bin/rbw-desktop` drives a packaged app instead,
on the `rbw` it bundles, with none on `PATH`, and checks that the agent
that runs is the bundled one; its screenshots go to
`target/shots/package/e2e`.

`tools/e2e` starts a throwaway Vaultwarden in Docker on 127.0.0.1, makes two
accounts with rbw-ng's `tools/scripting-check` helpers (the first with
shared items, some protected), runs the app on rbw with a private `HOME`,
`XDG_RUNTIME_DIR` and no `SSH_AUTH_SOCK`, and drives it with keys and
clicks: add an account on a self-hosted server, open, copy (pasted back
into the search to check the clipboard), create, edit (the name, then
notes on two lines, another website and a custom field), favourite, move,
delete, a protected item, a copied password cleared by locking, lock,
unlock, a second account, switch, the menu
bar panel from the stand-in tray (a generated password, a login found by
its search, the same login among the items used last, lock), closing the
last window and opening it again from the tray, the lock timeout, the SSH
agent set up and removed with the vault staying unlocked, sign out, and
Quit from the tray. Each step is
checked with the `rbw` command line in the same `HOME`, or the clipboard
with `xclip`, and screenshotted to `target/shots/e2e/NN-step.png`. A stand-in `systemctl` first on `PATH`
records what rbw asks of systemd and refuses `start`, so nothing of this
machine's user services changes; rbw then starts its agent itself. Run it
after any change to how the app calls the backend.

## Size and start-up

```sh
tools/footprint                # release build: binary, launch to window, memory idle
tools/footprint --binary target/dist/rbw-desktop
```

`tools/footprint` runs the demo on the private display: the size of the
binary, the time from launch to the window shown (the best and the median
of five), and the memory, resident and proportional, once idle with the
vault open, then with only the menu bar item left. Mesa's software Vulkan
counts towards the memory there, about 100 MB of it, which a GPU's driver
mostly keeps elsewhere.

**Against Bitwarden's app.** The README's table compares Fastwarden 0.0.1
with Bitwarden's desktop app 2026.11.0, both from their amd64 `.deb`, on
one x86_64 Linux machine without a GPU, on the same private display at 2x.
Measure it again before changing the README's numbers.

* Download and installed: the size of each release's universal `.dmg` and
  amd64 `.deb`, and `du -sb --apparent-size` of what the `.deb` unpacks.
* Memory: the proportional memory (`Pss` in `/proc/PID/smaps_rollup`) of
  every process of the app, 10 to 20 seconds after its sign-in screen
  appeared. Fastwarden is one process (`RBW_DESKTOP_DEMO=first-run`),
  Bitwarden six. With a vault open Fastwarden takes 190 MB, and `rbw-agent`
  another 10 MB. At least 85 MB of Fastwarden's figure is Mesa's software
  renderer (libLLVM, lavapipe and its device memory), which a machine with
  a GPU doesn't load.
* Launch until the window is drawn: from starting the app to the first
  frame in which the middle of its window shows 30 colours or more, the
  median of five warm launches. That waits for Fastwarden's fade-in and
  for Bitwarden's sign-in form. Fastwarden's first frame is there after
  120 ms.

The packages are built with the `dist` profile, the release profile with a
whole-program LTO, which trims 7% off the binary and takes three times as
long to build. Most of the rest is GPUI's and the menu bar item's: D-Bus
(zbus), wgpu and naga, the Secret Service client, and every image format of
the `image` crate, which GPUI turns on.

## Packages

```sh
RBW_NG=~/src/rbw-ng packaging/linux/package.sh    # target/packages: .tar.xz and .deb
packaging/linux/check.sh                          # install and run them in containers
RBW_NG=~/src/rbw-ng packaging/macos/bundle.sh     # on a Mac: Fastwarden.app and a .dmg
RBW_NG=~/src/rbw-ng packaging/macos/bundle.sh --dry-run --universal   # its layout, anywhere
packaging/icon/render.py                          # after changing the icon
```

Every package bundles `rbw` and `rbw-agent`, built from the rbw-ng checkout
in `RBW_NG` (only read; built into `target/package/rbw-ng`) where the app
finds them (`crates/core/README.md`): off `PATH`, until the command line
tool links the terminal's `rbw` to them. Releases bundle the revision in
`packaging/rbw-ng-revision`, for now of the fork `corexo/rbw-ng`, which has
passkeys; the scripts say when the checkout is at another. `packaging/lib.sh` holds what the scripts share: the app's id, name
and version, read from the code, the rbw-ng build, and the licences every
package carries: ours, rbw-ng's, the Inter font's, the Rust crates' of both
as cargo-about lists them (`packaging/licenses`), and a `copyright` file
that says which is which.

**The icon.** `packaging/icon/icon.svg` is the drawing, in the macOS icon
grid (an 824-point rounded square with continuous corners on 1024), which
reads on Linux too; `icon-small.svg` is its 16 to 32 pixel version, on the
pixel grid and without the keyhole. `render.py` (rsvg-convert) writes the
Linux theme's PNGs and `AppIcon.icns`, which are committed. Look at the
16-pixel icon after any change. The menu bar item's icon is
`crates/app/assets/menu-bar-symbolic.svg`.

**Linux.** `package.sh` builds the `dist` binary and lays out a prefix:
`bin/rbw-desktop`, `libexec/rbw-desktop/{rbw,rbw-agent}`, the desktop file
and AppStream metadata from `packaging/linux`, the icons and
`share/doc/rbw-desktop`. The tarball is that prefix and unpacks into
`~/.local`; the .deb puts it under `/usr`, with its dependencies from
`dpkg-shlibdeps` plus what GPUI opens as it starts (Vulkan or EGL, and
Wayland's client library). The binaries need the glibc of the machine that
builds them or a later one: the release builds on Ubuntu 24.04, for glibc
2.39. `check.sh` validates the metadata and installs the .deb on Ubuntu
24.04 and Debian 13 and the tarball on Fedora 43 in containers, where it
checks the libraries and the bundled `rbw` and opens the demo's window.
The AppStream screenshots are `docs/screenshots/linux-*.png`, taken with
`tools/shot --theme gnome-light` (`gnome-dark` for the item); the metadata
links them on GitHub.

There's no Flatpak. rbw-agent has to outlive the app and be the one the
`rbw` command line reaches, through sockets in `$XDG_RUNTIME_DIR`; the SSH
agent is a systemd user service that `ssh` outside the app reaches; and the
whole design is that the app and the terminal share one agent. A sandbox
would need host access for each of these (`flatpak-spawn --host`, the
session's runtime folder, systemd), which leaves little of it while adding
its costs.

**macOS.** `bundle.sh` builds `Fastwarden.app` for this Mac's architecture
or, with `--universal`, both: `Contents/MacOS/rbw-desktop`,
`Contents/Helpers/{rbw,rbw-agent}`, `Info.plist` from
`packaging/macos/Info.plist` (macOS 12 or later, GPUI's Metal shaders'
minimum), the icon and the licences. `check.py` checks the layout, the
plist and the icon, on any system. It signs with the hardened runtime, ad
hoc unless `--sign` names a Developer ID identity, the helpers first;
`--notarize` notarizes and staples the app and the .dmg with
`NOTARY_PROFILE` or an App Store Connect API key (`NOTARY_KEY`,
`NOTARY_KEY_ID`, `NOTARY_ISSUER`). Neither the app nor rbw-agent needs an
entitlement: rbw-agent's Touch ID unlock makes a Secure Enclave key that
isn't kept in the keychain and lives as long as the agent, and
LocalAuthentication needs none. `tools/smoke-macos` runs a built app on the
demo for CI and keeps screenshots and logs. Without a Mac, `--dry-run`
lays the bundle out from stand-in executables and checks it.

## Continuous integration and releases

`.github/workflows/ci.yaml` runs on every push to main and pull request:
formatting, clippy, `tools/check-macos`, `cargo deny`, shellcheck and the
metadata validators; the tests; a build, the tests and `tools/smoke-macos`
on a macOS runner; `tools/e2e` against Vaultwarden; the Linux packages with
`packaging/linux/check.sh` and the macOS dry run. Pushes to main also build
the macOS bundle and its .dmg, signed ad hoc.

`.github/workflows/mac-check.yaml` runs on pushes to a branch named
`mac-check` and on request: it builds the app on the macOS runner and
`tools/mac-check` screenshots it over a busy, colourful desktop
(`tools/lib/mac-backdrop.swift`, since the runner's own is black and hides
how translucent surfaces look), in the light and the dark appearance: the
vault, Settings, the lock screen, the panel, the New Item sheet, the lock
screen with Touch ID (the demo's) and the vault behind another app. Download them with `gh run download RUN -n mac-check`. The runner
draws no blur, so materials show as their solid colours there; its
display is 1024 by 768 at 1x. The jobs share
`.github/actions/setup`: the system libraries, the pinned Rust, a cache, and
rbw-ng at the pinned revision, which must be pushed to GitHub.

To release:

1. Set the version in `Cargo.toml` (`cargo update -w` carries it to
   `Cargo.lock`) and add a `<release>` to `packaging/linux/*.metainfo.xml`. Update `packaging/rbw-ng-revision` if
   the app needs a newer rbw-ng.
2. Move what changed into a section for the version in `CHANGELOG.md`.
   The release's notes are that section (`packaging/release-notes.sh`).
3. Commit, wait for CI, then push a tag of the bare version, such as
   `0.0.1`.
4. `.github/workflows/release.yaml` builds the universal .dmg and the Linux
   packages for x86_64 and arm64, checks them (the Linux ones end to end
   against Vaultwarden, on the rbw they bundle), publishes them as a GitHub
   release, and pushes the cask that `packaging/homebrew/cask.sh` writes to
   `Casks/fastwarden.rb` in
   [TimotheFCN/homebrew-tap](https://github.com/TimotheFCN/homebrew-tap).

The files of a release carry no version in their names, so that the
README's links to `releases/latest/download/…` always lead to the newest.

The .dmg is signed with a Developer ID and notarized when the repository
has the secrets the workflow lists, and signed ad hoc otherwise. While it
is ad hoc, macOS blocks the first launch of a downloaded copy, and the
README, the release's notes and the cask say how to open it. Without the
`HOMEBREW_TAP_TOKEN` secret the workflow keeps the cask as an artifact
(`homebrew-cask`) to push by hand.

## Patterns

**Preferences** (`preferences::Prefs`) are read once and shared: change
them with `preferences::update(cx, |preferences| …)`, which applies the
change at once (the clipboard's clearing, website icons) and saves it, and
observe `Prefs::global(cx)` to follow them. A failed save puts them back
and emits `SaveFailed`, which Settings shows. `preferences::when_read`
runs something once they have been read: the main window opens then, a
moment after launch, where it was last (`window::open`; it saves its
place once a move or resize rests).

**The generator** (`generator::Generator`) is one entity wherever it shows:
rendered whole in the panel and the main window's popover, or only
`render_options` in the editor, which subscribes to `Generated` for each new
value. It remembers its options in the preferences, makes a new value as
soon as an option changes (one request at a time, the latest options
next), and lays the value over the room the widest value of these options
would take, so that a new one never moves anything; when that room
changes, with the length, it grows to it (`motion::grow`). Its strength comes
from `GeneratorOptions::strength`, never from the value.

**Recently used.** Call `recent::used(account, item, cx)` when something of
an item is copied, when it is opened with a click or its website opened,
and when it is saved; the panel lists them. Ids only, kept by the backend.

**The current account** is the shared accounts' `current()`: the one the
main window chose last (`choose`), else the first unlocked, else the
first. The panel and the menu bar item follow it.

**The panel's selection** (`panel::Selection`) is one row for the keys
and the pointer: the row under the pointer is selected only when the
pointer is somewhere else than it was last seen, so that a panel opening
under a resting pointer, or a list scrolling under it, leaves the selection
where the keys put it.

**The pointer's row in a list.** The item list's hover and the panel's
selection don't come from GPUI's hover of each row, which GPUI reads from
where the frame before drew the rows: a list scrolling while the pointer
moves has moved them since, and the row flips between neighbours.
`follow_pointer` (`crates/ui/src/pointer.rs`) tells the list the row under
the pointer from where the pointer is and where the list has scrolled to.
While the list scrolls it holds still, as native lists do: the item list
hides its hover and the panel's selection stays on its row; once the wheel
has rested for 100 ms it tells the row it left under the pointer, once. A
wheel event that only scrolls doesn't update the view, which would draw
every row of the list again for it. Its rows and their buttons don't take the keyboard
(`ListRow::compact`, `button(…).focusable(false)`), which stays in the
search field, so that Return always acts on the selection. `hint` says what
the line under the list names; both are tested without a display.

**The menu bar item and its panel.** `tray::init` shows the item while the
preference says so: `tray/macos.rs` (tray-icon, a template image, the panel
hung under the item) and `tray/linux.rs` (ksni, a StatusNotifierItem with a
symbolic icon written to the session folder and pixmaps as a fallback).
Both report to `tray::MenuBar` through a channel, on the app's thread.
`panel::toggle(anchor, cx)` opens or closes the panel, a window of its own
(`chrome::panel_options`). Closing the last window quits the app unless
`tray::keeps_app_running`, which is true while something shows the item;
GPUI's own quitting is off (`QuitMode::Explicit`). Each window handles
`CloseWindow` (Ctrl-W, Cmd-W) itself.

**One copy at a time** (`instance.rs`): a launch first offers itself to the
socket in the session folder; the copy listening there brings its main
window forward and the new one exits. The demo doesn't take part.

**Accounts** are one shared entity (`accounts::Accounts`), which asks the
backend every two seconds while a window shows, every 30 seconds while
none does, and emits `Refreshed` after each answer. Every window follows
it, so a lock or sign-out anywhere shows everywhere at once; after
changing an account, call `accounts::refresh(cx)` rather than waiting for
the poll, and call it when a window opens. A screen given the same
account again redraws nothing.

**The main window** (`MainWindow`) shows the screen the current account's
state calls for; on a change the old screen fades out, then the new one
in (`motion::screen_leave`, `motion::screen_replace`), so the two are never
seen at once. Screens don't poll: the window passes them the
account's latest state (`set_account`). A screen asks the window for things
by emitting a `Request` (show an account, add one, sign out).
`window::with_main_window` reaches it from another window, such as
Settings' Add Account, opening it first if it is closed.

**Alerts and toasts.** Each window view keeps the `Entity<Alerts>` that
`alerts::Alerts::new(window, cx)` makes and draws it as its last child.
`alerts::confirm(Confirmation { … }, window, cx, |window, cx| …)` asks
before something that can't be undone and `alerts::toast` says something
happened, from any view in the window. An alert's default button has the
keyboard and takes Return: Cancel when confirming removes something.

**Settings** (`settings/`) is its own window, opened with `secondary-,`, the
app menu's Settings… on macOS and the sidebar's primary menu on GNOME, and
laid out per look: a sidebar on macOS, a view switcher in the header bar
on GNOME. Each page is an entity. Rows are `settings_group` and
`setting_row` from the design system, choices a `Select` (an entity that
emits `Selected`). Each account's `AccountSettings` live in one
`settings::store::Store`, written back at once; a failed save puts the
setting back and says so. Preferences apply at once too: the
`clipboard::ClearAfter` global and `Icons::set_enabled`.

**Touch ID on the lock screen** (`touch_id::AutoUnlock`, tested without
a display): the lock screen asks for Touch ID by itself once it shows in
the active window, since Touch ID can't be read without the system's
prompt. A lock screen that the person's own Lock brought up
(`Request::Locked`), or whose prompt was canceled, waits for the window to
go to the background and come back; the prompt taking the keyboard from
the window doesn't count. With the field empty, Return asks for Touch ID;
a password typed while the prompt is up is tried once it ends without
unlocking. The menu bar panel keeps its button, since the prompt takes
the keyboard from the panel, which closes it. `touch-id` and
`touch-id-cancel` in `RBW_DESKTOP_DEMO` play a finger and a cancel.

**Protected items.** When `item`, `verification_code` or `edit_item` fail
with `Error::RepromptRequired`, show a `reprompt::Reprompt` (the lock
screen's field, for one item); it emits `Unlocked` once `unlock_item` took
the password, then try again. The detail pane shows it in place of the
fields, the editor above its buttons.

**Website icons.** `icons::icon(account, summary, cx)` says what a tile
shows: the icon, its letter when the website has none, or `Pending`, a
neutral tile, while that isn't known; call it only while drawing the row
that shows it, which is what asks for it. An icon rbw keeps on disk
(`Backend::cached_website_icon`) is read off the main thread and never
asks the server: a list's first rows with the list itself
(`icons::read_cached` in its load, then `Icons::insert_cached`), the rows
a few screens around those drawn ahead of them (`Icons::prefetch`), any
other in a batch at the end of the update. Only one rbw never kept is
asked of the server, at most three at once, on threads of their own
(`backend::request_on_thread`), so that a first fetch never holds up what
people wait for; when one arrives the views observing `Icons::global(cx)`
redraw and the rows still on screen ask for the next. A website without
an icon is asked again after an hour, one that failed after a minute.
Icons are decoded to at most 128 pixels a side, the 400 shown last are
kept, and SVG is never decoded. `tile(name).icon(id, icon)` fades the
icon, or the letter's colour, in from the neutral tile; what was known
when the tile first drew shows at once.

**Context menus**: `popover(…).opening(Opening::At(position))`, opened on a
right-click and from the keyboard with Shift-F10 or the Menu key (the
vault's list does both).

**Submenus**: `popover(…).submenu(menu_item(…), items)` adds a row with a
chevron whose items open beside the menu, as Move to Folder does. The
popover handles it as AppKit and GTK do: it opens once the pointer rests
on the row, stays open while the pointer crosses other rows towards it,
and closes once another row is rested on; Right, Return or a click open
it with its first item focused, Left closes it, and Up and Down in the
menu pass it by.

**A screen** is a view entity holding its state, `impl Render`, and methods
for its actions; long renders split into `render_*` methods in submodules
(`vault/sidebar.rs`, `vault/list.rs`). A part that redraws on its own, like
the item detail with its live code, is an entity of its own. Declare the
screen's actions with `actions!`, bind keys under the screen's key context in
its `init`, and handle them with `.on_action(cx.listener(Self::method))`.

**The clipboard.** `clipboard::copy_text` for what isn't secret, such as a
username; `clipboard::copy_secret(value, account, cx)` for a secret, which
goes after the preferences' delay, when its account locks or signs out,
and when the app quits, unless something else was copied since.

**The item editor** (`vault/editor/`) reads the item into text fields
through `form::texts` and builds what it saves with `form::apply`, which
writes back only the fields that changed: an item saved unchanged is the
same item, and the save sends nothing. `form.rs` is tested without a
display; keep any new field's round trip there. `describe` gives each
field its label, glyph and example. The sheet's groups are always the
same, in the same order, empty when they show nothing, each in a
`motion::grow` inside the scrolling column: the sheet springs to its new
height when fields come and go, and the column still scrolls once the
sheet is as tall as the window (a `grow` around the column itself would
take its whole height). Escape asks before closing when `has_changes`,
which leaves out a password the sheet generated itself.

**Calling the backend.** Every `Backend` call blocks. Use
`backend::request(cx, |backend| backend.items(&id), |this, result, cx| …)`:
the call runs on the background executor and the result comes back to the
view. Keep the returned `Task` in a field when a newer request should cancel
an older one (`load_task`), or `.detach()` it. Use `backend::request_in` when
the answer needs the window, such as setting a text field. Show data as
`Load<T>`. Never blank a pane or show the previous item's data while new
data loads: show what is known already, and make the first frame the
final one where it can be. The item pane draws an item from its `Shape`,
what it showed of it before without its hidden values (kept until the
account locks, syncs or changes; `ItemDetail::prefetch` makes them ahead
for the row under the pointer and the next row the keys go to), else
from the list's summary, and copies what was asked meanwhile once the
item arrives. Content that is ready doesn't fade: what arrives fades in
only after a wait that showed (`AT_ONCE`), and an element animation keyed
by a field rather than by the change replays whenever the field comes
back, so key it by the change. The list's new rows after another choice
in the sidebar come with their icons, read ahead for every choice's first
rows (`VaultView::read_icons_ahead`). Show a failure as the sentence from
`backend::describe(&error)`: in place where data failed to load, in the
window's `ToastSlot` when an action failed. Match on `Error` variants, never
on their text.

**Sheets.** The window view keeps a `SheetSlot` and renders it as one of its
last children; `present(entity)` shows a sheet and `dismiss()` animates it out
and then drops it. The sheet view binds `escape` to its own Cancel action and
calls back into the window view to dismiss (`ItemEditor::close`). Draw the
slot outside the screen's key context, so that none of the screen's
shortcuts act behind the sheet, and trap Tab with `focus_trap` on the
sheet's root. A sheet is no taller than its window: put its fields in a
`flex_1().min_h_0()` column that scrolls, and the buttons after it; to
make it grow and shrink with its fields, `grow` each part of the column,
never the column.

**The sidebar** of the vault and of Settings is `sidebar(id)`, flush with
the window's edges, with `chrome::traffic_lights` at its top on macOS and
its rows in a `scroll_area` padded by `metrics.sidebar_padding`.

**Scrolling.** Anything that scrolls has a scroll bar: a column that
scrolls is `scroll_area(id)` (with `track_scroll(&handle)` when the view
scrolls it itself), and a `uniform_list` gets `scrollbar(id, &handle, cx)`
after it in its parent. Their looks and timing come from `scroll::style`,
which the theme projects onto gpui-base's scrollbar; popovers scroll on
their own once taller than the window.

**The list's divider** (`vault/list.rs`) is a strip that straddles the
list's edge, drawn over both panes after them, so that it is above the item
and the list's scroll bar and under any sheet or menu, and drags with
GPUI's drag API: the panes' row follows `DragMoveEvent`s and
the list's share is saved to the preferences once the divider rests. The
list is a fraction of the row between a minimum and a maximum, so the
layout follows the window without a frame's lag.

**Popovers and menus**: `popover(id, open, &focus, label)` with
`menu_item`s, placed inside the element it hangs from, its `Opening` saying
where it goes. Keep `open` and a `FocusHandle` in the view, focus the handle
when it opens, and close it and put the focus back in `on_dismiss` (a click
outside or Escape). The editor's folder menu and `accounts::menu` (with the
`AccountMenu` trait the screens implement) are the examples.

**Forms**: `text_field(id, &input, label)` (the label is for assistive
technologies; the placeholder shows it), `field_error` under it in a line
that stays when empty so nothing moves, `button(…).busy(true)` while the
backend works, and `motion::shake` after a wrong entry. Escape goes back or
cancels, Return goes on.

**A keyboard shortcut and a menu item.** Add the action to the screen's
`actions!`, bind it in `init` with `KeyBinding::new(secondary!("e"), …)`
(`secondary!` is Command on macOS and Control elsewhere), and add
`MenuItem::action` to `menus()` in `main.rs`.

**Theme and motion.** Colours, sizes and the durations of motion come from
`cx.theme()` and `rbw_desktop_ui::motion`; app code holds none of its own.
Timings of behaviour, such as how often the accounts are asked or how long
a selection rests before its item is fetched, are named constants where
they are used. A new colour goes into `Colors` for all four palettes; text
that says something reads at 4.5:1 on every surface.

**Motion** goes through `rbw_desktop_ui::motion`, whose module comment says
how the app moves, and nothing else names a duration or a curve. What
moves or resizes is on a spring (`SELECTION`, `RESIZE`, `SETTLE`), so that
a new target takes over from where it is and how fast it goes; what
appears in place fades (`ARRIVE`), and what leaves goes faster
(`DISMISS`, `QUICK`); things arriving with a duration rather than a
target (sheets, popovers, screens, `PRESENT`, `SCREEN`) follow
`spring_curve`. The helpers: `presence` for what shows and leaves,
`replace` for content replacing content in place, `appear` for content
arriving where there was none, `enter` for a part settling from a few
points off, `reveal` for a line opening under others, `grow` for a box
that springs to its content's height (the generator's value), `slide`
for a selection along rows, which travels to any row and comes in from
the list's edge when it was off screen (`rows_on_screen` says which rows
show; drawn by the rows with `Highlight`, or `selection_track` for rows of
different places, such as a sidebar's),
`settle` for something let go, `screen_replace` and `screen_leave`,
`shake`, `spin`. Key an element animation by the change it shows, so
that drawing the same thing again replays nothing: a revealed value by
its toggle, a verification code by its period, a new value by its count;
content that merely shows another item or another list doesn't fade. They
follow the system's reduced-motion setting, and none lays out what is
around it again except `grow` and `reveal`, whose job it is.

**Keyboard.** Every focusable control draws the focus ring from
the design system (`row_focus_ring` for a row the app builds on
gpui-base's button): outside it on macOS, inside it on GNOME. A list moved through
with the arrow keys is one stop of Tab (`ListRow::in_focusable_list`), and
sheets and alerts trap Tab. Copy shortcuts are the panel's in the vault
too: Cmd/Ctrl-C the password where no text field has the keyboard,
Cmd/Ctrl-Shift-C the username, Cmd/Ctrl-Alt-C the code; in the panel,
Return copies what the item is for and Cmd/Ctrl-O opens it in the vault.
A button with only an icon says what it does in a tooltip after a short
rest (`ICON_DELAY`), its name being its only text; one with a label and a
shortcut says the shortcut after the platform's delay
(`button(…).shortcut(…)`, or `WithTooltip::with_tooltip` on another
element). Tooltips take the platform's style and show centred under the
control (GPUI places tooltips at the pointer; ours moves to the control).
`key_hint` names an action with its key in a line, as under the panel's
list, whose buttons then go `without_tooltip`. `button(…).toggled(on)` shows that what a button turns on is on.
Escape in the vault empties the search, then leaves its field.

## GPUI gotchas

- Updating or reading an entity from a listener that runs inside that
  entity's update panics ("already being updated"). To reach a parent view
  from a child's listener, dispatch an action (`EditItem`).
- `gpui::open_window` (gpui-kit) already wraps the view in gpui-base's
  `Root`, which gives Tab, Shift-Tab and focus traps. Don't wrap it again;
  reach the window's view through `window.root::<gpui::base::Root>()`
  (`window::main_window`).
- gpui-base's `Button` sets the line height to the font size. Text in a
  row built on it needs its own (`ROW_LINE_HEIGHT`).
- A box shadow is painted under the whole element, so a translucent fill
  shows it. GNOME's translucent fields draw their focus ring as a border.
- Text in a column centred with `items_center` takes its own width and
  doesn't wrap; give a sentence `flex_1().min_w_0()` in a full-width row.
- A deferred popover's `on_mouse_down_out` runs before the elements under
  it; it stops propagation so a click outside a menu only closes it.
- `deferred` draws above everything that isn't, sheets included, and takes
  the pointer there too. Keep it for popovers; to draw a part of the layout
  over its neighbours, make it a later sibling instead.
- `svg()` paints only with its own text colour. `ui::Icon` falls back to the
  inherited one.
- `Hsla::opacity(x)` multiplies the alpha; don't pass `color.a * x`.
- GPUI clips to rectangles. A pane that paints at a rounded window corner
  rounds itself with `chrome::corner_radius`.
- There is no backdrop blur, so sheet and popover surfaces are opaque.
- GPUI's Linux text system draws variable fonts (Adwaita Sans, Cantarell) at
  their default weight only. The UI bundles static Inter, which Adwaita Sans
  derives from.
- `KeyBinding::new` doesn't understand `secondary-`; use `secondary!`.
- `uniform_list` rows must all have the height of the first one.
- Element ids must be stable: transitions and other keyed state live under
  them. Two rows with the same id share a transition.
- On X11, GPUI draws its own frame only when it finds a compositing window
  manager with GTK frame extents; its compositor check looks up the wrong
  selection name, so `tools/shot` advertises one on the root window.
- `gpui-pre-apple`'s build script checks the host OS, so checking for macOS
  from Linux needs the empty shader file `tools/check-macos` creates.
- An element that had the keyboard and goes away takes it with it: nothing
  in the window has focus and key bindings stop working. Move the focus
  before removing it (the protected item's prompt, a menu swapping items).
- `role()` on a `div` needs an `id()` first.
- Under Xvfb, `xdotool key shift+F10` arrives as Alt-Shift-F10; shots use the
  Menu key.
- GPUI quits when the last window closes on Linux unless the application's
  quit mode is `Explicit`.
- A single-line `Input` takes Up and Down and does nothing with them. To
  move through a list from a search field, bind them under
  `"YourContext > Input"`, which the later binding wins at that depth.
- Moving the pointer hides every focus ring (`focus_visible`), as on the
  web; screenshots of focus need `tools/shot --keyboard`.
- A key binding of a context matches before a focused button inside it
  sees the key: a dialog binding Return confirms even from its Cancel
  button. Let the focused button take Return instead.
- A one-line `InputState` drops tabs and line breaks from the value it is
  given; compare what it holds with what it held, not with the item.
- A `TextareaState` with `auto_grow` doesn't take Tab, which moves the
  focus on; Return makes a new line and still emits `PressEnter`.
- Children of a column that scrolls shrink before it scrolls; give them
  `flex_none()`.
- A window's actions need something in it focused: without a focused
  element, keys reach only global handlers. But a click anywhere inside an
  element that tracks a focus handle gives it the keyboard, so a window view
  tracks a focus of its own only while no screen or field holds the
  keyboard (`MainWindow` while loading, `QuickPanel` while it has no search
  field).
- `Window::set_native_titlebar_visibility` exists only on macOS.

## Browser extension

`browser/zen` is a WebExtension for Zen and Firefox. It talks to the app
through native messaging: the browser starts the app's own program with the
extension's id among its arguments (`browser::handle_launch`), and the
app then answers on its standard input and output instead of opening a
window (`crates/app/src/browser.rs`). It answers with what rbw-agent has
unlocked, so the browser needs no password of its own.

For Gecko the app writes the host manifest `fastwarden.json` at each normal start: on Windows
beside the app, with `HKCU\Software\Mozilla\NativeMessagingHosts\fastwarden`
pointing at it; on macOS and Linux into the Mozilla and Zen folders. Only
the extension `fastwarden@corexo.github.io` may start it.

To load it: `about:debugging#/runtime/this-firefox` → *Load Temporary
Add-on* → `browser/zen/manifest.json` (the Windows package has it in
`browser-extension`). A temporary add-on is gone after a restart; to keep
it, sign it on addons.mozilla.org as unlisted. Each signature needs a new
`version` in the manifest.

**Passkeys.** The app is the authenticator (`crates/app/src/browser/passkeys.rs`):
it makes the keys, signs, and writes the client data from the address the
browser gives `background.js`, so neither the page nor the extension sees a
private key or names another website. `passkeys-page.js` runs in the page
and stands before `navigator.credentials`, for the top page only.
`passkeys-background.js` asks in a window of the extension's own
(`passkey.html`), which the page can't cover or click: a choice there, with
the vault unlocked, counts as the person's verification, and nothing is
signed or saved without one. What `passkeys.js` suggests in a corner of the
page is only an offer, confirmed in that window too. Whatever the app
doesn't do (nothing stored, other algorithms, "Use the browser instead")
goes to the browser. Passkeys are kept in Bitwarden's format, at most one
made per login, since the official clients use only a login's first.
`browser/test/passkeys.sh` runs all of it but Firefox itself.

### Chrome and Edge (MV3 preview)

Chrome and Edge 127+ use `browser/chromium/worker.js` and the shared login
UI. Only top-level HTTP(S) pages are supported. Select a login from the
popup or use Ctrl+Shift+L (Command+Shift+L on macOS, if not already bound).
The extension can offer to save or update a submitted login. A navigation
to another origin or a worker restart discards pending offers; submit again
if one expires. Chromium passkeys stay with the browser. The Chromium native
host accepts only hello and login requests, not passkey operations.

1. `python3 browser/package.py` produces `target/packages/Fastwarden-Chromium.zip`
   with the manifest at its root. Extract into a clean, stable directory;
   `browser/chromium` alone lacks the shared files. In Developer mode at
   `chrome://extensions` or `edge://extensions`, Load unpacked and note the
   extension ID. Use disposable profiles and synthetic logins for development.
2. Before building the **desktop** app, set `FASTWARDEN_CHROME_EXTENSION_ID`
   and/or `FASTWARDEN_EDGE_EXTENSION_ID` to the corresponding public IDs
   (exactly 32 lowercase letters a–p). These are compile-time settings, not
   runtime overrides. A missing or malformed ID disables that registration
   and origin. Never ship a local test ID. Start the new app normally once;
   demo mode and a second instance do not register hosts.
3. Each browser receives a separate `fastwarden` manifest with one exact
   `chrome-extension://<id>/` in `allowed_origins`. Windows uses
   `fastwarden-chrome.json` and `fastwarden-edge.json` beside the executable,
   referenced by the default value of `HKCU\Software\Google\Chrome\NativeMessagingHosts\fastwarden`
   and `HKCU\Software\Microsoft\Edge\NativeMessagingHosts\fastwarden`, respectively.
   On Linux the directories are `google-chrome/NativeMessagingHosts` and
   `microsoft-edge/NativeMessagingHosts` under `$XDG_CONFIG_HOME` or `~/.config`;
   on macOS `Google/Chrome/NativeMessagingHosts` and `Microsoft Edge/NativeMessagingHosts`
   under `~/Library/Application Support`. Both use `fastwarden.json` there.
   An old manifest alone cannot authorize an ID absent from this binary.

**Checks before release.** `node --test browser/test/chromium.mjs` mocks
Chrome and the native host. `python3 -B browser/test/test_chromium_package.py`
checks the archive in memory. `cargo test --locked -p rbw-desktop browser::`
covers registration, native messages and synthetic logins. Also smoke-test
the actual signed extensions and matching desktop build on each OS, including
locked/missing host, navigation, shortcut, save/update and Windows uninstall.

**Store submission.** Use the same ZIP for separate draft listings in Chrome
Web Store and Microsoft Edge Add-ons. Confirm both assigned IDs in the publisher
dashboards, configure and distribute matching desktop builds before publication,
and increase the extension version for updates. Supply store artwork, screenshots,
support and privacy URLs, data-use declarations and reviewer setup instructions.
Disclose HTTP(S) access for form detection and filling, and `nativeMessaging`
for sending page URLs and login data (including submitted passwords for checking
before a save prompt) to the local app. Saving writes to the configured vault.
No store credentials, private signing material or remote code belong in the ZIP.
Packaging neither signs nor submits an extension.

## Windows

The Windows build is a preview. The `Windows x64` workflow builds the app for
`x86_64-pc-windows-msvc` in release mode (a debug build compiles its shaders
at run time from the build host's cargo registry and opens no window anywhere
else) and uploads the artifact `Fastwarden-Windows-x64`: one folder with
`Fastwarden.exe`, `rbw.exe` and `rbw-agent.exe`. The app runs the `rbw.exe`
beside it; unpack the folder anywhere and start `Fastwarden.exe`.

rbw-ng runs on Windows in the fork `corexo/rbw-ng` (branch `windows`) only,
at the revision in `packaging/rbw-ng-windows-revision`. There the agent
listens on named pipes that only the user's own processes can open, and the
profiles live in `%APPDATA%\rbw[-profile]` and `%LOCALAPPDATA%\rbw[-profile]`.
The app's own files are in `%APPDATA%\timothefcn\RbwDesktop`.

The tray item opens the panel by itself, a window without a title bar or
a place in the taskbar. "Start when you sign in" in Settings is a value in
the registry's `Run` key of the user, which starts the app with
`--background`: no window, while the tray item is on. A second launch reaches the
first through a port on this computer, its number in `instance` in the
cache folder. `crates/app/build.rs` puts `packaging/icon/fastwarden.ico`
in the .exe, as resource 1, which GPUI's windows and the tray item use;
only a build on Windows does, so a cross-compiled app has no tray item.

The Windows x64 workflow also prepares a per-user NSIS installer. Optional
[Authenticode signing](../packaging/windows/signing.md) is a separate release
step. The command line tool's link is not available on Windows yet.

The core crate and rbw-ng cross-compile from Linux with
`--target x86_64-pc-windows-gnu` (mingw-w64), which is enough to run
`rbw.exe` and the backend's test against Vaultwarden on a Windows machine:
build `cargo test -p rbw-desktop-core --test vaultwarden --no-run` for that
target and run it with the variables `crates/core/tests/vaultwarden.sh`
sets. It uses the real profile folders of the user it runs as, so only run
it where rbw has no accounts.

## macOS

The macOS-only code is small and type-checked from Linux by
`tools/check-macos`; CI builds and runs it on a macOS runner
(`tools/smoke-macos`, and `tools/mac-check` over a colourful desktop):

- `ui/src/material.rs`: the system's materials under what GPUI draws, an
  `NSVisualEffectView` placed below GPUI's view and moved with an element's
  bounds, blending with what is behind the window, in the app's light or
  dark appearance; GPUI paints nothing there. The sidebar and the screens
  of their own (lock, sign-in) are on the sidebar material, grey while the
  window is inactive; the menu bar panel is on the popover material. With
  Reduce Transparency, or on a Mac that draws no blur, such as CI's, the
  views are the materials' solid colours.
- `ui/src/platform.rs`: the accent colour from `NSColor.controlAccentColor`.
- `ui/src/chrome.rs`: transparent title bar, traffic lights at (19, 18) over
  the sidebar, in the middle of the toolbars' height, the `Blurred` window
  background.
- Fonts: `.SystemUIFont` and Menlo.
- GPUI's `Blurred` window background strips the system material's tint and
  saturation, and blurs nothing where the system doesn't, leaving the
  desktop sharp behind the window; it only shows while one screen replaces
  another. Surfaces that show a material use `ui::backdrop` instead.
- The Settings window's title bar and traffic lights over its sidebar, the
  app menu's About and Settings… items, Touch ID's switch on the Accounts
  page, and the SSH page's advice to add `IdentityAgent` to `~/.ssh/config`.
- `app/src/tray/macos.rs`: the menu bar item (a template image drawn from
  `app/assets/menu-bar-symbolic.svg`, its right-click menu) and where the
  panel hangs, from the item's `NSStatusItem` window; the panel as a
  `PopUp` window on the blurred material without its title bar.
- `app/src/dock.rs`: the activation policy. The app is a regular one while
  a window other than the panel is open and an accessory, out of the Dock
  and the app switcher, while the menu bar item is all that is left;
  opening the app again reaches it through `on_reopen`. `tools/smoke-macos`
  checks both ways on CI's Mac.

Everything else, the macOS look included, is the code Linux runs and is
checked with `RBW_DESKTOP_THEME=macos-light` / `macos-dark` screenshots.

### Experimental macOS autofill preview

On macOS, build and run with `cargo run --locked -p rbw-desktop --features native-autofill`. Quit any other Fastwarden instance before running the build so the shortcut goes to the test process. Keep an unlocked vault window open. macOS Accessibility permission must be granted to the process that runs Fastwarden. It checks the permission without opening or changing Settings.

1. In Apple's Screen Sharing app, focus a writable native password field. Press **Command–Option–Shift–F**.
2. Select an entry in Fastwarden. Verify the account, entry and destination before confirming. **Cancel Autofill** or Escape cancels the request.
3. Return to the original secure field and press **Command–Option–Shift–F** again within 30 seconds of the first press. This is a real password write, not just a target check. Use only a disposable test account for validation.

Fastwarden checks the system copy of Screen Sharing, the VNC document and window title, and the original secure Accessibility element. It attempts one write to that retained element, with no keyboard simulation, clipboard fallback or automatic retry. Accessibility cannot atomically bind the write to the checked focus or VNC peer. External account locks can also race the final check. Real Screen Sharing compatibility remains unverified. Keep this feature opt-in.

Test sources use fake vaults and synthetic field identities.

```sh
cargo test --locked -p rbw-desktop --features native-autofill autofill
```
