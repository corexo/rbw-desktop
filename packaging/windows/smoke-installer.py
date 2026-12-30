"""Exercise the EXE installer on a disposable Windows CI account (or --demo)."""

import argparse
import ctypes
from ctypes import wintypes
import os
from pathlib import Path
import subprocess
import sys
import time
import uuid
import winreg

HKCU = winreg.HKEY_CURRENT_USER
RUN = r"Software\Microsoft\Windows\CurrentVersion\Run"
ARP = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Fastwarden"
BROWSER = r"Software\Mozilla\NativeMessagingHosts\fastwarden"
CHROMIUM = {
    r"Software\Google\Chrome\NativeMessagingHosts\fastwarden": "fastwarden-chrome.json",
    r"Software\Microsoft\Edge\NativeMessagingHosts\fastwarden": "fastwarden-edge.json",
}
PAYLOAD = (
    "Fastwarden.exe",
    "rbw.exe",
    "rbw-agent.exe",
    "LICENSE.txt",
    "rbw-ng-LICENSE.txt",
    "browser-extension/background.js",
    "browser-extension/content.js",
    "browser-extension/icon.png",
    "browser-extension/manifest.json",
    "browser-extension/passkey.html",
    "browser-extension/passkey.js",
    "browser-extension/passkeys-background.js",
    "browser-extension/passkeys-page.js",
    "browser-extension/passkeys.js",
    "browser-extension/popup.html",
    "browser-extension/popup.js",
)


def require(condition, reason):
    if not condition:
        raise RuntimeError(reason)


def key_exists(path):
    try:
        with winreg.OpenKey(HKCU, path):
            return True
    except FileNotFoundError:
        return False


def get_value(path, name):
    try:
        with winreg.OpenKey(HKCU, path) as key:
            return winreg.QueryValueEx(key, name)
    except FileNotFoundError:
        return None


def set_run(name, data, kind=winreg.REG_SZ):
    with winreg.CreateKeyEx(HKCU, RUN, access=winreg.KEY_SET_VALUE) as key:
        winreg.SetValueEx(key, name, 0, kind, data)


def delete_run(name):
    with winreg.OpenKey(HKCU, RUN, access=winreg.KEY_SET_VALUE) as key:
        winreg.DeleteValue(key, name)


def eventually(predicate, timeout, message):
    end = time.monotonic() + timeout
    while not predicate():
        require(time.monotonic() < end, message)
        time.sleep(0.25)


def visible_window(pid):
    user32 = ctypes.WinDLL('user32', use_last_error=True)
    callback_type = ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)
    user32.EnumWindows.argtypes = [callback_type, wintypes.LPARAM]
    user32.GetWindowThreadProcessId.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.DWORD)]
    user32.IsWindowVisible.argtypes = [wintypes.HWND]

    found = None

    @callback_type
    def visit(hwnd, _):
        nonlocal found
        owner = wintypes.DWORD()
        user32.GetWindowThreadProcessId(hwnd, ctypes.byref(owner))
        if owner.value == pid and user32.IsWindowVisible(hwnd):
            found = hwnd
            return False
        return True

    user32.EnumWindows(visit, 0)
    return found


