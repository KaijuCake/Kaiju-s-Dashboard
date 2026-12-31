//! Windows system playback controls (MMDevice / Core Audio), deliberately
//! separate from monitor firmware's DDC/CI speaker-gain controls.

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioEndpoint {
    /// Opaque Windows endpoint ID. Never infer or select by friendly name.
    pub id: String,
    pub name: String,
    pub volume: u8,
    pub muted: bool,
    /// Default multimedia playback endpoint, not the communications endpoint.
    pub is_default: bool,
}

fn checked_scalar(percent: u8) -> Result<f32, String> {
    if percent > 100 {
        return Err("Choose a Windows volume from 0 to 100.".into());
    }
    Ok(f32::from(percent) / 100.0)
}

fn percent_from_scalar(scalar: f32) -> Result<u8, String> {
    if !scalar.is_finite() || !(0.0..=1.0).contains(&scalar) {
        return Err("Windows returned an invalid playback volume.".into());
    }
    Ok((scalar * 100.0).round() as u8)
}

fn encode_endpoint_id(id: &str) -> Result<Vec<u16>, String> {
    // A null in a Rust string would silently truncate a native PCWSTR lookup.
    // Reject it rather than risk changing a different endpoint.
    if id.is_empty() || id.contains('\0') {
        return Err("Invalid Windows playback device ID.".into());
    }
    Ok(id.encode_utf16().chain([0]).collect())
}

fn sort_endpoints(endpoints: &mut [AudioEndpoint]) {
    endpoints.sort_by(|a, b| {
        b.is_default
            .cmp(&a.is_default)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.id.cmp(&b.id))
    });
}

#[cfg(windows)]
pub use platform::AudioController;

#[cfg(windows)]
mod platform {
    use std::{marker::PhantomData, ptr, rc::Rc};

    use windows::{
        Win32::{
            Devices::FunctionDiscovery::PKEY_Device_FriendlyName,
            Media::Audio::{
                DEVICE_STATE_ACTIVE, Endpoints::IAudioEndpointVolume, IMMDevice,
                IMMDeviceEnumerator, IMMEndpoint, MMDeviceEnumerator, eMultimedia, eRender,
            },
            System::Com::{
                CLSCTX_ALL, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance,
                CoInitializeEx, CoTaskMemFree, CoUninitialize, STGM_READ,
                StructuredStorage::{PROPVARIANT, PropVariantClear, PropVariantToStringAlloc},
            },
        },
        core::{Interface, PCWSTR, PWSTR},
    };

    use super::*;

    /// Own on the worker thread that constructs it, not on the UI message loop.
    /// COM interfaces must be dropped before the worker's COM apartment.
    pub struct AudioController {
        enumerator: IMMDeviceEnumerator,
        _apartment: ComApartment,
    }

    struct ComApartment(PhantomData<Rc<()>>);

    impl Drop for ComApartment {
        fn drop(&mut self) {
            // Both S_OK and S_FALSE from CoInitializeEx require balancing.
            unsafe { CoUninitialize() };
        }
    }

    struct TaskMemString(PWSTR);

    impl TaskMemString {
        fn to_string(&self) -> Result<String, String> {
            if self.0.0.is_null() {
                return Err("Windows returned an empty playback device string.".into());
            }
            unsafe { self.0.to_string() }.map_err(|_| "Invalid Windows device text.".into())
        }
    }

    impl Drop for TaskMemString {
        fn drop(&mut self) {
            if !self.0.0.is_null() {
                unsafe { CoTaskMemFree(Some(self.0.0.cast())) };
            }
        }
    }

    struct PropertyValue(PROPVARIANT);

    impl Drop for PropertyValue {
        fn drop(&mut self) {
            // IPropertyStore::GetValue transfers an initialized PROPVARIANT;
            // windows bindings do not own/free its allocations automatically.
            let _ = unsafe { PropVariantClear(&mut self.0) };
        }
    }

