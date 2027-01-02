# Kaiju's Dashboard

A small, native Windows control center for multi-monitor setups. It uses the Windows display APIs and native DDC/CI; there is no web runtime or always-on polling loop.

## Download for Windows

### [⬇ Download Kaiju's Dashboard for Windows (64-bit)](https://github.com/KaijuCake/Kaiju-s-Dashboard/releases/download/v0.1.9-beta.1/KaijusDashboard-Windows-x64.zip)

1. Download the ZIP and choose **Extract All**.
2. Open `kaijus-dashboard.exe` in the extracted folder.

Works on 64-bit Windows 10 and 11. No installer is needed. If replacing a running version, right-click its notification-area icon and choose **Quit** first.

This is an unsigned beta, so Windows may show a publisher warning. Review the source or verify the download's [SHA-256 checksum](https://github.com/KaijuCake/Kaiju-s-Dashboard/releases/download/v0.1.9-beta.1/KaijusDashboard-Windows-x64.zip.sha256) before running it. See the [beta release page](https://github.com/KaijuCake/Kaiju-s-Dashboard/releases/tag/v0.1.9-beta.1) for release notes. The [previous beta](https://github.com/KaijuCake/Kaiju-s-Dashboard/releases/tag/v0.1.8-beta.1) remains available if needed.

## What it does

### Displays
- Arrange active extended monitors using the proportional setup map, including portrait, mixed sizes and negative desktop coordinates. Drag a tile, then preview it. Tab to the map and use Space to select, arrow keys to nudge, or Ctrl+arrow to move to another connected edge.
- Save named arrangements and restore them by shortcut. Select a monitor on the display map and click **Make primary**, then Keep or Revert within 15 seconds. Profiles match physical monitor identity, not an unstable Windows display number. Restoration is limited to the same compatible active extended displays and saved dimensions. Change the active topology first, then load or save the matching arrangement.
- Set a connected display to extend, duplicate a chosen active source, or pause it without unplugging it; use **PC screen only** (built-in displays), **Second screen only** (external displays), or **Extend all** when Windows reports a suitable, unambiguous configuration. Available actions depend on the actual connected targets and driver. An unavailable target or the last active display cannot be paused. A duplicated display does not gain independent arrangement or hardware controls merely because it has a separate physical screen.
- Select from driver-reported size, refresh-rate and rotation combinations. Unsupported, duplicated or no-longer-active displays are rejected. Fractional refresh rates are shown using Windows' nominal integer-Hz labels; the driver must validate an exact requested mode.
- All arrangement, primary, mode and topology changes are temporary until explicitly kept within 15 seconds. For Pause, the dashboard moves its confirmation to a verified surviving display when possible; a topology-induced minimize can recover once during the transition. Click **Keep** to persist the change. Revert, a timeout, explicitly minimizing or closing the dashboard attempts to restore the original configuration. The dashboard waits briefly for the native topology readback to settle and preserves failure details through refresh. If Windows changes the topology independently, the dashboard refuses to overwrite unrelated settings and directs you to Windows Display Settings.

### Monitor controls
- Adjust supported monitor hardware brightness, contrast and speaker gain. Integrated panel brightness works where Windows exposes it. Speaker gain changes the monitor's own hardware, not Windows system volume. Paused displays and ambiguous cloned output paths do not expose writable DDC/CI controls.
- Shift all supported brightness levels together from fresh hardware readings; a shared limit constrains the group, and actual monitor rounding is reported. Save and restore named hardware settings presets by physical monitor identity. Unavailable devices/settings are not changed; individual errors and actual values are reported.
- Load input source and color preset options on demand. Only readable, firmware-advertised choices are offered. Switching inputs is never automatic: it can lose the screen or software connection, so confirm the specific change and be ready to use the monitor's physical input menu to return. Color changes have readback verification.

