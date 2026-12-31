use std::fmt;

#[derive(Clone, Debug)]
pub struct Monitor {
    pub id: String,
    pub device_name: String,
    pub name: String,
    pub connection: String,
    pub primary: bool,
    pub brightness: Option<u8>,
    pub volume: Option<u8>,
    pub contrast: Option<u8>,
}

/// A logical desktop display, in Windows desktop pixels (not DPI-scaled UI
/// coordinates). The opaque route key lets us reject a stale drag if Windows
/// has reused a DISPLAYn name for a different active source/target.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DisplayTile {
    pub device_name: String,
    pub route_key: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub primary: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DisplayPosition {
    pub device_name: String,
    pub x: i32,
    pub y: i32,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Setting {
    Brightness,
    Volume,
    Contrast,
}

impl fmt::Display for Setting {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Brightness => "Brightness",
            Self::Volume => "Volume",
            Self::Contrast => "Contrast",
        })
    }
}

pub enum Command {
    Refresh,
    Set {
        id: String,
        setting: Setting,
        percent: u8,
    },
    Swap {
        first: String,
        second: String,
    },
    Arrange {
        expected: Vec<DisplayTile>,
        positions: Vec<DisplayPosition>,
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
        result: Result<u8, String>,
    },
    LayoutPending,
    LayoutFinished(Result<(), String>),
    Error(String),
}
