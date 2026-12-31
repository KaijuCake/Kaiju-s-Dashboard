use std::ptr::null_mut;

use windows_sys::Win32::Foundation::HINSTANCE;
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use windows_sys::core::PCWSTR;

const ICON_BYTES: &[u8] = include_bytes!("../assets/dashboard.ico");

// Resource loaded from the executable when a resource compiler is available.
// The same ICO is embedded as a fallback for portable/custom build setups.
pub struct AppIcon {
    handle: HICON,
    owned: bool,
}

impl AppIcon {
    pub fn new(instance: HINSTANCE, small: bool) -> Self {
        let (x, y) = if small {
            (SM_CXSMICON, SM_CYSMICON)
        } else {
            (SM_CXICON, SM_CYICON)
        };
        let width = unsafe { GetSystemMetrics(x) }.max(16);
        let height = unsafe { GetSystemMetrics(y) }.max(16);
        let resource = unsafe {
            LoadImageW(
                instance,
                1usize as PCWSTR,
                IMAGE_ICON,
                width,
                height,
                LR_DEFAULTCOLOR,
            ) as HICON
        };
        if !resource.is_null() {
            return Self {
                handle: resource,
                owned: true,
            };
        }
        if let Some(bits) = frame(width, height) {
            let handle = unsafe {
                CreateIconFromResourceEx(
                    bits.as_ptr(),
                    bits.len() as u32,
                    1,
                    0x00030000,
                    width,
                    height,
                    LR_DEFAULTCOLOR,
                )
            };
            if !handle.is_null() {
                return Self {
                    handle,
                    owned: true,
                };
            }
        }
        Self {
            handle: unsafe { LoadIconW(null_mut(), IDI_APPLICATION) },
            owned: false,
        }
    }

    pub fn handle(&self) -> HICON {
        self.handle
    }
}

impl Drop for AppIcon {
    fn drop(&mut self) {
        if self.owned && !self.handle.is_null() {
            unsafe {
                DestroyIcon(self.handle);
            }
        }
    }
}

fn frame(width: i32, height: i32) -> Option<&'static [u8]> {
    let count = u16::from_le_bytes(ICON_BYTES.get(4..6)?.try_into().ok()?) as usize;
    let mut closest = i32::MAX;
    let mut selected = None;
    for index in 0..count {
        let entry = ICON_BYTES.get(6 + 16 * index..6 + 16 * (index + 1))?;
        let dimension = |value: u8| if value == 0 { 256 } else { value as i32 };
        let distance = (dimension(entry[0]) - width).abs() + (dimension(entry[1]) - height).abs();
        if distance < closest {
            let size = u32::from_le_bytes(entry[8..12].try_into().ok()?) as usize;
            let offset = u32::from_le_bytes(entry[12..16].try_into().ok()?) as usize;
            selected = ICON_BYTES.get(offset..offset.checked_add(size)?);
            closest = distance;
        }
    }
    selected
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn icon_has_small_and_large_frames() {
        for size in [16, 20, 24, 32, 40, 48, 64, 128, 256] {
            assert!(frame(size, size).is_some_and(|bits| bits.starts_with(b"\x89PNG")));
        }
    }
}
