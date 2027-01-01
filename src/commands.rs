use crate::model::{DisplayPosition, DisplayTile, Monitor, Setting};
use crate::topology_plan::{TopologyAction, TopologyInventory};

pub enum Command {
    Refresh,
    Set {
        id: String,
        setting: Setting,
        percent: u8,
        request: u64,
    },
    Swap {
        expected: Vec<DisplayTile>,
        first: String,
        second: String,
    },
    Arrange {
        expected: Vec<DisplayTile>,
        positions: Vec<DisplayPosition>,
    },
    ReadModes {
        expected: Vec<DisplayTile>,
        device_name: String,
    },
    PreviewMode {
        expected: Vec<DisplayTile>,
        device_name: String,
        original: crate::layout::DisplayMode,
        mode: crate::layout::DisplayMode,
    },
    MakePrimary {
        expected: Vec<DisplayTile>,
        device_name: String,
    },
    SaveLayout {
        name: String,
        expected: Vec<DisplayTile>,
    },
    RemoveLayout(String),
    RestoreLayout(String),
    RestoreLayoutSlot(usize),
    SetHotkey {
        action: crate::profiles::HotkeyAction,
        chord: Option<crate::profiles::HotkeyChord>,
    },
    /// One explicit linked brightness step. The expected physical/logical
    /// identities come from the displayed inventory, not cached percentages.
    ShiftBrightness {
        expected: Vec<(String, String)>,
        delta: i16,
    },
    SavePreset(String),
    RemovePreset(String),
    ApplyPreset(String),
    /// Explicit display target/source inventory; global Refresh also reads it.
    ReadTopology,
    /// Preview an exact operation from a verified physical target inventory.
    /// Uses the same exclusive Keep/Revert timer as ordinary arrangements.
    PreviewTopology {
        expected: TopologyInventory,
        action: TopologyAction,
    },
    /// Explicit read request from an active Devices page or enabled tray.
    /// Generations are monotonically advanced by the UI.
    ReadPeripherals {
        generation: u64,
    },
    /// Drop queued scans and suppress any active request's result.
    CancelPeripherals,
    ReadDdc {
        id: String,
    },
    SetDdc {
        id: String,
        control: crate::ddc_controls::Control,
        value: u8,
    },
    KeepLayout,
    RevertLayout,
}

pub enum Event {
    Monitors(Vec<Monitor>),
    DisplayMap(Result<Vec<DisplayTile>, String>),
    SetResult {
        id: String,
        setting: Setting,
        percent: u8,
        request: u64,
        result: Result<u8, String>,
    },
    Modes {
        device_name: String,
        result: Result<crate::layout::DisplayModes, String>,
    },
    LayoutProfiles(
        Result<
            (
                Vec<crate::profiles::LayoutProfile>,
                crate::profiles::HotkeyBindings,
            ),
            String,
        >,
    ),
    Presets(Result<Vec<String>, String>),
    PresetFinished(Result<String, String>),
    /// Fresh brightness-only inventory and actual individual write readbacks.
    LinkedBrightness(Result<(Vec<Monitor>, crate::presets::BatchResult), String>),
    /// Connected physical targets, including inactive and cloned targets.
    /// Independent of whether the extended-desktop map can be displayed.
    Topology(Result<TopologyInventory, String>),
    /// A native topology trial is retained for rollback even if verification
    /// fails. Keep is only available for a verified result.
    TopologyPending {
        deadline: std::time::Instant,
        result: Result<TopologyInventory, String>,
    },
    Peripherals {
        generation: u64,
        result: Result<crate::peripherals::PeripheralSnapshot, String>,
    },
    Ddc {
        id: String,
        result: Result<crate::ddc_controls::Controls, String>,
    },
    DdcChanged {
        id: String,
        control: crate::ddc_controls::Control,
        result: Result<crate::ddc_controls::Change, String>,
        /// Only color commands may produce a fresh affected-monitor snapshot.
        /// Never read any controls after a potentially disconnecting input switch.
        readback: Option<Result<Monitor, String>>,
    },
    Notice(Result<String, String>),
    LayoutPending {
        deadline: std::time::Instant,
    },
    LayoutFinished(Result<(), String>),
    Error(String),
}
