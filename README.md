# Kaiju's Dashboard

A small, native Windows control center for multi-monitor setups. It uses the Windows display APIs and native DDC/CI; there is no web runtime or always-on polling loop.

## Download for Windows

### [⬇ Download Kaiju's Dashboard for Windows (64-bit)](https://github.com/KaijuCake/Kaiju-s-Dashboard/releases/download/v0.1.0-beta.1/KaijusDashboard-Windows-x64.zip)

1. Download the ZIP and choose **Extract All**.
2. Open `kaijus-dashboard.exe` in the extracted folder.

Works on 64-bit Windows 10 and 11. No installer is needed. If replacing a running version, right-click its notification-area icon and choose **Quit** first.

This is an unsigned beta, so Windows may show a publisher warning. Review the source or verify the download's [SHA-256 checksum](https://github.com/KaijuCake/Kaiju-s-Dashboard/releases/download/v0.1.0-beta.1/KaijusDashboard-Windows-x64.zip.sha256) before running it. See the [beta release page](https://github.com/KaijuCake/Kaiju-s-Dashboard/releases/tag/v0.1.0-beta.1) for release notes.

## What it does

- Adjust supported hardware brightness, monitor speaker gain and contrast, plus built-in screen brightness where Windows exposes it.
- See your active extended displays on a proportional setup map, including portrait and unequal-resolution displays.
- Arrange screens by dragging a display tile, then choose **Preview layout**. You can reset staged positions without touching Windows. Tab to the map, press Space to cycle displays, and use arrow keys to nudge. A valid arrangement must remain edge-connected without overlap. The app keeps the same physical primary display and does not change resolution or refresh rate.
- The layout is a temporary preview until you keep it. The dashboard worker reverts an unconfirmed preview after 15 seconds, and the Revert control restores the previous positions. A topology change is handled conservatively; use Windows Display settings if the app cannot safely restore the saved arrangement.
- Open Windows Display Settings for unsupported or duplicated-display layouts, or more advanced changes.

The dashboard has a taskbar button when open, and a notification-area icon for background access. Minimize to keep the window on the taskbar; closing hides it in the tray. Right-click the tray icon and select **Quit** to exit.

Supported controls vary by monitor, driver, and connection. Enable DDC/CI in the monitor's own menu if available. Speaker volume controls monitor hardware gain, not the Windows system volume. DDC/CI operations run off the UI thread with coalescing to avoid sending a request for every slider movement.

## Build on Windows

Use Windows 10 or 11 and stable Rust. The MSVC Rust target requires Visual Studio C++ Build Tools and the Windows SDK. The GNU target requires a MinGW-w64 toolchain with `dlltool` on the build machine.

```powershell
cargo build --release --locked
& .\target\release\kaijus-dashboard.exe
```

To produce a unique, portable ZIP with a checksum, run from a checkout:

```powershell
.\scripts\PackageDashboard.ps1 -Target x86_64-pc-windows-msvc
```

If you use the GNU toolchain, pass `-Target x86_64-pc-windows-gnu` instead. The ZIP contains the executable, the README, and available third-party license notices. It doesn't install a service or change startup settings. Extract before launching. If another version is already running, choose **Quit** from its tray menu first so the single-instance check can open the new version.

## Windows verification checklist

Use a spare or non-critical session if testing display arrangements. Save any work first.

1. Open the dashboard, minimize and restore from the taskbar, close to the notification area, reopen, and exit by choosing Quit.
2. Switch monitor configurations (include portrait, mixed DPI and negative-coordinate screens). Confirm the map matches Windows Display Settings and the physical primary stays unchanged.
3. Drag a screen to a valid adjacent position, inspect the preview, and **Revert**. Repeat and let the 15-second timeout elapse. Confirm the original arrangement returns. Finally preview a change and **Keep** it if intended.
4. Try a disconnected or overlapping placement, duplicated screens, and a topology change during a preview. Verify valid moves snap to edges, unsafe changes are rejected, and Windows settings remains available.
5. Drag supported brightness, contrast, and volume sliders quickly. The number should respond immediately and settle to the confirmed monitor value; unsupported controls stay safe. Test resizing, scrolling, keyboard focus, and monitor hotplug.

## License

[MIT](LICENSE)
