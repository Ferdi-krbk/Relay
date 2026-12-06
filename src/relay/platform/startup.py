"""Kaspersky-safe Windows Startup folder (.lnk) management using native Win32 COM (zero PowerShell/Registry)."""
from __future__ import annotations

import ctypes
from ctypes import wintypes
import os
from pathlib import Path
import sys

# COM GUIDs for ShellLink / IShellLinkW / IPersistFile
_CLSCTX_INPROC_SERVER = 0x1
_COINIT_APARTMENTTHREADED = 0x2


class _GUID(ctypes.Structure):
    _fields_ = [
        ("Data1", wintypes.DWORD),
        ("Data2", wintypes.WORD),
        ("Data3", wintypes.WORD),
        ("Data4", ctypes.c_ubyte * 8),
    ]


def _guid(s: str) -> _GUID:
    import uuid

    u = uuid.UUID(s)
    d4 = (ctypes.c_ubyte * 8)(*u.bytes[8:])
    return _GUID(u.time_low, u.time_mid, u.time_hi_version, d4)


_CLSID_SHELL_LINK = _guid("00021401-0000-0000-C000-000000000046")
_IID_ISHELL_LINK_W = _guid("000214F9-0000-0000-C000-000000000046")
_IID_IPERSIST_FILE = _guid("0000010B-0000-0000-C000-000000000046")


def _com_vtable_fn(obj_ptr: ctypes.c_void_p, index: int, restype, *argtypes):
    vtable = ctypes.cast(obj_ptr, ctypes.POINTER(ctypes.POINTER(ctypes.c_void_p))).contents
    return ctypes.WINFUNCTYPE(restype, ctypes.c_void_p, *argtypes)(vtable[index])


def _write_shortcut_native(lnk_path: Path, target: str, arguments: str, workdir: str, description: str) -> None:
    """Create a Windows .lnk file directly via ole32 COM IShellLinkW (no PowerShell or cmd subprocess)."""
    ole32 = ctypes.windll.ole32
    hr_init = ole32.CoInitializeEx(None, _COINIT_APARTMENTTHREADED)
    did_init = hr_init in (0, 1)  # S_OK or S_FALSE
    shell_link = ctypes.c_void_p()
    persist_file = ctypes.c_void_p()
    try:
        hr = ole32.CoCreateInstance(
            ctypes.byref(_CLSID_SHELL_LINK),
            None,
            _CLSCTX_INPROC_SERVER,
            ctypes.byref(_IID_ISHELL_LINK_W),
            ctypes.byref(shell_link),
        )
        if hr != 0 or not shell_link.value:
            raise OSError(f"CoCreateInstance(IShellLinkW) failed: 0x{hr & 0xFFFFFFFF:08x}")

        # IShellLinkW vtable indices:
        # 0: QueryInterface, 1: AddRef, 2: Release,
        # 7: SetDescription, 9: SetWorkingDirectory, 11: SetArguments, 20: SetPath
        set_path = _com_vtable_fn(shell_link, 20, ctypes.c_long, wintypes.LPCWSTR)
        set_args = _com_vtable_fn(shell_link, 11, ctypes.c_long, wintypes.LPCWSTR)
        set_workdir = _com_vtable_fn(shell_link, 9, ctypes.c_long, wintypes.LPCWSTR)
        set_desc = _com_vtable_fn(shell_link, 7, ctypes.c_long, wintypes.LPCWSTR)
        query_if = _com_vtable_fn(shell_link, 0, ctypes.c_long, ctypes.POINTER(_GUID), ctypes.POINTER(ctypes.c_void_p))

        for fn, val in (
            (set_path, target),
            (set_args, arguments),
            (set_workdir, workdir),
            (set_desc, description),
        ):
            rc = fn(shell_link, val)
            if rc != 0:
                raise OSError(f"IShellLinkW setter failed: 0x{rc & 0xFFFFFFFF:08x}")

        rc = query_if(shell_link, ctypes.byref(_IID_IPERSIST_FILE), ctypes.byref(persist_file))
        if rc != 0 or not persist_file.value:
            raise OSError(f"QueryInterface(IPersistFile) failed: 0x{rc & 0xFFFFFFFF:08x}")

        # IPersistFile vtable index 6: Save(LPCOLESTR pszFileName, BOOL fRemember)
        save_fn = _com_vtable_fn(persist_file, 6, ctypes.c_long, wintypes.LPCWSTR, wintypes.BOOL)
        rc = save_fn(persist_file, str(lnk_path), True)
        if rc != 0:
            raise OSError(f"IPersistFile.Save failed: 0x{rc & 0xFFFFFFFF:08x}")
    finally:
        if persist_file.value:
            _com_vtable_fn(persist_file, 2, wintypes.ULONG)(persist_file)
        if shell_link.value:
            _com_vtable_fn(shell_link, 2, wintypes.ULONG)(shell_link)
        if did_init:
            ole32.CoUninitialize()


def startup_shortcut_path() -> Path:
    appdata = os.environ.get("APPDATA", "")
    if appdata:
        return Path(appdata) / "Microsoft" / "Windows" / "Start Menu" / "Programs" / "Startup" / "Relay.lnk"
    return Path.home() / "AppData" / "Roaming" / "Microsoft" / "Windows" / "Start Menu" / "Programs" / "Startup" / "Relay.lnk"


def is_startup_enabled() -> bool:
    return startup_shortcut_path().is_file()


def set_startup_enabled(enabled: bool) -> bool:
    """Create or remove a standard Startup folder .lnk shortcut with --minimized."""
    lnk = startup_shortcut_path()
    if not enabled:
        try:
            lnk.unlink(missing_ok=True)
        except OSError:
            pass
        return False

    if getattr(sys, "frozen", False):
        target = sys.executable
        arguments = "--minimized"
        workdir = str(Path(sys.executable).parent)
    else:
        target = sys.executable
        arguments = "-m relay --minimized"
        workdir = str(Path(__file__).resolve().parents[3])

    lnk.parent.mkdir(parents=True, exist_ok=True)
    _write_shortcut_native(lnk, target, arguments, workdir, "Relay DPI & DoH Proxy")
    return lnk.is_file()
