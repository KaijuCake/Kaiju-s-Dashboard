//! Opt-in notification-area battery readback, independent of device queries.
//! Windows decides placement and visibility; no taskbar/registry changes.
//! https://learn.microsoft.com/en-us/windows/win32/shell/notification-area
//! https://learn.microsoft.com/en-us/windows/win32/api/shellapi/ns-shellapi-notifyicondataw
//! https://learn.microsoft.com/en-us/windows/win32/shell/taskbar

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

const PREF_OFF: &[u8] = b"KDJBAT01\n0\n";
const PREF_ON: &[u8] = b"KDJBAT01\n1\n";
const PREF_LIMIT: u64 = 64;
static TEMP_ID: AtomicU64 = AtomicU64::new(0);

fn read_bytes(path: &Path) -> Result<Option<Vec<u8>>, String> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("Could not read battery tray preference: {e}")),
    };
    let mut bytes = Vec::new();
    file.take(PREF_LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("Could not read battery tray preference: {e}"))?;
    if bytes.len() as u64 > PREF_LIMIT {
        return Err(
            "Battery tray preference is larger than expected. Nothing was overwritten.".into(),
        );
    }
    Ok(Some(bytes))
}

#[derive(Debug)]
struct Preference {
    path: PathBuf,
    loaded: Option<Vec<u8>>,
    enabled: bool,
}

impl Preference {
    #[cfg(windows)]
    fn load_default() -> Result<Self, String> {
        let local = std::env::var_os("LOCALAPPDATA")
            .filter(|v| !v.is_empty())
            .ok_or("Windows did not provide an app-data directory for the battery tray.")?;
        let local = PathBuf::from(local);
        if !local.is_absolute() {
            return Err("Windows local app-data directory is not absolute.".into());
        }
        Self::load(local.join("KaijusDashboard").join("peripheral-tray.v1"))
    }

    fn load(path: PathBuf) -> Result<Self, String> {
        let loaded = read_bytes(&path)?;
        let enabled = match loaded.as_deref() {
            None | Some(PREF_OFF) => false,
            Some(PREF_ON) => true,
            _ => {
                return Err(
                    "Invalid or newer battery tray preference. Nothing was overwritten.".into(),
                );
            }
        };
        Ok(Self {
            path,
            loaded,
            enabled,
        })
    }

    fn set(&mut self, enabled: bool) -> Result<(), String> {
        if enabled == self.enabled {
            return Ok(());
        }
        let parent = self
            .path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .ok_or("Could not resolve battery tray preference folder.")?;
        fs::create_dir_all(parent)
            .map_err(|e| format!("Could not create battery tray preference folder: {e}"))?;
        // Match existing profile store locking. Never overwrite stale or
        // unknown settings, or wait behind another dashboard session.
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(self.path.with_extension("v1.lock"))
            .map_err(|e| format!("Could not open battery tray preference lock: {e}"))?;
        lock.try_lock()
            .map_err(|e| format!("Battery tray preference is busy: {e}"))?;
        if read_bytes(&self.path)? != self.loaded {
            return Err("Battery tray preference changed on disk. Restart the dashboard before saving. Nothing was overwritten.".into());
        }
        let data = if enabled { PREF_ON } else { PREF_OFF };
        let (mut file, temporary) = loop {
            let n = TEMP_ID.fetch_add(1, Ordering::Relaxed);
            let temporary = parent.join(format!(".battery-tray-{}-{n}.tmp", std::process::id()));
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temporary)
            {
                Ok(file) => break (file, temporary),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => {
                    return Err(format!(
                        "Could not create a temporary battery tray preference: {e}"
                    ));
                }
            }
        };
        let result = (|| {
            file.write_all(data)?;
            file.sync_all()?;
            drop(file);
            fs::rename(&temporary, &self.path)
        })();
        if let Err(e) = result {
            let _ = fs::remove_file(&temporary);
            return Err(format!(
                "Could not save battery tray preference. Previous settings were preserved: {e}"
            ));
        }
        self.loaded = Some(data.to_vec());
        self.enabled = enabled;
        Ok(())
    }
}

