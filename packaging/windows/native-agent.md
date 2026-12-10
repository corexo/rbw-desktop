# Windows x64 installer handoff: native rbw-ng

Use the `Fastwarden-Windows-x64` artifact from the Windows x64 workflow. It is an unpacked payload, not the installer. Preserve these files together in the same install directory:

| File | Role |
| --- | --- |
| `Fastwarden.exe` | Windows GUI, built in release mode |
| `rbw.exe` | CLI used by the app's `RbwBackend` |
| `rbw-agent.exe` | Agent launched on demand by the CLI |
| `browser-extension/` | Existing optional browser-extension payload |

The three executables target `x86_64-pc-windows-msvc`. The CLI and agent must be built from the **same commit** in `packaging/rbw-ng-windows-revision` (`corexo/rbw-ng`, currently `864c3f52afe73552c619205f330316c7c20b0011`). The separate Unix pin is not a Windows substitute. The smoke probe is not part of the installed payload.

## Start contract

- Normal shortcut or first launch: run `"<InstallDir>\Fastwarden.exe"` without arguments, as the interactive account. Do not set `RBW_DESKTOP_DEMO`, `RBW_DESKTOP_RBW`, or `RBW_PROFILE` in the installer or shortcut. The backend uses the adjacent CLI by default when packaged correctly.
- Optional user-enabled autostart: `"<InstallDir>\Fastwarden.exe" --background`. The installer must not create this entry by default. See the separate autostart handoff for uninstall behavior.
- Do not register an agent service, add to `PATH`, or launch/elevate `rbw-agent.exe` from the installer. The packaged CLI starts its sibling agent when needed. The agent stores per-profile state under the Windows account's application-data directories. Do not remove that state on uninstall.
- IPC uses a local named pipe scoped by profile and Windows user SID. The pinned agent configures a protected DACL granting access only to that SID and rejects remote clients; the CLI also verifies the server SID. There are no installer-managed pipe permissions.

## Verification gate

The Windows workflow keeps the headless app and fork tests. Before uploading the payload it also runs `smoke-agent.py`: verify PE AMD64 for the three staged executables; use the actual `RbwBackend` with a disposable profile and a copy of the bundled CLI/agent in a path containing spaces; require a Lock ACK, inspect the running pipe DACL, and wait on the agent process handle after `stop-agent`. The smoke does not contact a Vaultwarden server or launch the GUI.

Installer install/uninstall and GUI use with a synthetic vault remain downstream acceptance tests. The DACL inspection is not a login test from a second Windows account; the smoke's bounded runner timeout does not establish a product-level startup timeout.
