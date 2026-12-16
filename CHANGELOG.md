# Changelog

## Unreleased

* A PIN unlocks every account it was set for, in place of their master
  passwords, also after a restart: set it under Settings, Accounts, with at
  least six characters. An account unlocked with its password joins it, and
  five wrong PINs remove it. Its key is sealed with Windows' DPAPI on
  Windows, in the login keychain on macOS, and with a file only the user can read on Linux. Needs
  rbw-ng with `rbw lock --keep-session`.
* Account management overhaul: give accounts custom display names, reorder
  them, manage per-account lock timeouts with "Apply to All", view last sync
  times, sync/lock/unlock/remove accounts from Settings, Accounts, lock all
  accounts at once (`Lock All` in menus and tray), and change the PIN or see
  and manage which accounts are covered by it.
* With several accounts, all of them show in the sidebar, on the lock screen
  and in the menu bar panel, locked ones with a lock, and switch with a click
  or Ctrl+1 to Ctrl+9.
* A browser extension for Zen and Firefox (`browser/zen`) fills in logins
  from the app, by its button or Ctrl+Shift+L, and offers to save logins
  sent from a page. The app registers itself for it at each start; what
  rbw-agent has unlocked is unlocked in the browser.
* The extension saves passkeys in the vault and signs in with them, the ones
  from Bitwarden too, and suggests them where a page asks. The private keys
  stay in the app, and when a PIN is set it verifies passkey requests.
* Saved passkeys now show in the item view and item editor, where they can be
  removed, and can be filtered in the vault list via "With Passkey" or found
  through search.
* Windows x64 preview: the app runs on real vaults with a native rbw-ng,
  shipped as one folder with `rbw.exe` and `rbw-agent.exe`, with its icon, the
  tray item and its panel, a start at sign-in, and one copy at a time. The command line tool
  stays Unix-only.

## [0.1.0] - 2026-11-26

Security hardening, faster syncs and polls with rbw-ng 1.19.0, and smoother
rendering across large vaults.

### Security

* Mark copied secrets as concealed and transient on the macOS pasteboard so
  clipboard managers and Universal Clipboard skip them, wipe clipboard
  readback buffers, and clear generated passwords on lock.
* Copy Secure Notes as secrets (auto-cleared after the configured delay and on
  lock), mask notes in cached item shapes, and drop cached vault views and
  item shapes immediately on lock or account switch.
* Require master-password reprompt before deleting protected items and expire
  item reprompts after 120 seconds of idle time.
* Tighten config and session directory/file permissions (`0700` / `0600`), use
  unique atomic writes for JSON files, harden website icon fetching against
  private addresses and oversized files, and reject control characters and
  whitespace in URLs opened from items.
* Fix `rbw` non-interactive status polls overwriting the agent's interactive
  environment, keeping SSH agent confirmation prompts working while
  Fastwarden is open.

### Performance & Reliability

* Use `rbw profiles --status`, `rbw item get --with-code`, and
  `rbw item list --type` from rbw-ng 1.19.0, coalesce overlapping status polls,
  and cache the vault snapshot for instant frame-0 menu bar panel opens.
* Keep scrolling, hovering, and searching under 16 ms per frame on 5,000-item
  vaults: isolated TOTP countdown updates, precomputed sidebar counts and
  search blobs, host-keyed icon caching, lazy popovers and Settings pages,
  and gap-free list pointer tracking.
* Make startup backend discovery non-blocking with loading placeholders,
  serialize preference saves, and fix subprocess timeout hangs.

## [0.0.1] - 2026-11-25

The first release, for macOS 12 or later and Linux, with rbw-ng 1.19.0
inside.

* Several accounts side by side, on bitwarden.com, bitwarden.eu or your own
  server, with two-step login and new device codes.
* Logins, cards, identities, notes and SSH keys to search, sort, copy,
  create, edit, move and delete. Verification codes count down.
* A generator for passwords, passphrases and PINs.
* A menu bar item, or a tray item on Linux, with the items used last and
  the generator. It keeps the app running once its windows are closed, and
  out of the Dock on macOS.
* Unlock with Touch ID on a Mac that has it.
* rbw's SSH agent, set up as a login service from Settings.
* The `rbw` command line tool, put on `PATH` from Settings.
