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
    KeepLayout,
    RevertLayout,
}

pub enum Event {
    Monitors(Vec<Monitor>),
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
