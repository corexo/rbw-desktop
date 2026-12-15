"""Exercise the packaged Windows agent offline, using a fresh synthetic rbw profile."""

import ctypes as c
from contextlib import contextmanager
from ctypes import wintypes as w
import os
from pathlib import Path
import re
import shutil
import struct
import subprocess
import sys
import tempfile
import uuid


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def winapi(dll, name, result, *args):
    function = getattr(c.WinDLL(dll, use_last_error=True), name)
    function.restype = result
    function.argtypes = args
    return function


def require_amd64(path):
    with path.open("rb") as binary:
        require(binary.read(2) == b"MZ", f"{path.name}: not a PE executable")
        binary.seek(0x3C)
        binary.seek(struct.unpack("<I", binary.read(4))[0])
        require(binary.read(6) == b"PE\0\0\x64\x86", f"{path.name}: not PE AMD64")


def check_pipe_acl(folder, sid):
    ptr = c.c_void_p
    create = winapi("kernel32", "CreateFileW", w.HANDLE, w.LPCWSTR, w.DWORD,
                    w.DWORD, ptr, w.DWORD, w.DWORD, w.HANDLE)
    get_security = winapi("advapi32", "GetSecurityInfo", w.DWORD, w.HANDLE,
                          w.DWORD, w.DWORD, ptr, ptr, ptr, ptr, c.POINTER(ptr))
    free = winapi("kernel32", "LocalFree", ptr, ptr)
    close = winapi("kernel32", "CloseHandle", w.BOOL, w.HANDLE)
    # READ_CONTROL only; no protocol data is sent on this connection.
    pipe = create(rf"\\.\pipe\{folder}-{sid}-socket", 0x20000, 0, None, 3,
                  0x110000, None)  # SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION
    if pipe == ptr(-1).value:
        raise c.WinError(c.get_last_error())
    descriptor, dacl = ptr(), ptr()
    try:
        error = get_security(pipe, 6, 4, None, None, c.byref(dacl), None, c.byref(descriptor))
        if error:
            raise c.WinError(error)
        require_account_dacl(descriptor, dacl, sid)
        print("Named pipe: protected DACL grants access only to the current account", flush=True)
    finally:
        if descriptor:
            free(descriptor)
        close(pipe)


def require_account_dacl(descriptor, dacl, sid):
    # SDDL text is not canonical: Windows can print an account as a short alias.
    # Inspect the live descriptor and compare the actual binary SIDs instead.
    ptr = c.c_void_p
    get_control = winapi("advapi32", "GetSecurityDescriptorControl", w.BOOL, ptr,
                         c.POINTER(w.WORD), c.POINTER(w.DWORD))
    get_acl_info = winapi("advapi32", "GetAclInformation", w.BOOL, ptr, ptr, w.DWORD, w.DWORD)
    get_ace = winapi("advapi32", "GetAce", w.BOOL, ptr, w.DWORD, c.POINTER(ptr))
    parse_sid = winapi("advapi32", "ConvertStringSidToSidW", w.BOOL, w.LPCWSTR, c.POINTER(ptr))
    equal_sid = winapi("advapi32", "EqualSid", w.BOOL, ptr, ptr)
    free = winapi("kernel32", "LocalFree", ptr, ptr)
    control, revision = w.WORD(), w.DWORD()
    if not get_control(descriptor, c.byref(control), c.byref(revision)):
        raise c.WinError(c.get_last_error())
    require(dacl and (control.value & 0x1004) == 0x1004, 'pipe DACL must be present and protected')
    size_info = (w.DWORD * 3)()  # ACL_SIZE_INFORMATION: count, bytes in use, bytes free.
    if not get_acl_info(dacl, c.byref(size_info), c.sizeof(size_info), 2):
        raise c.WinError(c.get_last_error())
    require(size_info[0] == 1, f'pipe DACL must contain one ACE, got {size_info[0]}')
    ace = ptr()
    if not get_ace(dacl, 0, c.byref(ace)) or ace.value is None:
        raise c.WinError(c.get_last_error())
    # ACCESS_ALLOWED_ACE: BYTE type, BYTE flags, WORD size, DWORD mask, SID.
    kind, flags, length, _ = struct.unpack('<BBHI', c.string_at(ace, 8))
    require(kind == 0 and flags == 0 and length >= 16, 'pipe ACE must be an explicit allow entry')
    expected_sid = ptr()
    if not parse_sid(sid, c.byref(expected_sid)):
        raise c.WinError(c.get_last_error())
    try:
        require(equal_sid(ace.value + 8, expected_sid), 'pipe ACE is not for the current account')
    finally:
        free(expected_sid)


