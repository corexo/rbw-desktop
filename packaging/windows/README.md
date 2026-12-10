# Fastwarden installer for Windows 11 x64

Download `Fastwarden-Installer-Windows-x64` from a successful **Windows x64** Actions run, extract it, verify the `.sha256`, and run `Fastwarden-Setup-Windows-x64.exe`. The installer is unsigned. It installs the native app, the two rbw-ng executables, and the optional browser-extension files under `%LOCALAPPDATA%\Programs\Fastwarden`, creates a Start Menu shortcut, and requires no administrator privileges or system-wide service.

To remove it, quit Fastwarden and use **Settings → Apps → Installed apps → Fastwarden → Uninstall** from the same Windows account. If an installed agent still holds a program file open, stop the relevant rbw profile's agent with the bundled `rbw.exe stop-agent` and retry. The uninstaller removes known program files, the Start Menu shortcut, and its own per-user registration; it does not purge vault data or remove other files. It does not read or write other users' hives. Upgrades stay in the same install directory.

## CI and local rebuilds

The workflow builds app and agent in release mode using Cargo lockfiles and the pinned Windows rbw-ng revision. It uses a SHA-256-pinned NSIS archive and checks that packaging the same payload from a second directory with fresh timestamps produces byte-identical unsigned installers. This is a check of the packaging stage, not of bitwise identity across separate Rust/MSVC rebuilds or hosted runner images. The installer and checksum are uploaded only after the installation, visible app start, installed-agent IPC and uninstall checks pass.

To reproduce the packaging stage with a staged payload on Windows, run `python packaging/windows/build-installer.py target/packages/Fastwarden target/installer` from the repository root. See the `Package` step in `.github/workflows/windows-demo.yaml` for the expected layout. `--nsis-zip` accepts an offline copy of the exact pinned compiler archive. Run `python packaging/windows/smoke-installer.py target/installer/Fastwarden-Setup-Windows-x64.exe target/installer-smoke --demo` from a test account without an existing Fastwarden installation or startup entry.

## Autostart contract

In **Settings → General**, **Start Fastwarden when I sign in to Windows** is off for a Windows account that has no Fastwarden registration. Installation must not create one. Only the user's switch writes the registration; it needs no elevation. Windows may independently suppress registered startup apps in its own startup settings.

| Item | Value |
| --- | --- |
| Registry key | `HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\Run` |
| Value name | `Fastwarden` |
| Value type | `REG_SZ` |
| Value data | `"<absolute path to Fastwarden.exe>" --background` |

`--background` requests tray startup; it does not request or perform a vault unlock. A vault already unlocked in a running agent is not locked by launching Fastwarden. The command carries no account or credential data.

**Uninstall:** The installer checks the current account's installation receipt. It removes the Run value only if its type and command match the installed executable. An absent value or a different command is left alone. It never removes the shared `Run` key or changes its other values, `HKEY_LOCAL_MACHINE`, other users' hives, or vault data. Do not broker this per-user uninstall through a service or a different account.

**Upgrade:** Preserve the existing opt-in or opt-out. The installer refuses a directory change in place; uninstall first to move the app.

The native Windows test `autostart::tests::current_user_registration_is_opt_in_and_idempotent` exercises the registry sequence under an isolated `HKEY_CURRENT_USER` test key so it cannot change the runner account's actual sign-in behavior. The Windows workspace test job includes it. A real Windows sign-out/sign-in and uninstall test belongs to installer acceptance.
