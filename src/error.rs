//! Error type and process exit codes.
//!
//! Exit codes (design doc §4): 0 = success, 1 = user-fixable failure,
//! 2 = environment/internal error. Every error message states what
//! failed, why, and the next step in one to three lines.

use std::fmt;

/// Process-level failure with its exit code.
#[derive(Debug)]
pub struct AppError {
    code: i32,
    message: String,
}

impl AppError {
    /// User-fixable failure (bad input, rejected credentials, missing
    /// project state). Exit code 1.
    pub fn usage(message: impl Into<String>) -> Self {
        Self {
            code: 1,
            message: message.into(),
        }
    }

    /// Environment or internal failure (I/O, network, parse). Exit
    /// code 2.
    pub fn env(message: impl Into<String>) -> Self {
        Self {
            code: 2,
            message: message.into(),
        }
    }

    /// Exit code carried by this error.
    #[must_use]
    pub fn code(&self) -> i32 {
        self.code
    }
}

impl fmt::Display for AppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for AppError {}

pub type Result<T> = std::result::Result<T, AppError>;

/// Converts an I/O error into an environment failure with path context.
pub fn io(path: &std::path::Path, err: impl std::fmt::Display) -> AppError {
    AppError::env(format!("{}: {err}", path.display()))
}
