//! Discrete MCCS hardware controls. Capabilities are hints, never an excuse to
//! probe arbitrary VCP writes. Every changed value must be explicitly advertised
//! by the target and the current setting must be readable.
pub(crate) const MAX_CAPABILITIES: usize = 64 * 1024;

// A DDC/CI Get VCP Feature reply carries a two-byte current and maximum
// value (VESA DDC/CI 1.1 §4.3); the Windows DWORD output must still fit that
// range. Keep integer scaling and readback validation shared and testable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ContinuousValue {
    current: u16,
    maximum: u16,
}

impl ContinuousValue {
    pub(crate) fn new(current: u32, maximum: u32) -> Option<Self> {
        let current = u16::try_from(current).ok()?;
        let maximum = u16::try_from(maximum).ok()?;
        (maximum > 0 && current <= maximum).then_some(Self { current, maximum })
    }

    pub(crate) fn current(self) -> u32 {
        u32::from(self.current)
    }

    pub(crate) fn percent(self) -> u8 {
        let maximum = u64::from(self.maximum);
        ((u64::from(self.current) * 100 + maximum / 2) / maximum) as u8
    }

    pub(crate) fn raw_from_percent(self, percent: u8) -> u32 {
        debug_assert!(percent <= 100);
        ((u64::from(self.maximum) * u64::from(percent) + 50) / 100) as u32
    }

    pub(crate) fn same_range(self, before: Self) -> Result<(), String> {
        if self.maximum != before.maximum {
            return Err("The monitor's control range changed while confirming the value. Refresh before adjusting it again.".into());
        }
        Ok(())
    }