def check_launch(exe, demo):
    env = os.environ.copy()
    env.pop('RBW_DESKTOP_DEMO', None)
    if demo:
        env['RBW_DESKTOP_DEMO'] = 'first-run,no-icons'
    with subprocess.Popen([exe], cwd=exe.parent, env=env) as app:
        def ready():
            require(app.poll() is None, f"Installed app exited before opening a window: {app.returncode}")
            return visible_window(app.pid)

        try:
            eventually(ready, 30, "Installed app did not open a visible window")
            if not demo:
                manifest = exe.parent / 'fastwarden.json'
                eventually(lambda: manifest.is_file() and get_value(BROWSER, '') == (str(manifest), winreg.REG_SZ),
                           15, 'App did not register its browser manifest')
            print("PASS installed app opened a visible window", flush=True)
        finally:
            if app.poll() is None:
                app.terminate()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('installer', type=Path)
    parser.add_argument('work_dir', type=Path)
    parser.add_argument('--demo', action='store_true')
    parser.add_argument('--agent-probe', type=Path)
    args = parser.parse_args()
    installer = args.installer.resolve()
    require(installer.is_file(), f"Installer not built: {installer}")
    require(args.demo or os.environ.get('GITHUB_ACTIONS') == 'true', 'Use --demo outside disposable CI')
    shortcut = Path(os.environ['APPDATA']) / 'Microsoft/Windows/Start Menu/Programs/Fastwarden.lnk'
    require(not key_exists(ARP) and get_value(RUN, 'Fastwarden') is None and not shortcut.exists()
            and (args.demo or not any(key_exists(path) for path in (BROWSER, *CHROMIUM))),
            'Refusing to touch an existing Fastwarden installation or startup entry')
    run_key_existed = key_exists(RUN)
    token = uuid.uuid4().hex[:12]
    root = args.work_dir.resolve()
    program = root / f"Fastwarden Smoke {token}"
    root.mkdir(parents=True, exist_ok=True)
    # A synthetic fixture outside the program directory; never open real vault data.
    vault = root / f"Synthetic vault {token}"
    vault.mkdir()
    fixture = vault / 'vault-cache.json'
    synthetic = b'{"synthetic":true}'
    fixture.write_bytes(synthetic)
    exe = program / 'Fastwarden.exe'
    manifest = program / 'fastwarden.json'
    uninstaller = program / 'Uninstall.exe'
    user_file = program / 'browser-extension' / 'local-vault-cache.json'
    sentinel = f'FastwardenSmoke-{token}'
    command = f'"{exe}" --background'
    foreign = 'unrelated portable registration'
    try:
        set_run(sentinel, 'unchanged')
        for case in ('opt-in', 'absent', 'foreign', 'wrong-type'):
            # NSIS requires /D to be the last argument, unquoted even with spaces.
            install_cmd = subprocess.list2cmdline([str(installer), '/S']) + f' /D={program}'
            subprocess.run(install_cmd, executable=installer, check=True, timeout=90)
            for name in PAYLOAD:
                require((program / name).is_file(), f'Missing installed file: {name}')
            require(get_value(ARP, 'InstallLocation') == (str(program), winreg.REG_SZ),
                    'Missing per-user Installed Apps entry')
            require(shortcut.is_file(), 'Missing per-user Start Menu shortcut')
            require(get_value(RUN, 'Fastwarden') is None, 'Install enabled autostart')
            if case == 'opt-in':
                if args.agent_probe:
                    subprocess.run([sys.executable, Path(__file__).with_name('smoke-agent.py'),
                                    program, args.agent_probe, '--in-place'], check=True, timeout=90)
                check_launch(exe, args.demo)
                if args.demo:
                    # The demo does not register with the browser. Seed only
                    # the owned file; leave the developer's registry alone.
                    manifest.write_bytes(b'{"name":"fastwarden","test":true}')
                else:
                    # Even builds without store IDs must uninstall older registrations.
                    for path, filename in CHROMIUM.items():
                        pointer = program / filename
                        if not pointer.exists():
                            pointer.write_bytes(b'{"name":"fastwarden","test":true}')
                        if not key_exists(path):
                            with winreg.CreateKeyEx(HKCU, path, access=winreg.KEY_SET_VALUE) as key:
                                winreg.SetValueEx(key, '', 0, winreg.REG_SZ, str(pointer))
                        require(get_value(path, '') == (str(pointer), winreg.REG_SZ),
                                'Unexpected Chromium native host pointer')
                set_run('Fastwarden', command)
                # Exercise a repair/upgrade in place with a pre-existing opt-in.
                subprocess.run(install_cmd, executable=installer, check=True, timeout=90)
                require(get_value(RUN, 'Fastwarden') == (command, winreg.REG_SZ), 'Upgrade changed autostart')
            elif case == 'foreign':
                set_run('Fastwarden', foreign)
                user_file.write_bytes(synthetic)
            elif case == 'wrong-type':
                set_run('Fastwarden', command, winreg.REG_EXPAND_SZ)
            subprocess.run([uninstaller, '/S'], check=True, timeout=90)
            # NSIS copies the uninstaller to a temporary directory before removal.
            eventually(lambda: not key_exists(ARP), 20, 'Uninstall left installation registration')
            if case == 'foreign':
                require(user_file.read_bytes() == synthetic, 'Uninstall removed an unmanaged file')
                user_file.unlink()
                user_file.parent.rmdir()
                program.rmdir()
            require(not program.exists(), f'Uninstall left program files: {[p.name for p in program.iterdir()] if program.exists() else []}')
            if not args.demo:
                require(not any(key_exists(path) for path in (BROWSER, *CHROMIUM)),
                        'Uninstall left the installed browser host registration')
            require(not shortcut.exists(), 'Uninstall left a Start Menu shortcut')
            value = get_value(RUN, 'Fastwarden')
            if case == 'foreign':
                require(value == (foreign, winreg.REG_SZ), 'Uninstall changed an unrelated Fastwarden value')
                delete_run('Fastwarden')
            elif case == 'wrong-type':
                require(value == (command, winreg.REG_EXPAND_SZ), 'Uninstall deleted a non-REG_SZ value')
                delete_run('Fastwarden')
            else:
                require(value is None, 'Uninstall left the Fastwarden startup value')
            require(get_value(RUN, sentinel) == ('unchanged', winreg.REG_SZ), 'Uninstall changed a different Run value')
            require(fixture.read_bytes() == synthetic, 'Uninstall changed synthetic vault data')
            print(f'PASS install/uninstall: {case}', flush=True)
    finally:
        try:
            if uninstaller.is_file():
                subprocess.run([uninstaller, '/S'], check=True, timeout=90)
        finally:
            if get_value(RUN, 'Fastwarden') in ((command, winreg.REG_SZ), (foreign, winreg.REG_SZ),
                                                (command, winreg.REG_EXPAND_SZ)):
                delete_run('Fastwarden')
            if get_value(RUN, sentinel) == ('unchanged', winreg.REG_SZ):
                delete_run(sentinel)
            if not args.demo:
                for path, filename in {BROWSER: manifest.name, **CHROMIUM}.items():
                    if get_value(path, '') == (str(program / filename), winreg.REG_SZ):
                        with winreg.OpenKey(HKCU, path, access=winreg.KEY_SET_VALUE) as key:
                            winreg.DeleteValue(key, '')
            if not run_key_existed and key_exists(RUN):
                with winreg.OpenKey(HKCU, RUN) as key:
                    empty = winreg.QueryInfoKey(key)[:2] == (0, 0)
                if empty:
                    winreg.DeleteKey(HKCU, RUN)


if __name__ == '__main__':
    main()