@contextmanager
def smoke_folder(package, probe, in_place):
    if in_place:
        # A disposable installed copy: exercise the exact installed agent path.
        staged_probe = package / probe.name
        require(not staged_probe.exists(), 'probe path already exists in installed package')
        shutil.copyfile(probe, staged_probe)
        try:
            yield package
        finally:
            staged_probe.unlink()
        return
    with tempfile.TemporaryDirectory(prefix='Fastwarden Native Smoke ', dir=package.parent) as directory:
        scratch = Path(directory)
        for name in ('rbw.exe', 'rbw-agent.exe'):
            shutil.copyfile(package / name, scratch / name)
        shutil.copyfile(probe, scratch / probe.name)
        yield scratch


def smoke(package, probe, in_place):
    require(os.name == "nt", "the agent smoke requires native Windows")
    names = ("Fastwarden.exe", "rbw.exe", "rbw-agent.exe")
    for name in names:
        require((package / name).is_file(), f"missing packaged executable: {name}")
        require_amd64(package / name)
    require_amd64(probe)
    print("Package: all three executables are PE AMD64", flush=True)

    profile = "fwsmoke-" + uuid.uuid4().hex
    folder = "rbw-" + profile
    env = {key: value for key, value in os.environ.items() if not key.upper().startswith("RBW_")}
    system32 = Path(os.environ["SystemRoot"]) / "System32"
    env["PATH"] = str(system32)
    env["RBW_NONINTERACTIVE"] = "1"
    cli_env = dict(env, RBW_PROFILE=profile)
    roaming, local = (Path(env[key]) / folder for key in ("APPDATA", "LOCALAPPDATA"))
    require(not roaming.exists() and not local.exists(), "synthetic profile already exists")
    pidfile = local / "data" / "run" / "pidfile"
    open_process = winapi("kernel32", "OpenProcess", w.HANDLE, w.DWORD, w.BOOL, w.DWORD)
    image_name = winapi("kernel32", "QueryFullProcessImageNameW", w.BOOL, w.HANDLE,
                       w.DWORD, w.LPWSTR, c.POINTER(w.DWORD))
    wait = winapi("kernel32", "WaitForSingleObject", w.DWORD, w.HANDLE, w.DWORD)
    close = winapi("kernel32", "CloseHandle", w.BOOL, w.HANDLE)
    whoami = subprocess.check_output([system32 / "whoami.exe", "/user", "/fo", "csv", "/nh"],
                                    env=env, timeout=10)
    match = re.search(rb"S-1-\d+(?:-\d+)+", whoami)
    if match is None:
        raise RuntimeError("could not determine the current account SID")
    sid = match.group().decode("ascii")

    with smoke_folder(package, probe, in_place) as scratch:
        def run(exe, *args, child_env=cli_env, timeout=20):
            return subprocess.run([scratch / exe, *args], cwd=scratch, env=child_env,
                                  stdin=subprocess.DEVNULL, check=True, timeout=timeout)

        rbw = "rbw.exe"
        handle = None
        stopped = False
        try:
            run(rbw, "--version")
            run(rbw, "config", "set", "email", "fw-smoke@example.invalid")
            run(rbw, "config", "set", "base_url", "https://example.invalid")
            require(not pidfile.exists(), "agent unexpectedly running before backend action")
            run(probe.name, profile, child_env=env)
            pid = int(pidfile.read_text(encoding="ascii").strip())
            handle = open_process(0x101000, False, pid)  # SYNCHRONIZE | QUERY_LIMITED_INFORMATION
            if not handle:
                raise c.WinError(c.get_last_error())
            image = c.create_unicode_buffer(32768)
            size = w.DWORD(len(image))
            if not image_name(handle, 0, image, c.byref(size)):
                raise c.WinError(c.get_last_error())
            require(Path(image.value).samefile(scratch / "rbw-agent.exe"),
                    "backend did not start the packaged agent")
            require(wait(handle, 0) == 258, "packaged agent did not stay alive")
            check_pipe_acl(folder, sid)
            run(rbw, "stop-agent", timeout=10)
            require(wait(handle, 5000) == 0, "agent stayed alive after stop-agent")
            stopped = True
            print("Packaged agent started and exited (verified using Windows process handle)", flush=True)
        finally:
            try:
                if not stopped and pidfile.exists():
                    run(rbw, "stop-agent", timeout=10)
                    if handle:
                        require(wait(handle, 5000) == 0, "agent cleanup did not exit")
                for path in (roaming, local):
                    if path.exists():
                        shutil.rmtree(path)
            finally:
                if handle:
                    close(handle)


if __name__ == "__main__":
    smoke(Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve(), '--in-place' in sys.argv[3:])
