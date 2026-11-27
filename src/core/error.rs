use std::{fmt, io};

use serde::Serialize;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Serialize)]
pub struct Error {
    pub code: u8,
    pub message: String,
    #[serde(skip)]
    action: Option<String>,
}

impl Error {
    pub fn new(code: u8, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            action: None,
        }
    }

    pub fn with_action(mut self, action: impl Into<String>) -> Self {
        self.action = Some(action.into());
        self
    }

    pub fn next_action(&self) -> &str {
        self.action
            .as_deref()
            .unwrap_or(Self::default_action(self.code))
    }

    pub fn default_action(code: u8) -> &'static str {
        match code {
            2 => "Check the arguments and requirements. See 'hat --help' for usage.",
            3 => "Resolve the reported conflict and retry.",
            4 => "Check that the source exists and can be read, then retry.",
            5 => "Check the local Hat records and restore a known-good backup if needed.",
            6 => "Correct the reported cause and retry the operation.",
            7 => "Inspect the affected paths and run 'hat recover' for this project.",
            8 => {
                "Check the MCP connection settings, access requirements and server availability, then retry."
            }
            _ => "Check the diagnostic and retry.",
        }
    }

    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(2, message)
    }

    pub fn conflict(message: impl Into<String>) -> Self {
        Self::new(3, message)
    }

    pub fn io(code: u8, context: impl fmt::Display, error: io::Error) -> Self {
        Self::new(code, format!("{context}: {error}"))
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

impl From<rusqlite::Error> for Error {
    fn from(error: rusqlite::Error) -> Self {
        Self::new(5, format!("Hat database: {error}"))
    }
}

impl From<serde_json::Error> for Error {
    fn from(error: serde_json::Error) -> Self {
        Self::new(5, format!("Hat operation record: {error}"))
    }
}