    pub(crate) fn confirmed_percent(self, before: Self, requested: u32) -> Result<u8, String> {
        self.same_range(before)?;
        if before.current() != requested && self.current == before.current {
            return Err("The monitor acknowledged the request but left the control unchanged. Check whether its current mode locks this setting.".into());
        }
        Ok(self.percent())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Control {
    InputSource,
    ColorPreset,
}

impl Control {
    pub(crate) const fn code(self) -> u8 {
        match self {
            Self::InputSource => 0x60,
            Self::ColorPreset => 0x14,
        }
    }

    /// Standard MCCS names only; vendor-specific and unknown codes are read-only.
    /// Different firmware can interpret the same code differently.
    pub fn label(self, value: u8) -> Option<&'static str> {
        Some(match self {
            Self::InputSource => match value {
                0x01 => "VGA 1",
                0x02 => "VGA 2",
                0x03 => "DVI 1",
                0x04 => "DVI 2",
                0x05 => "Composite 1",
                0x06 => "Composite 2",
                0x07 => "S-Video 1",
                0x08 => "S-Video 2",
                0x09 => "Tuner 1",
                0x0a => "Tuner 2",
                0x0b => "Tuner 3",
                0x0c => "Component 1",
                0x0d => "Component 2",
                0x0e => "Component 3",
                0x0f => "DisplayPort 1",
                0x10 => "DisplayPort 2",
                0x11 => "HDMI 1",
                0x12 => "HDMI 2",
                _ => return None,
            },
            Self::ColorPreset => match value {
                0x01 => "sRGB",
                0x02 => "Native",
                0x03 => "4000 K",
                0x04 => "5000 K",
                0x05 => "6500 K",
                0x06 => "7500 K",
                0x07 => "8200 K",
                0x08 => "9300 K",
                0x09 => "10000 K",
                0x0a => "11500 K",
                0x0b => "User 1",
                0x0c => "User 2",
                0x0d => "User 3",
                _ => return None,
            },
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Choice {
    pub value: u8,
    pub label: String,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Selection {
    pub current: Option<u8>,
    pub choices: Vec<Choice>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Controls {
    pub input: Selection,
    pub color: Selection,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Change {
    /// None for a successful input request: the source may disappear, so we do
    /// not claim the new input was verified or automatically poll it.
    pub current: Option<u8>,
    pub message: String,
}

pub(crate) trait Device {
    // Production checks the route identity; mock devices can explicitly
    // invalidate it when testing a slow or interrupted read.
    fn validate(&self) -> Result<(), String> {
        Ok(())
    }
    fn capabilities(&self) -> Result<String, String>;
    fn read(&self, control: Control) -> Option<u8>;
    fn write(&self, control: Control, value: u8) -> Result<(), String>;
    fn settle(&self) {}
}

pub(crate) fn inspect(device: &impl Device) -> Result<Controls, String> {
    // The capability table can take seconds; collect live values after it
    // finishes and then verify the route again before publishing choices.
    let capabilities = device.capabilities().ok();
    let capabilities = capabilities.as_deref().and_then(parse_capabilities);
    let input = device.read(Control::InputSource);
    let color = device.read(Control::ColorPreset);
    device.validate()?;
    Ok(Controls {
        input: selection(Control::InputSource, input, capabilities.as_ref()),
        color: selection(Control::ColorPreset, color, capabilities.as_ref()),
    })
}

pub(crate) fn change(device: &impl Device, control: Control, value: u8) -> Result<Change, String> {
    let capabilities = device.capabilities()?;
    let capabilities = parse_capabilities(&capabilities)
        .ok_or("This monitor did not provide a valid capability table.")?;
    let selected = selection(control, device.read(control), Some(&capabilities));
    // Validate even a no-op: a detached monitor's cached value must not
    // produce a successful "Already selected" response.
    device.validate()?;
    if !selected.choices.iter().any(|choice| choice.value == value) {
        return Err("This monitor does not advertise that choice or its current value could not be verified. No change was made.".into());
    }
    if selected.current == Some(value) {
        return Ok(Change {
            current: Some(value),
            message: "Already selected.".into(),
        });
    }
    device.write(control, value).map_err(|error| {
        if control == Control::InputSource {
            format!("{error} If the screen changed inputs, use the monitor's physical buttons to restore the PC input.")
        } else {
            error
        }
    })?;
    if control == Control::InputSource {
        // A successful DDC transmission is not proof that the new source is
        // displaying a signal. Reading after it can fail or hang.
        return Ok(Change {
            current: None,
            message: "Input switch requested. Confirm the new input on the monitor. If control or the picture is lost, use its physical input selector to switch back.".into(),
        });
    }

    if device.read(control) != Some(value) {
        device.settle();
        if device.read(control) != Some(value) {
            return Err("The monitor accepted the color request but did not confirm the value. Reopen its controls to check the actual setting.".into());
        }
    }
    Ok(Change {
        current: Some(value),
        message: "Color preset confirmed.".into(),
    })
}

fn selection(
    control: Control,
    current: Option<u8>,
    capabilities: Option<&Capabilities>,
) -> Selection {
    let mut choices = Vec::new();
    if let (Some(value), Some(values)) = (
        current,
        capabilities.and_then(|caps| match control {
            Control::InputSource => caps.input.as_ref(),
            Control::ColorPreset => caps.color.as_ref(),
        }),
    ) {
        // A current code outside the advertised set suggests inaccurate
        // firmware or a malformed reply. Do not offer speculative writes.
        if values.contains(&value) {
            for &value in values {
                if let Some(label) = control.label(value) {
                    choices.push(Choice {
                        value,
                        label: format!("{label} (0x{value:02X})"),
                    });
                }
            }
        }
    }
    Selection { current, choices }
}

/// A bound on memory and nesting also makes hostile/malformed firmware replies
/// cheap to reject. Find the VCP group only at the outer level, never within
/// e.g. the model name, and never infer choices from bare feature codes.
#[derive(Debug, Default, Eq, PartialEq)]
struct Capabilities {
    input: Option<Vec<u8>>,
    color: Option<Vec<u8>>,
}

fn parse_capabilities(input: &str) -> Option<Capabilities> {
    if input.len() > MAX_CAPABILITIES
        || input
            .bytes()
            .any(|b| !b.is_ascii_graphic() && b != b' ' && !matches!(b, b'\r' | b'\n' | b'\t'))
    {
        return None;
    }
    let input = input.trim();
    let input = if input.starts_with('(') {
        let (body, next) = group(input.as_bytes(), 0)?;
        if !input.as_bytes()[next..].iter().all(u8::is_ascii_whitespace) {
            return None;
        }
        body
    } else {
        input.as_bytes()
    };
    let mut outer = Fields::new(input);
    let mut vcp = None;
    while let Some((tag, contents)) = outer.next()? {
        if tag.eq_ignore_ascii_case(b"vcp") {
            if vcp.is_some() {
                return None;
            }
            vcp = Some(contents?);
        }
    }

    let mut caps = Capabilities::default();
    let mut vcp = Fields::new(vcp?);
    while let Some((feature, contents)) = vcp.next()? {
        let Some(code) = hex_byte(feature) else {
            // Ignore unrelated fields, but do not scan inside their contents.
            continue;
        };
        let output = match code {
            0x60 => &mut caps.input,
            0x14 => &mut caps.color,
            _ => continue,
        };
        if output.is_some() {
            return None;
        }
        let mut values = Vec::new();
        if let Some(contents) = contents {
            for word in contents
                .split(u8::is_ascii_whitespace)
                .filter(|word| !word.is_empty())
            {
                let value = hex_byte(word)?;
                if !values.contains(&value) {
                    values.push(value);
                }
            }
        }
        // An explicitly empty or bare feature has no actionable choices.
        *output = Some(values);
    }
    Some(caps)
}

fn hex_byte(word: &[u8]) -> Option<u8> {
    if word.len() != 2 || !word.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    u8::from_str_radix(std::str::from_utf8(word).ok()?, 16).ok()
}

struct Fields<'a> {
    input: &'a [u8],
    position: usize,
}

impl<'a> Fields<'a> {
    fn new(input: &'a [u8]) -> Self {
        Self { input, position: 0 }
    }

    fn skip_ws(&mut self) {
        while self
            .input
            .get(self.position)
            .is_some_and(u8::is_ascii_whitespace)
        {
            self.position += 1;
        }
    }

    fn next(&mut self) -> Option<Option<(&'a [u8], Option<&'a [u8]>)>> {
        self.skip_ws();
        if self.position == self.input.len() {
            return Some(None);
        }
        let start = self.position;
        while let Some(&b) = self.input.get(self.position) {
            if b.is_ascii_whitespace() || b == b'(' || b == b')' {
                break;
            }
            self.position += 1;
        }
        if start == self.position {
            return None;
        }
        let tag = &self.input[start..self.position];
        self.skip_ws();
        let contents = if self.input.get(self.position) == Some(&b'(') {
            let (body, next) = group(self.input, self.position)?;
            self.position = next;
            Some(body)
        } else {
            None
        };
        Some(Some((tag, contents)))
    }
}

fn group(input: &[u8], start: usize) -> Option<(&[u8], usize)> {
    let mut depth: u8 = 0;
    for (offset, &b) in input[start..].iter().enumerate() {
        match b {
            b'(' => {
                depth = depth.checked_add(1)?;
                if depth > 64 {
                    return None;
                }
            }
            b')' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some((&input[start + 1..start + offset], start + offset + 1));
                }
            }
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    struct FakeDevice {
        caps: Result<String, String>,
        input: Cell<Option<u8>>,
        color: Cell<Option<u8>>,
        writes: RefCell<Vec<(Control, u8)>>,
        reads: Cell<usize>,
        ignore_write: bool,
        valid: Cell<bool>,
        invalidate_after_read: bool,
    }

    impl FakeDevice {
        fn new(caps: &str) -> Self {
            Self {
                caps: Ok(caps.into()),
                input: Cell::new(Some(0x11)),
                color: Cell::new(Some(0x05)),
                writes: RefCell::new(Vec::new()),
                reads: Cell::new(0),
                ignore_write: false,
                valid: Cell::new(true),
                invalidate_after_read: false,
            }
        }
    }
    impl Device for FakeDevice {
        fn validate(&self) -> Result<(), String> {
            if self.valid.get() {
                Ok(())
            } else {
                Err("mock display disconnected".into())
            }
        }
        fn capabilities(&self) -> Result<String, String> {
            self.caps.clone()
        }
        fn read(&self, control: Control) -> Option<u8> {
            self.reads.set(self.reads.get() + 1);
            if self.invalidate_after_read {
                self.valid.set(false);
            }
            match control {
                Control::InputSource => self.input.get(),
                Control::ColorPreset => self.color.get(),
            }
        }
        fn write(&self, control: Control, value: u8) -> Result<(), String> {
            self.writes.borrow_mut().push((control, value));
            if !self.ignore_write {
                match control {
                    Control::InputSource => self.input.set(None),
                    Control::ColorPreset => self.color.set(Some(value)),
                }
            }
            Ok(())
        }
    }

    #[test]
    fn parses_real_shape_and_ignores_nested_and_vendor_specific_values() {
        let device = FakeDevice::new(
            "(prot(monitor)type(LCD)model(foo vcp(60(01)))cmds(01 03) VCP(10 12 14 (01 05 08 ff) 60(0f 11 12 e0 11) EF(60(01))) mccs_ver(2.2))",
        );
        let controls = inspect(&device).unwrap();
        assert_eq!(controls.input.current, Some(0x11));
        assert_eq!(
            controls
                .input
                .choices
                .iter()
                .map(|x| x.value)
                .collect::<Vec<_>>(),
            vec![0x0f, 0x11, 0x12]
        );
        assert_eq!(
            controls
                .color
                .choices
                .iter()
                .map(|x| x.value)
                .collect::<Vec<_>>(),
            vec![1, 5, 8]
        );
        assert!(device.writes.borrow().is_empty());
    }

    #[test]
    fn bare_missing_malformed_duplicate_and_unreadable_codes_are_read_only() {
        for caps in [
            "vcp(10 14 60)",
            "model(vcp(60(11 12) 14(05 08)))",
            "vcp(14(05 08) 60(11 12)", // unbalanced
            "vcp(14(05 08) 60(11 12) 60(01))",
            "vcp(14(05 08) 60(11 GG))",
            "vcp(14(05 08) 60(11 12))vcp(60(12 13))",
        ] {
            let device = FakeDevice::new(caps);
            assert!(inspect(&device).unwrap().input.choices.is_empty(), "{caps}");
            assert!(
                change(&device, Control::InputSource, 0x12).is_err(),
                "{caps}"
            );
            assert!(device.writes.borrow().is_empty());
        }
        let device = FakeDevice::new("vcp(14(05 08) 60(11 12))");
        device.input.set(None);
        assert!(inspect(&device).unwrap().input.choices.is_empty());
        assert!(change(&device, Control::InputSource, 0x12).is_err());
        device.input.set(Some(0x0f));
        assert!(inspect(&device).unwrap().input.choices.is_empty());
        assert!(device.writes.borrow().is_empty());
    }

    #[test]
    fn unavailable_capabilities_still_expose_read_only_value() {
        let mut device = FakeDevice::new("");
        device.caps = Err("Unsupported".into());
        let controls = inspect(&device).unwrap();
        assert_eq!(controls.input.current, Some(0x11));
        assert!(controls.input.choices.is_empty());
        assert!(change(&device, Control::InputSource, 0x12).is_err());
        assert!(device.writes.borrow().is_empty());
    }

    #[test]
    fn never_writes_noop_or_unknown_and_input_readback_is_not_assumed() {
        let device = FakeDevice::new("vcp(14(05 08) 60(11 12 e0))");
        assert!(change(&device, Control::InputSource, 0xe0).is_err());
        assert!(change(&device, Control::InputSource, 0x01).is_err());
        assert_eq!(
            change(&device, Control::InputSource, 0x11).unwrap().current,
            Some(0x11)
        );
        assert!(device.writes.borrow().is_empty());
        let reads = device.reads.get();
        let outcome = change(&device, Control::InputSource, 0x12).unwrap();
        assert_eq!(outcome.current, None);
        assert_eq!(device.reads.get(), reads + 1, "no post-switch probe");
        assert_eq!(
            device.writes.borrow().as_slice(),
            &[(Control::InputSource, 0x12)]
        );
    }

    #[test]
    fn color_must_be_confirmed_and_is_never_retried_as_a_write() {
        let mut device = FakeDevice::new("vcp(14(05 08) 60(11 12))");
        assert_eq!(
            change(&device, Control::ColorPreset, 0x08).unwrap().current,
            Some(8)
        );
        device.ignore_write = true;
        assert!(change(&device, Control::ColorPreset, 0x05).is_err());
        assert_eq!(device.writes.borrow().len(), 2);
        assert_eq!(device.color.get(), Some(8));
    }

    #[test]
    fn readback_does_not_confirm_a_different_range_or_malformed_vcp_value() {
        assert!(ContinuousValue::new(0, 0).is_none());
        assert!(ContinuousValue::new(101, 100).is_none());
        assert!(ContinuousValue::new(0, 65_536).is_none());
        assert!(ContinuousValue::new(u32::MAX, u32::MAX).is_none());
        let before = ContinuousValue::new(50, 100).unwrap();
        // Numerically matching raw value, but a different percentage/range.
        let changed = ContinuousValue::new(75, 200).unwrap();
        assert!(changed.confirmed_percent(before, 75).is_err());
        assert!(
            ContinuousValue::new(50, 100)
                .unwrap()
                .confirmed_percent(before, 75)
                .is_err()
        );
        assert_eq!(
            ContinuousValue::new(74, 100)
                .unwrap()
                .confirmed_percent(before, 75),
            Ok(74)
        );
    }

    #[test]
    fn all_supported_16_bit_ranges_scale_without_overflow() {
        for maximum in [1, 3, 7, 100, 255, 1_023, 65_535] {
            let v = ContinuousValue::new(0, maximum).unwrap();
            let mut previous_raw = 0;
            for percent in 0..=100 {
                let raw = v.raw_from_percent(percent);
                assert!(raw >= previous_raw && raw <= maximum);
                let observed = ContinuousValue::new(raw, maximum).unwrap().percent();
                // Coarse hardware ranges legitimately round to the
                // nearest level; never fabricate the requested percentage.
                assert!(observed <= 100);
                previous_raw = raw;
            }
            assert_eq!(v.raw_from_percent(100), maximum);
            assert_eq!(
                ContinuousValue::new(maximum, maximum).unwrap().percent(),
                100
            );
        }
    }

    #[test]
    fn stale_route_cannot_publish_choices_or_claim_a_noop() {
        for selected in [0x11u8, 0x12] {
            let mut device = FakeDevice::new("vcp(14(05 08) 60(11 12))");
            device.invalidate_after_read = true;
            assert!(inspect(&device).is_err());
            device.valid.set(true);
            assert!(change(&device, Control::InputSource, selected).is_err());
            assert!(device.writes.borrow().is_empty());
        }
    }

    #[test]
    fn malformed_control_characters_cannot_authorize_a_write() {
        for caps in [
            "vcp(60(11 12))model(foo\u{0})",
            "model(foo\u{1b})vcp(60(11 12))",
            "vcp(60(11 12))\u{7f}",
        ] {
            let device = FakeDevice::new(caps);
            assert!(inspect(&device).unwrap().input.choices.is_empty());
            assert!(change(&device, Control::InputSource, 0x12).is_err());
            assert!(device.writes.borrow().is_empty());
        }
        assert!(parse_capabilities("vcp(\n60(11\t12)\r)").is_some());
    }

    #[test]
    fn limits_caps_size_and_nesting() {
        assert!(parse_capabilities(&"x".repeat(MAX_CAPABILITIES + 1)).is_none());
        assert!(
            parse_capabilities(&format!(
                "{}vcp(60(11 12)){}",
                "(".repeat(65),
                ")".repeat(65)
            ))
            .is_none()
        );
    }
}
