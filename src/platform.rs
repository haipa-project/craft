use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Platform {
    Toj,
    Botris,
    Io,
}

impl Platform {
    pub const ALL: [Platform; 3] = [Platform::Toj, Platform::Botris, Platform::Io];

    pub const fn as_str(self) -> &'static str {
        match self {
            Platform::Toj => "toj",
            Platform::Botris => "botris",
            Platform::Io => "io",
        }
    }
}

impl fmt::Display for Platform {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Platform {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "toj" => Ok(Platform::Toj),
            "botris" => Ok(Platform::Botris),
            "io" => Ok(Platform::Io),
            other => Err(format!("unknown platform: {other}")),
        }
    }
}