### Peripheral batteries
- Open **Devices** to see current reported battery percentages, charging and connection status. The dashboard first uses Windows device metadata, and can supplement Logitech battery data with bounded, read-only HID++ getters on validated vendor interfaces. The native provider covers compatible directly connected mice/keyboards and selected Unifying, Bolt, Nano and LIGHTSPEED receivers; compatibility depends on the actual receiver, HID report descriptors and firmware. For Logitech G903/G903 HERO on a compatible C539 LIGHTSPEED receiver, the voltage-only battery report can be displayed as an explicitly labeled approximate percentage (`~50%`, for example). Exact reported percentages take precedence; the estimate may differ from G HUB. Physical compatibility depends on the device and has not been verified on every model. Unavailable values stay unknown and older readings after a failed check are labeled stale.
- **Optional wider receiver support:** if [BatteryHub](https://github.com/krisgfx9/Wireless-Device-Battery-Monitor) is already running and its documented local status export is fresh, Devices uses that snapshot instead of polling the same hardware again. BatteryHub is a separate GPLv3 application, not bundled or launched by this dashboard.
- Right-click Kaiju’s Dashboard in **Show hidden icons** and enable **Show battery on taskbar**, or use the Devices page. The widget initially follows the lowest current connected-device battery. Use the device cards to select which mice, keyboards, headsets, controllers and other accessories appear, with a category icon and exact or visibly marked estimated battery percentage for each. Selections are saved locally by device identity, and missing or outdated readings show an unknown marker. Click the widget to open Devices. The compact device-symbol + percentage strip prefers a verified gap directly left of the hidden-icons caret. Up to four selected devices fit, or fewer in a smaller gap. Extra selections remain saved and are indicated in Devices. A standard Windows notification icon depicting the lowest selected device (mouse, keyboard, headset, controller or other) stays registered while battery display is enabled and at least one device is selected (or automatic choice is active). It is independent of the compact strip: the strip normally appears only when Windows establishes a safe adjacent gap. Enable **Float: Off/On** in Devices or **Allow floating battery strip** in the tray menu to permit a readable independent strip just above a full bottom taskbar (below a top taskbar). This setting is off by default; it can overlap a small part of the desktop, but never reserves space or changes Windows shell settings. Both strip placements withdraw for auto-hide, fullscreen activity or invalid geometry without removing the native icon. Windows controls the icon's position even with plenty of unused taskbar width: choose **Tray settings** in Devices or the tray menu and enable the battery icon under **Other system tray icons**, or drag it from Show hidden icons. Use **Retry strip** to recheck safe space for the separate percentage display, or **Float: On** to allow the compact strip next to (not over) the taskbar. When upgrading, quit the older tray process first and extract to the same folder if possible to preserve Windows' icon visibility preference. The app never forces a Windows icon pin. Hover for selected-device readings; click to open Devices. If both presentations are visible, you can move the notification icon to overflow while retaining the compact strip. The global preference defaults off and migrates the previous battery-icon toggle. Voltage-only Logitech devices such as the G903 expose measured millivolts, not a firmware percentage; Devices shows that live voltage separately from the approximate level. The dashboard respects a firmware full/critical status and prefers actual percentage reports when available. G HUB may use a device-specific calibration. For a single verified G903 LIGHTSPEED (original/HERO), the dashboard also tries its already-running local G HUB battery GET endpoint. If the matching active model is uniquely reported, **Use G HUB** offers Logitech’s own reported percentage as an explicit alternate source. This is an opt-in selection linked to the observed receiver, not an automatic name-based device identity merge. Auto still follows native devices; when G HUB is absent, duplicated, or its undocumented endpoint is unavailable, the native estimate remains available and a selected G HUB reading becomes unknown rather than silently substituting old data. Only loopback is contacted with two bounded read-only GETs; no G HUB profiles, writes, installation, credentials or network service are used.
- The dashboard checks only while Devices is visible or the optional widget is enabled. Battery getter requests do not pair devices, change settings or block display rollback. No Explorer injection, private system pinning or registry manipulation.

### Default global shortcuts

While the dashboard is running (including in the tray):

- **Ctrl+Alt+Shift+1–9:** preview the saved arrangement in the corresponding slot. Empty slots do not reserve a global shortcut.
- **Ctrl+Alt+Shift+P:** preview making the selected display primary.
- **Ctrl+Alt+Shift+F7 / F8:** dim or brighten supported monitors together by ten percentage points, subject to group limits.

Use the shortcut controls in the Displays section to reassign or disable bindings. Windows may refuse a shortcut already registered by another app; the dashboard reports that conflict rather than stealing it.

The dashboard has a taskbar button when open and a notification-area icon for background access. Minimize to retain its taskbar button; close to hide in the tray. Right-click the tray icon and choose **Quit** to exit completely. The **Launch at startup** item in that same menu is off by default. Enable it to register this extracted copy for the current Windows user and start quietly in the tray at sign-in. Windows Startup Apps can still disable it. If you move the EXE, turn startup off and back on from the new location. Launching while the previous instance is starting or exiting retries briefly rather than opening a second dashboard. If a verifiably different extracted copy is still running, the new executable explains how to quit the old tray instance and launch the new copy rather than silently showing the old one.

A calmer, system-aware display deck uses a readable physical setup map, consistent native typography, explicitly selected pages, and semantic light/dark/contrast-theme colors. The [dashboard design system](docs/UI_DESIGN_SYSTEM.md) defines the shared four-DIP spacing foundation, responsive grid, hierarchy, accessibility and control-state rules. Scrolling uses a clipped native content panel and moves the content as a group rather than relaying out every control on every wheel or thumb movement. The navigation and status remain visible; when a long diagnostic exceeds the fixed footer, Details presents the full text. After moving or resizing the window, the current page refreshes once the window settles; a pending hardware change or edited arrangement is not interrupted. Merely loading current display modes or monitor options does not count as a staged edit. Monitor changes stay on the hardware worker.

Support depends on monitor firmware, GPU, driver and connection. Enable DDC/CI in the monitor's own menu if available. Arrangement and supported display topology controls do not depend on DDC/CI. Slow monitor operations run off the UI thread; slider changes are coalesced to reduce hardware requests. Settings presets and layout profiles are stored locally under `%LOCALAPPDATA%\KaijusDashboard` with no cloud sync.


## If the battery icon is missing

1. Quit from the dashboard's tray menu (closing the window is not Quit). Extract and run the newest ZIP; confirm the version beside the title.
2. Open **Devices**. Choose **Show battery** if it is off. Choose **Auto pick**, or select one or more device cards. A deliberately empty selection does not show a battery icon.
3. Check the battery placement status in Devices. A registered notification icon may be in **Show hidden icons**; Windows lets the user move it to the visible notification area. A missing compact strip does not mean the notification icon failed.
4. If it still fails, share the battery status and app version (or a screenshot of the top of Devices) when reporting the issue. Avoid posting saved preference files, serial numbers, or device IDs. The dashboard does not send diagnostics automatically.

## Contributing

Before any change, read [CONTRIBUTING.md](CONTRIBUTING.md), [AGENTS.md](AGENTS.md) and the canonical [UI design system](docs/UI_DESIGN_SYSTEM.md). All contributions follow the same design tokens, native interaction and accessibility rules, hardware-safety constraints, and review gates.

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

If you use the GNU toolchain, pass `-Target x86_64-pc-windows-gnu` instead. The ZIP contains the executable, README, and all available third-party license notices. Byte-identical dependency texts are stored once with every original per-package path and SHA-256 listed in `third-party/LICENSE-INDEX.json`; Rust toolchain notices remain in their original structure. Packaging verifies the executable, mapped notice contents and index byte for byte, and rejects ambiguous archive entries. It doesn't install a service or enable startup automatically; registration requires the explicit tray toggle. Extract before launching. If another version is already running, choose **Quit** from its tray menu first so the single-instance check can open the new version.

## Windows verification checklist

The automated suite uses mock device backends and tests pure validation/storage logic. Windows CI also opens the actual dashboard window with mock device data, sends rapid scroll messages, checks fixed control geometry, clipping, keyboard focus, tab visibility and slider state, and tests offscreen map painting. It does not change real display or monitor hardware. Native hardware and multi-monitor visual performance must still be checked on the actual PC. Save work first and use a spare or non-critical session for display changes.

1. **Window:** open the dashboard, verify Windows light/dark and a Windows contrast theme, switch sections, observe selection and keyboard focus, and test increased text size and DPI. Minimize/restore from taskbar, close to notification area, reopen, then Quit. Resize at 100%, 125%, 150% DPI and on different displays. Move and resize the window, release, and verify one settled refresh without losing an edit or interrupting a display preview. Rapidly alternate mouse-wheel directions and drag the scrollbar thumb on Displays and Monitors; ensure buttons, labels, and native combo/dropdown lists stay aligned and clipped inside the scrolling panel. Confirm keyboard Tab focus reveals controls and wheel scrolling over a slider does not inadvertently change a monitor setting.
2. **Display map and arrangements:** verify the map matches Windows Settings with unequal and portrait displays; rearrange and revert, then allow the full 15-second timeout. Verify invalid placements, disconnected displays and duplicated screens cannot be staged as independent extended-desktop positions. Separately preview Extend, Duplicate from a chosen active display, Pause, PC-only and External-only when offered; confirm the resulting topology in Windows Settings and verify Keep, Revert and timeout restore the expected configuration. Confirm the last active display cannot be paused. Check that stale monitor controls are disabled through the transition and that a clone or paused output cannot be written accidentally.
3. **Profiles and primary:** save two layouts, restart, select the matching physical displays, restore and revert each and change primary with an explicit confirmation. Confirm a missing display or different resolution rejects the profile without applying a partial layout. Check global shortcut conflicts and their disable/reassign handling if available.
4. **Modes:** test a driver-reported resolution, rotation, and refresh rate one at a time. Verify the preview matches Windows Settings and that Revert and timeout restore the exact old mode and arrangement. A changed/removed display during preview must not lead to a stale write.
5. **Brightness:** drag rapidly in both directions, then return to the starting value. Observe actual monitor brightness and the settled value; test linked dim/brighten where monitors start at different levels or hit bounds. Save a preset, change values, restore; unplug a monitor and confirm it is skipped rather than changing a different display.
6. **Monitor speaker gain:** where DDC/CI advertises a speaker level, adjust it and restore its original value; verify the monitor receives the change, not a Windows playback endpoint. Audio/headset accessories remain visible in Devices when they report battery status.
7. **Input and color:** on a DDC/CI monitor, load its choices, compare with actual monitor controls, cancel an input switch and verify no change, then test a confirmed switch only when a physical input menu is accessible. Verify color changes read back and a lost connection is clearly reported.
8. **Peripheral batteries:** compare readings to Windows Bluetooth & devices and the accessory vendor’s utility where available. Check that unknown, disconnected, and stale states do not look like current percentages. Toggle the visible taskbar widget, open Devices from it, resize the desktop/taskbar and switch between supported display topologies, checking that the compact strip reanchors safely while the native notification icon remains registered, including minimize and close-to-tray; hover and click the native icon, move it from overflow into the visible notification area, hide it and restart, and verify polling stops when neither view nor widget is active. Do not assume every wireless device exposes a percentage. For a G903 LIGHTSPEED mouse, wake it, refresh Devices, compare the approximate reading against G HUB if available, and note the displayed C539 discovery status if it remains unavailable.
9. Confirm unsupported controls are disabled, no unrelated display or monitor write runs while a display preview is awaiting Keep/Revert, and the first beta still runs independently after quitting the review build.

## License

[MIT](LICENSE)