/// NOTIFYICONDATAW::szTip reserves one of 128 UTF-16 units for NUL.
fn tooltip(text: &str) -> String {
    let mut s = String::new();
    let mut n = 0;
    for c in text.chars() {
        let c = if c.is_control() { ' ' } else { c };
        if n + c.len_utf16() > 127 {
            break;
        }
        n += c.len_utf16();
        s.push(c);
    }
    s
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Colors {
    text: u32,
    surface: u32,
    meter: u32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Visual {
    percent: Option<u8>,
    tip: String,
    colors: Colors,
    size: u8,
}

impl Visual {
    fn new(percent: Option<u8>, tip: &str, colors: Colors, size: i32) -> Self {
        Self {
            percent: percent.filter(|v| *v <= 100),
            tip: tooltip(tip),
            colors,
            size: size.clamp(16, 64) as u8,
        }
    }
}

trait ShellOps {
    fn add(&mut self, visual: &Visual) -> Result<(), String>;
    fn modify(&mut self, visual: &Visual) -> Result<(), String>;
    fn delete(&mut self) -> Result<(), String>;
}

#[derive(Default)]
struct Lifecycle {
    published: Option<Visual>,
}

impl Lifecycle {
    fn sync(
        &mut self,
        enabled: bool,
        desired: &Visual,
        ops: &mut impl ShellOps,
    ) -> Result<(), String> {
        if !enabled {
            return self.remove(ops);
        }
        if self.published.as_ref() == Some(desired) {
            return Ok(());
        }
        if self.published.is_some() {
            if let Err(error) = ops.modify(desired) {
                // Withdraw the old numeric icon rather than knowingly leave
                // a misleading stale value. TaskbarCreated resets on restart.
                let _ = self.remove(ops);
                return Err(error);
            }
        } else {
            ops.add(desired)?;
        }
        self.published = Some(desired.clone());
        Ok(())
    }
    fn remove(&mut self, ops: &mut impl ShellOps) -> Result<(), String> {
        if self.published.is_some() {
            ops.delete()?;
            self.published = None;
        }
        Ok(())
    }
    fn taskbar_created(&mut self) {
        self.published = None;
    }
}

// 3x5 digits are an intentional optical exception to dashboard spacing:
// this is a real 16-pixel shell glyph, not a scaled application control.
const GLYPHS: [[u8; 5]; 11] = [
    [7, 5, 5, 5, 7],
    [2, 6, 2, 2, 7],
    [7, 1, 7, 4, 7],
    [7, 1, 7, 1, 7],
    [5, 5, 7, 1, 1],
    [7, 4, 7, 1, 7],
    [7, 4, 7, 5, 7],
    [7, 1, 2, 2, 2],
    [7, 5, 7, 5, 7],
    [7, 5, 7, 1, 7],
    [7, 1, 3, 0, 2],
];

fn pixel(color: u32) -> [u8; 4] {
    // COLORREF is 0x00BBGGRR; DIB is BGRA.
    [(color >> 16) as u8, (color >> 8) as u8, color as u8, 255]
}

fn raster(visual: &Visual) -> [[u8; 4]; 256] {
    let mut pixels = [[0u8; 4]; 256];
    let ink = pixel(visual.colors.text);
    let bg = pixel(visual.colors.surface);
    let meter = pixel(visual.colors.meter);
    let mut rect = |left: usize, top: usize, right: usize, bottom: usize, color| {
        for y in top..bottom {
            for x in left..right {
                pixels[y * 16 + x] = color;
            }
        }
    };
    // Two-tone outline is visible even if taskbar appearance differs from
    // app appearance. Interior digits use the shared semantic text color.
    rect(0, 2, 15, 14, bg);
    rect(13, 5, 16, 11, bg);
    rect(1, 3, 14, 13, ink);
    rect(14, 6, 15, 10, ink);
    rect(2, 4, 13, 12, bg);
    let digits: Vec<usize> = visual
        .percent
        .map(|v| {
            v.to_string()
                .bytes()
                .map(|b| usize::from(b - b'0'))
                .collect()
        })
        .unwrap_or_else(|| vec![10]);
    let digit_x = 2 + (11 - (digits.len() * 4 - 1)) / 2;
    for (i, d) in digits.into_iter().enumerate() {
        for (y, bits) in GLYPHS[d].into_iter().enumerate() {
            for x in 0..3 {
                if bits & (1 << (2 - x)) != 0 {
                    rect(
                        digit_x + i * 4 + x,
                        5 + y,
                        digit_x + i * 4 + x + 1,
                        6 + y,
                        ink,
                    );
                }
            }
        }
    }
    if let Some(percent) = visual.percent {
        let width = (usize::from(percent) * 11 + 50) / 100;
        rect(2, 11, 2 + width, 12, meter);
    }
    pixels
}

/// RT_ICON DIB payload. BGRA and DWORD-aligned mask are bottom-up; alpha
/// and the mask agree. CreateIconFromResourceEx creates an owned HICON.
/// https://learn.microsoft.com/en-us/windows/win32/menurc/using-icons
fn icon_resource(visual: &Visual) -> Vec<u8> {
    let size = usize::from(visual.size);
    let mask_stride = size.div_ceil(32) * 4;
    let mask_offset = 40 + size * size * 4;
    let mut data = vec![0u8; mask_offset + size * mask_stride];
    data[0..4].copy_from_slice(&40u32.to_le_bytes());
    data[4..8].copy_from_slice(&(size as i32).to_le_bytes());
    data[8..12].copy_from_slice(&((size * 2) as i32).to_le_bytes());
    data[12..14].copy_from_slice(&1u16.to_le_bytes());
    data[14..16].copy_from_slice(&32u16.to_le_bytes());
    let pixels = raster(visual);
    for row in 0..size {
        for x in 0..size {
            let sample = pixels[((size - 1 - row) * 16 / size) * 16 + x * 16 / size];
            let at = 40 + (row * size + x) * 4;
            data[at..at + 4].copy_from_slice(&sample);
            if sample[3] == 0 {
                data[mask_offset + row * mask_stride + x / 8] |= 1 << (7 - x % 8);
            }
        }
    }
    data
}

#[cfg(windows)]
mod native {
    use super::*;
    use crate::{peripherals::PeripheralSnapshot, theme};
    use std::{mem::size_of, ptr::null_mut};
    use windows_sys::Win32::{
        Foundation::{HWND, LPARAM},
        UI::{Shell::*, WindowsAndMessaging::*},
    };

    struct NativeShell {
        hwnd: HWND,
        callback_msg: u32,
        icon_id: u32,
        icon: HICON,
    }

    impl NativeShell {
        fn data(&self) -> NOTIFYICONDATAW {
            NOTIFYICONDATAW {
                cbSize: size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: self.hwnd,
                uID: self.icon_id,
                ..Default::default()
            }
        }

        fn publish(&mut self, visual: &Visual, add: bool) -> Result<(), String> {
            let resource = icon_resource(visual);
            let size = i32::from(visual.size);
            let icon = unsafe {
                CreateIconFromResourceEx(
                    resource.as_ptr(),
                    resource.len() as u32,
                    1,
                    0x00030000,
                    size,
                    size,
                    LR_DEFAULTCOLOR,
                )
            };
            if icon.is_null() {
                return Err("Windows could not create the battery tray icon.".into());
            }
            let mut data = self.data();
            data.uFlags = NIF_ICON | NIF_TIP | NIF_SHOWTIP;
            data.hIcon = icon;
            if add {
                data.uFlags |= NIF_MESSAGE;
                data.uCallbackMessage = self.callback_msg;
            }
            for (dest, value) in data.szTip.iter_mut().zip(visual.tip.encode_utf16()) {
                *dest = value;
            }
            let ok =
                unsafe { Shell_NotifyIconW(if add { NIM_ADD } else { NIM_MODIFY }, &data) != 0 };
            if !ok {
                unsafe { DestroyIcon(icon) };
                return Err("Windows could not update the optional battery tray icon.".into());
            }
            if add {
                data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
                if unsafe { Shell_NotifyIconW(NIM_SETVERSION, &data) } == 0 {
                    unsafe {
                        Shell_NotifyIconW(NIM_DELETE, &data);
                        DestroyIcon(icon);
                    }
                    return Err("Windows could not enable the battery tray callback.".into());
                }
            }
            self.release_icon();
            self.icon = icon;
            Ok(())
        }

        fn release_icon(&mut self) {
            if !self.icon.is_null() {
                unsafe { DestroyIcon(self.icon) };
                self.icon = null_mut();
            }
        }
    }

    impl ShellOps for NativeShell {
        fn add(&mut self, visual: &Visual) -> Result<(), String> {
            self.publish(visual, true)
        }
        fn modify(&mut self, visual: &Visual) -> Result<(), String> {
            self.publish(visual, false)
        }
        fn delete(&mut self) -> Result<(), String> {
            if unsafe { Shell_NotifyIconW(NIM_DELETE, &self.data()) } == 0 {
                return Err(
                    "Windows could not remove the battery tray icon. It will be retried.".into(),
                );
            }
            self.release_icon();
            Ok(())
        }
    }

    impl Drop for NativeShell {
        fn drop(&mut self) {
            self.release_icon();
        }
    }

    pub struct PeripheralTray {
        preference: Result<Preference, String>,
        lifecycle: Lifecycle,
        shell: NativeShell,
        percent: Option<u8>,
        tip: String,
    }

    impl PeripheralTray {
        /// Load preference without adding an icon. First update publishes;
        /// mocked UI can omit constructing this entirely.
        pub fn new(hwnd: HWND, callback_message: u32, icon_id: u32) -> Self {
            assert!((1..=u16::MAX as u32).contains(&icon_id));
            Self {
                preference: Preference::load_default(),
                lifecycle: Lifecycle::default(),
                shell: NativeShell {
                    hwnd,
                    callback_msg: callback_message,
                    icon_id,
                    icon: null_mut(),
                },
                percent: None,
                tip: "Peripheral batteries: not scanned".into(),
            }
        }

        pub fn enabled(&self) -> bool {
            self.preference.as_ref().is_ok_and(|p| p.enabled)
        }
        pub fn preference_error(&self) -> Option<&str> {
            self.preference.as_ref().err().map(String::as_str)
        }
        pub fn set_enabled(&mut self, enabled: bool) -> Result<(), String> {
            self.preference
                .as_mut()
                .map_err(|e| e.clone())?
                .set(enabled)?;
            self.sync()
        }

        pub fn update(&mut self, snapshot: &PeripheralSnapshot) -> Result<(), String> {
            self.percent = snapshot
                .lowest_connected()
                .and_then(|device| device.battery)
                .filter(|p| *p <= 100);
            self.tip = tooltip(&snapshot.tooltip());
            self.sync()
        }

        /// Invalidate an expired cached read before Explorer is recreated.
        /// Deliberately no shell operation; re-add publishes the unknown state.
        pub fn invalidate_reading(&mut self) {
            self.percent = None;
            self.tip = "Peripheral batteries: refresh needed".into();
        }

        pub fn taskbar_created(&mut self) -> Result<(), String> {
            self.lifecycle.taskbar_created();
            self.shell.release_icon();
            self.sync()
        }

        pub fn refresh_theme(&mut self) -> Result<(), String> {
            self.sync()
        }

        fn sync(&mut self) -> Result<(), String> {
            let p = theme::current();
            let meter = if self.percent.is_some_and(|v| v <= 20) {
                p.danger
            } else {
                p.accent
            };
            let size = unsafe { GetSystemMetrics(SM_CXSMICON) };
            let visual = Visual::new(
                self.percent,
                &self.tip,
                Colors {
                    text: p.text,
                    surface: p.surface,
                    meter,
                },
                size,
            );
            let enabled = self.enabled();
            self.lifecycle.sync(enabled, &visual, &mut self.shell)
        }

        /// VERSION_4 event in LOWORD, icon ID in HIWORD of lParam.
        pub fn activated(&self, lparam: LPARAM) -> bool {
            let event = lparam as u32 & 0xffff;
            let id = (lparam as u32 >> 16) & 0xffff;
            self.enabled()
                && self.lifecycle.published.is_some()
                && id == self.shell.icon_id
                && (event == NIN_SELECT || event == (NIN_SELECT | NINF_KEY))
        }

        /// Delete on real window destruction; preference remains saved.
        pub fn remove(&mut self) -> Result<(), String> {
            self.lifecycle.remove(&mut self.shell)
        }
    }

    impl Drop for PeripheralTray {
        fn drop(&mut self) {
            let _ = self.remove();
        }
    }
}

#[cfg(windows)]
pub use native::PeripheralTray;

/// Test-only native glyph handle. Caller owns it and must DestroyIcon.
#[cfg(all(test, windows))]
pub(crate) fn preview_icon(
    percent: Option<u8>,
    size: i32,
) -> windows_sys::Win32::UI::WindowsAndMessaging::HICON {
    use windows_sys::Win32::UI::WindowsAndMessaging::{CreateIconFromResourceEx, LR_DEFAULTCOLOR};
    let p = crate::theme::current();
    let meter = if percent.is_some_and(|v| v <= 20) {
        p.danger
    } else {
        p.accent
    };
    let visual = Visual::new(
        percent,
        "",
        Colors {
            text: p.text,
            surface: p.surface,
            meter,
        },
        size,
    );
    let resource = icon_resource(&visual);
    let actual = i32::from(visual.size);
    unsafe {
        CreateIconFromResourceEx(
            resource.as_ptr(),
            resource.len() as u32,
            1,
            0x00030000,
            actual,
            actual,
            LR_DEFAULTCOLOR,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            let n = TEMP_ID.fetch_add(1, Ordering::Relaxed);
            let path =
                std::env::temp_dir().join(format!("kaiju-tray-test-{}-{n}", std::process::id()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
        fn pref(&self) -> PathBuf {
            self.0.join("peripheral-tray.v1")
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn preference_defaults_off_and_roundtrips_without_touching_other_files() {
        let temp = Temp::new();
        let path = temp.pref();
        let other = temp.0.join("layout-profiles.v1");
        fs::write(&other, b"keep me").unwrap();
        let mut pref = Preference::load(path.clone()).unwrap();
        assert!(!pref.enabled);
        assert!(!path.exists());
        pref.set(true).unwrap();
        assert!(Preference::load(path.clone()).unwrap().enabled);
        pref.set(false).unwrap();
        assert!(!Preference::load(path).unwrap().enabled);
        assert_eq!(fs::read(other).unwrap(), b"keep me");
    }

    #[test]
    fn stale_session_and_corrupt_preferences_are_never_overwritten() {
        let temp = Temp::new();
        let path = temp.pref();
        let mut a = Preference::load(path.clone()).unwrap();
        let mut b = Preference::load(path.clone()).unwrap();
        a.set(true).unwrap();
        assert!(b.set(true).is_err());
        assert!(!b.enabled);
        assert_eq!(fs::read(&path).unwrap(), PREF_ON);
        fs::write(&path, b"unknown version").unwrap();
        assert!(a.set(false).is_err());
        assert!(a.enabled);
        assert!(Preference::load(path.clone()).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"unknown version");
        fs::write(&path, [0u8; 65]).unwrap();
        assert!(Preference::load(path).is_err());
    }

    #[test]
    fn concurrent_writer_does_not_block_or_mutate_preference() {
        let temp = Temp::new();
        let path = temp.pref();
        let mut pref = Preference::load(path.clone()).unwrap();
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path.with_extension("v1.lock"))
            .unwrap();
        lock.try_lock().unwrap();
        assert!(pref.set(true).is_err());
        assert!(!pref.enabled);
        assert!(!path.exists());
        drop(lock);
        pref.set(true).unwrap();
    }

    fn visual(p: Option<u8>, tip: &str, size: i32) -> Visual {
        Visual::new(
            p,
            tip,
            Colors {
                text: 0,
                surface: 0xffffff,
                meter: 0x7788aa,
            },
            size,
        )
    }

    #[test]
    fn tooltip_is_utf16_bounded_nul_free_and_does_not_split_surrogates() {
        let tip = tooltip(&format!("{}\0🐱tail", "x".repeat(125)));
        assert_eq!(tip.encode_utf16().count(), 126);
        assert!(!tip.contains('\0'));
        assert!(std::char::decode_utf16(tip.encode_utf16()).all(|c| c.is_ok()));
        assert_eq!(tooltip(&"🐱".repeat(100)).encode_utf16().count(), 126);
    }

    #[test]
    fn numeric_unknown_and_full_are_distinct_and_masked_without_alpha_gaps() {
        let zero = raster(&visual(Some(0), "", 16));
        let unknown = raster(&visual(None, "", 16));
        let full = raster(&visual(Some(100), "", 16));
        assert_ne!(zero, unknown);
        assert_ne!(zero, full);
        assert_ne!(full, unknown);
        assert_eq!(raster(&visual(Some(101), "", 16)), unknown);
        for size in [16usize, 20, 24, 32, 48, 64] {
            let bytes = icon_resource(&visual(Some(37), "", size as i32));
            let mask_stride = size.div_ceil(32) * 4;
            let mask_start = 40 + size * size * 4;
            assert_eq!(bytes.len(), mask_start + size * mask_stride);
            assert_eq!(
                u32::from_le_bytes(bytes[8..12].try_into().unwrap()),
                (size * 2) as u32
            );
            for row in 0..size {
                for x in 0..size {
                    let alpha = bytes[40 + (row * size + x) * 4 + 3];
                    let transparent =
                        bytes[mask_start + row * mask_stride + x / 8] & (1 << (7 - x % 8)) != 0;
                    assert_eq!(transparent, alpha == 0);
                }
            }
        }
    }

    // Validate that Windows accepts the generated DIB as an actual icon.
    // Never add it to the notification area in tests.
    #[cfg(windows)]
    #[test]
    fn native_icon_resource_creates_a_real_handle_without_shell_writes() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CreateIconFromResourceEx, DestroyIcon, LR_DEFAULTCOLOR,
        };
        for size in [16, 20, 24, 32, 64] {
            for percent in [None, Some(0), Some(19), Some(100)] {
                let bytes = icon_resource(&visual(percent, "", size));
                let icon = unsafe {
                    CreateIconFromResourceEx(
                        bytes.as_ptr(),
                        bytes.len() as u32,
                        1,
                        0x00030000,
                        size,
                        size,
                        LR_DEFAULTCOLOR,
                    )
                };
                assert!(
                    !icon.is_null(),
                    "Windows rejected {size}px icon for {percent:?}"
                );
                assert_ne!(unsafe { DestroyIcon(icon) }, 0);
            }
        }
    }

    #[derive(Default)]
    struct Mock {
        calls: Vec<&'static str>,
        modify_fails: bool,
        delete_fails: bool,
    }
    impl ShellOps for Mock {
        fn add(&mut self, _: &Visual) -> Result<(), String> {
            self.calls.push("add");
            Ok(())
        }
        fn modify(&mut self, _: &Visual) -> Result<(), String> {
            self.calls.push("modify");
            if self.modify_fails {
                Err("mock modify failed".into())
            } else {
                Ok(())
            }
        }
        fn delete(&mut self) -> Result<(), String> {
            self.calls.push("delete");
            if self.delete_fails {
                Err("mock delete failed".into())
            } else {
                Ok(())
            }
        }
    }

    #[test]
    fn lifecycle_only_updates_changes_and_readds_after_explorer_restart() {
        let mut state = Lifecycle::default();
        let mut ops = Mock::default();
        let a = visual(Some(42), "Lowest: 42%", 16);
        let unknown = visual(None, "Battery unavailable", 16);
        state.sync(false, &a, &mut ops).unwrap();
        state.sync(true, &a, &mut ops).unwrap();
        state.sync(true, &a, &mut ops).unwrap();
        state.sync(true, &unknown, &mut ops).unwrap();
        assert_eq!(ops.calls, ["add", "modify"]);
        state.taskbar_created();
        state.sync(true, &unknown, &mut ops).unwrap();
        state.sync(false, &unknown, &mut ops).unwrap();
        state.sync(false, &unknown, &mut ops).unwrap();
        assert_eq!(ops.calls, ["add", "modify", "add", "delete"]);
    }

    #[test]
    fn failed_shell_update_withdraws_stale_numeric_icon_and_retries() {
        let mut state = Lifecycle::default();
        let mut ops = Mock::default();
        let a = visual(Some(8), "Lowest: 8%", 16);
        let unknown = visual(None, "Battery unavailable", 16);
        state.sync(true, &a, &mut ops).unwrap();
        ops.modify_fails = true;
        assert!(state.sync(true, &unknown, &mut ops).is_err());
        assert!(state.published.is_none());
        state.sync(true, &unknown, &mut ops).unwrap();
        assert_eq!(ops.calls, ["add", "modify", "delete", "add"]);
        ops.delete_fails = true;
        assert!(state.sync(false, &unknown, &mut ops).is_err());
        assert!(state.published.is_some());
        ops.delete_fails = false;
        state.sync(false, &unknown, &mut ops).unwrap();
        assert!(state.published.is_none());
    }
}