    impl AudioController {
        pub fn new() -> Result<Self, String> {
            unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok() }
                .map_err(|e| context("initialize Windows audio", e))?;
            let apartment = ComApartment(PhantomData);
            let enumerator =
                unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_INPROC_SERVER) }
                    .map_err(|e| context("open Windows playback devices", e))?;
            Ok(Self {
                enumerator,
                _apartment: apartment,
            })
        }

        pub fn enumerate(&self) -> Result<Vec<AudioEndpoint>, String> {
            // Only active rendering endpoints: no disconnected/disabled outputs,
            // microphones, or assumptions about the physical monitor mapping.
            let devices = unsafe {
                self.enumerator
                    .EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)
            }
            .map_err(|e| context("list Windows playback devices", e))?;
            let default_id = unsafe {
                self.enumerator
                    .GetDefaultAudioEndpoint(eRender, eMultimedia)
            }
            .ok()
            .and_then(|device| device_id(&device).ok());
            let count = unsafe { devices.GetCount() }
                .map_err(|e| context("read Windows playback device count", e))?;
            let mut endpoints = Vec::new();
            let mut first_error = None;
            for index in 0..count {
                let endpoint = unsafe { devices.Item(index) }
                    .map_err(|e| context("open playback device", e))
                    .and_then(|device| read_endpoint(&device, default_id.as_deref()));
                match endpoint {
                    Ok(endpoint) => endpoints.push(endpoint),
                    Err(e) => {
                        // A USB/Bluetooth output may disappear while enumerating.
                        // Do not hide the remaining working endpoints because of it.
                        if first_error.is_none() {
                            first_error = Some(e);
                        }
                    }
                }
            }
            if endpoints.is_empty() {
                if let Some(error) = first_error {
                    return Err(error);
                }
            }
            sort_endpoints(&mut endpoints);
            Ok(endpoints)
        }

        /// Exact readback for one endpoint without rescanning every device.
        pub fn read_state(&self, id: &str) -> Result<(u8, bool), String> {
            let volume = self.active_volume(id)?;
            read_volume(&volume)
        }

        pub fn set_volume(&self, id: &str, volume: u8) -> Result<(), String> {
            let scalar = checked_scalar(volume)?;
            let endpoint = self.active_volume(id)?;
            // System scalar is audio-tapered; do not convert through dB or alter
            // mute status implicitly when moving the slider.
            unsafe { endpoint.SetMasterVolumeLevelScalar(scalar, ptr::null()) }
                .map_err(|e| context("set Windows playback volume", e))
        }

        pub fn set_mute(&self, id: &str, muted: bool) -> Result<(), String> {
            let endpoint = self.active_volume(id)?;
            unsafe { endpoint.SetMute(muted, ptr::null()) }
                .map_err(|e| context("set Windows playback mute", e))
        }

        fn active_volume(&self, id: &str) -> Result<IAudioEndpointVolume, String> {
            let wide = encode_endpoint_id(id)?;
            let device =
                unsafe { self.enumerator.GetDevice(PCWSTR(wide.as_ptr())) }.map_err(|e| {
                    context(
                        "find the selected playback device (refresh if unplugged)",
                        e,
                    )
                })?;
            if device_id(&device)? != id {
                return Err(
                    "The selected Windows playback device changed. Refresh and try again.".into(),
                );
            }
            require_active_playback(&device)?;
            endpoint_volume(&device)
        }
    }

    fn require_active_playback(device: &IMMDevice) -> Result<(), String> {
        let state =
            unsafe { device.GetState() }.map_err(|e| context("check playback device state", e))?;
        if state != DEVICE_STATE_ACTIVE {
            return Err("The selected Windows playback device is no longer active.".into());
        }
        let endpoint: IMMEndpoint = device
            .cast()
            .map_err(|e| context("check playback device direction", e))?;
        if unsafe { endpoint.GetDataFlow() }
            .map_err(|e| context("check playback device direction", e))?
            != eRender
        {
            return Err("This control is only for Windows playback devices.".into());
        }
        Ok(())
    }

    fn endpoint_volume(device: &IMMDevice) -> Result<IAudioEndpointVolume, String> {
        unsafe { device.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None) }
            .map_err(|e| context("open Windows playback volume control", e))
    }

    fn device_id(device: &IMMDevice) -> Result<String, String> {
        let raw = unsafe { device.GetId() }.map_err(|e| context("read playback device ID", e))?;
        let id = TaskMemString(raw).to_string()?;
        encode_endpoint_id(&id)?;
        Ok(id)
    }

    fn friendly_name(device: &IMMDevice) -> Result<String, String> {
        let store = unsafe { device.OpenPropertyStore(STGM_READ) }
            .map_err(|e| context("read playback device properties", e))?;
        let prop = PropertyValue(
            unsafe { store.GetValue(&PKEY_Device_FriendlyName) }
                .map_err(|e| context("read playback device friendly name", e))?,
        );
        let raw = unsafe { PropVariantToStringAlloc(&prop.0) }
            .map_err(|e| context("read playback device friendly name", e))?;
        let name = TaskMemString(raw).to_string()?;
        if name.trim().is_empty() {
            return Err("Windows supplied no playback device name.".into());
        }
        Ok(name)
    }

    fn read_volume(endpoint: &IAudioEndpointVolume) -> Result<(u8, bool), String> {
        let volume = unsafe { endpoint.GetMasterVolumeLevelScalar() }
            .map_err(|e| context("read Windows playback volume", e))?;
        let muted = unsafe { endpoint.GetMute() }
            .map_err(|e| context("read Windows playback mute", e))?
            .as_bool();
        Ok((percent_from_scalar(volume)?, muted))
    }

    fn read_endpoint(
        device: &IMMDevice,
        default_id: Option<&str>,
    ) -> Result<AudioEndpoint, String> {
        require_active_playback(device)?;
        let id = device_id(device)?;
        let name = friendly_name(device).unwrap_or_else(|_| "Unnamed playback device".into());
        let endpoint = endpoint_volume(device)?;
        let (volume, muted) = read_volume(&endpoint)?;
        let is_default = default_id == Some(id.as_str());
        Ok(AudioEndpoint {
            id,
            name,
            volume,
            muted,
            is_default,
        })
    }

    fn context(action: &str, error: windows::core::Error) -> String {
        format!("Could not {action}: {error}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scalar_roundtrips_all_slider_positions() {
        for percent in 0..=100 {
            let scalar = checked_scalar(percent).unwrap();
            assert!((0.0..=1.0).contains(&scalar));
            assert_eq!(percent_from_scalar(scalar).unwrap(), percent);
        }
        assert!(checked_scalar(101).is_err());
        assert!(checked_scalar(255).is_err());
        assert_eq!(percent_from_scalar(0.504).unwrap(), 50);
        assert_eq!(percent_from_scalar(0.506).unwrap(), 51);
        for scalar in [-0.1, 1.1, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert!(percent_from_scalar(scalar).is_err());
        }
    }

    #[test]
    fn malformed_ids_cannot_be_truncated_into_a_different_endpoint() {
        assert!(encode_endpoint_id("").is_err());
        assert!(encode_endpoint_id("opaque-id\0other-endpoint").is_err());
        let id = "{0.0.0.00000000}.{Opaque Device🎧}";
        let wide = encode_endpoint_id(id).unwrap();
        assert_eq!(wide.last(), Some(&0));
        assert_eq!(String::from_utf16(&wide[..wide.len() - 1]).unwrap(), id);
    }

    #[test]
    fn default_endpoint_first_and_duplicates_keep_distinct_ids() {
        let make = |id: &str, name: &str, is_default| AudioEndpoint {
            id: id.into(),
            name: name.into(),
            volume: 50,
            muted: false,
            is_default,
        };
        let mut endpoints = [
            make("z", "Speakers", false),
            make("b", "headphones", false),
            make("a", "headphones", false),
            make("d", "USB output", true),
        ];
        sort_endpoints(&mut endpoints);
        assert_eq!(
            endpoints.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
            ["d", "a", "b", "z"],
        );
        assert_eq!(endpoints[1].name, endpoints[2].name);
        assert_ne!(endpoints[1].id, endpoints[2].id);
    }
}
