# Peripheral battery reporting

## User experience

The Devices page is a read-only status view: accessory name, category/connection, exact Windows-reported battery percentage where available, and a clearly unavailable or outdated value otherwise. A battery gauge is not a slider. It is never an editable control. The opt-in, separate peripheral battery notification-area icon summarizes the lowest **known battery of confirmed connected devices**; the tooltip explains the level and unknown devices, and activating the icon opens Devices. The main dashboard icon's right-click menu toggles the separate icon. Windows, not this application, controls visible tray/overflow placement. The default is off and the preference is stored locally without modifying the Windows shell layout or app startup.

## Data and safety

- Read only the documented Windows device-information properties from known local, external device objects. `System.Devices.BatteryLife` is a byte-valued reported percentage. Only 0–100 inclusive are valid; missing and out-of-range values are unknown. Connection and pairing are separate; a paired accessory may not currently be connected. Keep stable device/container IDs for in-process normalization and deduplication, not friendly names. Never collect or send device IDs to a remote service.
- Windows/driver metadata is a best-effort report, not a live vendor-specific measurement. Bluetooth Classic/LE, wireless mice, keyboards, headsets, controllers and USB receiver accessories may expose different properties. If they don't expose a valid value, display unavailable. No Bluetooth pairing, connecting, uncached GATT read, HID write, proprietary USB protocol, third-party battery process or network discovery by the dashboard. Do not report a laptop system battery as a peripheral. Only report charging when documented property data confirms it.
- A separate read-only scanner handles explicit requests; it has one active scan and one latest pending request and discards stale generations. This keeps monitor/display rollback and audio work independent. Only poll when Devices is visible or the tray indicator is enabled. Disabling/hiding both cancels queued results; don't keep scanning silently. Never hold the UI thread on potentially blocking device APIs. Mark old data stale after a failed scan, and never summarize old values as live tray battery.
- The second icon has a distinct notification identifier, uses native Shell_NotifyIcon, and is removed on disable/exit. Restore it after Explorer restarts only when the opt-in preference is enabled. Don't force taskbar pinning, use system popups for low batteries, or modify global notification settings.

## Optional BatteryHub interoperability

[BatteryHub](https://github.com/krisgfx9/Wireless-Device-Battery-Monitor) is a separately maintained GPLv3 C++ application with support for many vendor-specific wireless receiver protocols. The dashboard remains MIT and does not copy, link, bundle, launch, install, or modify BatteryHub or its drivers. It interoperates only with the independently documented local JSON status export (`%LOCALAPPDATA%/WirelessBattery/status.json`, version 1), intended for read-only use by status widgets. See its [public JSON contract](https://github.com/krisgfx9/Wireless-Device-Battery-Monitor/blob/c46ba83205b33097d26b7e22fb43f7fad679c5ec/docs/yasb.md). The export is regenerated each poll and considered fresh for less than three minutes.

A fresh, valid, nonempty companion snapshot becomes the current provider for that scan. Otherwise use the Windows inventory; do not attempt to merge separate provider identities by name. The companion owns its own device selection and update cadence. It must already be running and expose the file; the dashboard never starts a command, polls a receiver a second time or modifies companion settings. Check file age, format version, current reading evidence and exact numeric range, never present asleep/last-known/disconnected values as fresh, and label source explicitly. Device keys and names remain local in memory.

## Official Windows references

- [DeviceInformation properties and DeviceContainer semantics](https://learn.microsoft.com/en-us/windows/apps/develop/devices-sensors/device-information-properties)
- [System.Devices.BatteryLife](https://learn.microsoft.com/en-us/windows/win32/properties/props-system-devices-batterylife)
- [System.Devices.ChargingState](https://learn.microsoft.com/en-us/windows/win32/properties/props-system-devices-chargingstate)
- [Windows notification area conventions](https://learn.microsoft.com/en-us/windows/win32/shell/notification-area)
- [NOTIFYICONDATAW identifiers and callbacks](https://learn.microsoft.com/en-us/windows/win32/api/shellapi/ns-shellapi-notifyicondataw)
- [BluetoothCacheMode](https://learn.microsoft.com/en-us/uwp/api/windows.devices.bluetooth.bluetoothcachemode) (cached characteristic operations can fall back to remote access, which is outside the current read-only metadata approach)

## Verification

Use mock device snapshots, a mock worker and a mock shell adapter for automated checks. Verify keyboard and native accessibility, known/unknown/disconnected/paired-only/low/stale/error/empty states, stable category/identity normalization, correct summary and bounded tooltips, four-page responsive layout, tray toggle and callback/cleanup behavior. Compare actual reported battery readings against Windows Settings and vendor software on the owner's physical PC; hardware/driver support cannot be established by a hosted mock screenshot or compilation.
