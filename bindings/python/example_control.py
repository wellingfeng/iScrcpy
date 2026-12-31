"""Minimal Python ctypes example using libiscrcpy (iscrcpy_core.dll)."""

import ctypes
import json
import os
import time
from pathlib import Path


class IscrcpyFrameInfo(ctypes.Structure):
    _fields_ = [
        ("width", ctypes.c_uint32),
        ("height", ctypes.c_uint32),
        ("seq", ctypes.c_uint64),
        ("fps", ctypes.c_double),
        ("data_len", ctypes.c_size_t),
    ]


def load_lib() -> ctypes.CDLL:
    repo = Path(__file__).resolve().parents[2]
    dll = repo / "target" / "release" / "iscrcpy_core.dll"
    if not dll.exists():
        raise FileNotFoundError(f"Build first with `cargo build --release`: {dll}")
    lib = ctypes.CDLL(str(dll))
    lib.iscrcpy_list_devices_json.restype = ctypes.c_void_p
    lib.iscrcpy_free_string.argtypes = [ctypes.c_void_p]
    lib.iscrcpy_connect.argtypes = [ctypes.c_char_p, ctypes.c_int, ctypes.c_char_p, ctypes.c_int]
    lib.iscrcpy_connect.restype = ctypes.c_void_p
    lib.iscrcpy_disconnect.argtypes = [ctypes.c_void_p]
    lib.iscrcpy_tap.argtypes = [ctypes.c_void_p, ctypes.c_float, ctypes.c_float]
    lib.iscrcpy_drag.argtypes = [
        ctypes.c_void_p,
        ctypes.c_float,
        ctypes.c_float,
        ctypes.c_float,
        ctypes.c_float,
        ctypes.c_uint32,
        ctypes.c_uint64,
    ]
    lib.iscrcpy_input_text.argtypes = [ctypes.c_void_p, ctypes.c_char_p]
    lib.iscrcpy_home.argtypes = [ctypes.c_void_p]
    lib.iscrcpy_rotate.argtypes = [ctypes.c_void_p, ctypes.c_int]
    lib.iscrcpy_poll_frame_bgra.argtypes = [
        ctypes.c_void_p,
        ctypes.c_uint64,
        ctypes.POINTER(ctypes.c_uint8),
        ctypes.c_size_t,
        ctypes.POINTER(IscrcpyFrameInfo),
    ]
    return lib


def main() -> None:
    lib = load_lib()
    raw_ptr = lib.iscrcpy_list_devices_json()
    try:
        devices = json.loads(ctypes.string_at(raw_ptr).decode("utf-8"))
    finally:
        lib.iscrcpy_free_string(raw_ptr)
    print("Detected devices:", json.dumps(devices, indent=2, ensure_ascii=False))
    if not devices:
        return

    handle = lib.iscrcpy_connect(None, 0, b"iScrcpy", 0)
    if not handle:
        raise RuntimeError("iscrcpy_connect failed")
    try:
        print("Connected! Sending tap at center...")
        lib.iscrcpy_tap(handle, 0.5, 0.5)
        time.sleep(0.5)
    finally:
        lib.iscrcpy_disconnect(handle)


if __name__ == "__main__":
    main()
