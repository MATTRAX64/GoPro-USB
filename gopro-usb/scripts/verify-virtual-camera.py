"""Validate the DirectShow DLL through a real DirectShow consumer."""
import ctypes
import pathlib
import subprocess
import threading
import time

path = max(pathlib.Path("target/release/build").rglob("GoProCapture.dll"), key=lambda p:p.stat().st_mtime)
dll = ctypes.CDLL(str(path.resolve()))
dll.GoProRegister.argtypes = [ctypes.c_int, ctypes.c_wchar_p, ctypes.c_int]
dll.GoProSenderCreate.restype = ctypes.c_void_p
dll.GoProSend.argtypes = [ctypes.c_void_p, ctypes.c_void_p, ctypes.c_int, ctypes.c_int]
dll.GoProSenderDestroy.argtypes = [ctypes.c_void_p]
slot = 60
try:
    assert dll.GoProRegister(slot, "GoPro USB - Validation", 1) == 0
    process = subprocess.Popen([
        "ffmpeg", "-hide_banner", "-loglevel", "error", "-f", "dshow",
        "-video_size", "800x450", "-i", "video=GoPro USB - Validation",
        "-frames:v", "3", "-pix_fmt", "rgba", "-f", "rawvideo", "pipe:1"
    ], stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    sender = dll.GoProSenderCreate(slot)
    pixels = ctypes.create_string_buffer(bytes([25,75,125,255]) * (800*450))
    stopped = threading.Event()

    def feed():
        while not stopped.is_set():
            dll.GoProSend(sender, pixels, 800, 450)
            time.sleep(1/30)

    worker = threading.Thread(target=feed)
    worker.start()
    try:
        data, error = process.communicate(timeout=15)
        assert process.returncode == 0, error.decode(errors="replace")
        assert len(data) == 800*450*4*3, (len(data), error)
        assert bytes([25,75,125,255]) in data, "Transmitted color not found"
        print("DirectShow enumeration, 3 frames and transmitted pixels verified")
    finally:
        stopped.set()
        worker.join()
        dll.GoProSenderDestroy(sender)
finally:
    print("Unregister:", dll.GoProRegister(slot, "GoPro USB - Validation", 0))
