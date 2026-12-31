# Kaiju's Dashboard

A small native Windows tray app for controlling your displays.

- Adjust hardware brightness, speaker volume, and contrast on external monitors that support DDC/CI.
- Adjust the built-in screen's brightness when Windows exposes it.
- Swap two extended displays, with 15 seconds to confirm the change. Open Windows Display Settings for other arrangements.

Open the dashboard from its icon in the notification area. Closing the window keeps the dashboard in the tray. Right-click the tray icon and choose **Quit** to exit.

Available controls depend on the monitor, graphics driver, and connection. Enable DDC/CI in the monitor's menu if it has that option. Speaker volume adjusts the monitor's own gain. Display adapters and docks can affect which commands reach the monitor.

## Build on Windows

Use Windows 10 or 11 and stable Rust. The MSVC Rust target uses Visual Studio C++ Build Tools and the Windows SDK. The GNU target uses a MinGW-w64 toolchain with `dlltool` on the build machine.

```powershell
cargo build --release --locked
& .\target\release\kaijus-dashboard.exe
```

The app uses Windows system libraries and native controls. DDC/CI requests run on a background thread. The worker waits for commands while the dashboard is idle.

## License

[MIT](LICENSE)
