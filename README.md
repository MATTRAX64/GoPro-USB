<div align="center">
  <img src="Screen.png" alt="GoPro USB camera logo" width="500">
  <h1>GoPro USB</h1>
</div>

Use a compatible GoPro as a webcam on Windows 11. Preview the USB feed, adjust the image live, and send it to recording or streaming apps through a DirectShow virtual camera.

## Get started

1. Install Microsoft Edge WebView2 Runtime and an FFmpeg build with the `zmq` filter. Add FFmpeg to your `PATH`.
2. Connect your GoPro with a USB data cable and run `gopro-usb.exe`.
3. Once the preview appears, select the **GoPro USB** camera in your recording or streaming app.

The HERO13 Black was tested at 720p and 1080p around 30 FPS. Higher output settings can use upscaling or frame blending. Media Foundation support is experimental.

## Build from source

Install Rust with the stable x64 MSVC toolchain and Visual Studio Build Tools with C++ support for x64 and x86 and Windows SDK 10.0.26100 or later.

```powershell
cargo +stable-x86_64-pc-windows-msvc build --release --locked
```

The executable is saved to `target/release/gopro-usb.exe`.

The DirectShow component adapts UnityCapture. Its [MIT notice](third_party/UnityCapture/Source/UnityCaptureFilter.cpp) is included in the source.
