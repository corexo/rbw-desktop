"""Exercise the packaged Windows agent offline, using a fresh synthetic rbw profile."""

import ctypes as c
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
    to_sddl = winapi("advapi32", "ConvertSecurityDescriptorToStringSecurityDescriptorW",
                     w.BOOL, ptr, w.DWORD, w.DWORD, c.POINTER(ptr), ptr)
    free = winapi("kernel32", "LocalFree", ptr, ptr)
    close = winapi("kernel32", "CloseHandle", w.BOOL, w.HANDLE)
    # READ_CONTROL only; no protocol data is sent on this connection.
    pipe = create(rf"\\.\pipe\{folder}-{sid}-socket", 0x20000, 0, None, 3,
                  0x110000, None)  # SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION
    if pipe == ptr(-1).value:
        raise c.WinError(c.get_last_error())
    descriptor, text = ptr(), ptr()
    try:
        error = get_security(pipe, 6, 4, None, None, None, None, c.byref(descriptor))
        if error:
            raise c.WinError(error)
        if not to_sddl(descriptor, 1, 4, c.byref(text), None):
            raise c.WinError(c.get_last_error())
        acl = c.wstring_at(text)
        require(acl.startswith("D:P") and re.fullmatch(
            rf"D:P\(A;;[^;]+;;;{re.escape(sid)}\)", acl),
            "running pipe must have a protected DACL with only one allow ACE for this account")
        print("Named pipe: protected DACL grants access only to the current account", flush=True)
    finally:
        if text:
            free(text)
        if descriptor:
            free(descriptor)
        close(pipe)


def smoke(package, probe):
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

    # Keep the actual artifact untouched. Always exercise paths with spaces.
    with tempfile.TemporaryDirectory(prefix="Fastwarden Native Smoke ",
                                     dir=package.parent) as directory:
        scratch = Path(directory)
        for name in names[1:]:
            shutil.copyfile(package / name, scratch / name)
        shutil.copyfile(probe, scratch / probe.name)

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
    smoke(Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve())
