//! Descriptive errors.
//!
//! Every failure ScanForge can hit is one of these categories, and every
//! message follows the same contract: what ScanForge was doing, **why** it
//! failed, and what the user can do about it. There are no bare error
//! codes and no silent failures. The CLI maps each category to a distinct
//! process exit code so scripts can react to the *kind* of failure; the
//! GUI shows the same message in a dialog.

use std::fmt;

/// The category of a failure. Each category has a stable CLI exit code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    /// Command-line usage problem (unknown switch, missing value, ...).
    Usage,
    /// Units were not declared. ScanForge never guesses units.
    MissingUnits,
    /// An option value was present but invalid (bad unit name, bad
    /// `--reduce` value, unsupported `--format`, ...).
    InvalidOption,
    /// The input file does not exist or cannot be opened for reading.
    InputUnreadable,
    /// The input is not a well-formed PLY file.
    InvalidPly,
    /// The PLY header promises more data than the file contains.
    TruncatedPly,
    /// The PLY uses a feature ScanForge does not support (named in the
    /// message).
    UnsupportedPly,
    /// `--mode` disagrees with what the file actually contains.
    ModeMismatch,
    /// The output cannot be written (permission, locked file, bad path).
    OutputUnwritable,
    /// The disk filled up during conversion.
    DiskFull,
    /// A saved checkpoint does not match the current input/options, so
    /// resuming would produce a corrupt mix of two conversions.
    CheckpointMismatch,
    /// `--reduce` target is not smaller than the input, so there is
    /// nothing to reduce.
    ReduceTargetTooLarge,
    /// The user cancelled. The checkpoint is kept; re-running resumes.
    Cancelled,
    /// Something unexpected inside ScanForge itself.
    Internal,
    /// A non-PLY input (OBJ/GLB/E57/LAS) is not well-formed.
    InvalidInput,
    /// A non-PLY input promises more data than it contains.
    TruncatedInput,
    /// A non-PLY input uses a feature ScanForge does not support
    /// (named in the message, e.g. LAZ compression).
    UnsupportedInput,
}

impl ErrorKind {
    /// Stable process exit code for this category (CLI contract; these
    /// numbers are documented in `--help` and the README and must not
    /// change meaning between releases).
    pub fn exit_code(self) -> i32 {
        match self {
            ErrorKind::Usage => 2,
            ErrorKind::MissingUnits => 3,
            ErrorKind::InvalidOption => 4,
            ErrorKind::InputUnreadable => 5,
            ErrorKind::InvalidPly => 6,
            ErrorKind::TruncatedPly => 7,
            ErrorKind::UnsupportedPly => 8,
            ErrorKind::ModeMismatch => 9,
            ErrorKind::OutputUnwritable => 10,
            ErrorKind::DiskFull => 11,
            ErrorKind::CheckpointMismatch => 12,
            ErrorKind::ReduceTargetTooLarge => 13,
            ErrorKind::Cancelled => 14,
            ErrorKind::Internal => 15,
            ErrorKind::InvalidInput => 16,
            ErrorKind::TruncatedInput => 17,
            ErrorKind::UnsupportedInput => 18,
        }
    }

    /// Short human label for summaries (e.g. the batch failure list).
    pub fn label(self) -> &'static str {
        match self {
            ErrorKind::Usage => "usage error",
            ErrorKind::MissingUnits => "units not declared",
            ErrorKind::InvalidOption => "invalid option",
            ErrorKind::InputUnreadable => "input unreadable",
            ErrorKind::InvalidPly => "invalid PLY",
            ErrorKind::TruncatedPly => "truncated PLY",
            ErrorKind::UnsupportedPly => "unsupported PLY feature",
            ErrorKind::ModeMismatch => "mode mismatch",
            ErrorKind::OutputUnwritable => "output unwritable",
            ErrorKind::DiskFull => "disk full",
            ErrorKind::CheckpointMismatch => "checkpoint mismatch",
            ErrorKind::ReduceTargetTooLarge => "reduce target too large",
            ErrorKind::Cancelled => "cancelled",
            ErrorKind::Internal => "internal error",
            ErrorKind::InvalidInput => "invalid input",
            ErrorKind::TruncatedInput => "truncated input",
            ErrorKind::UnsupportedInput => "unsupported input feature",
        }
    }
}

/// A ScanForge failure: a category plus a full descriptive message.
#[derive(Debug, Clone)]
pub struct PlyError {
    /// Failure category (drives the CLI exit code).
    pub kind: ErrorKind,
    /// Full message: what was happening, why it failed, what to do.
    pub message: String,
}

impl PlyError {
    /// Build an error of `kind` with a descriptive `message`.
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        PlyError {
            kind,
            message: message.into(),
        }
    }

    /// Convenience constructor for usage errors.
    pub fn usage(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Usage, message)
    }

    /// Convenience constructor for invalid-option errors.
    pub fn invalid_option(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::InvalidOption, message)
    }

    /// Convenience constructor for invalid-PLY errors.
    pub fn invalid_ply(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::InvalidPly, message)
    }

    /// Convenience constructor for internal errors (bugs in ScanForge).
    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Internal, message)
    }

    /// Convenience constructor for malformed non-PLY input errors.
    pub fn invalid_input(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::InvalidInput, message)
    }

    /// Convenience constructor for truncated non-PLY input errors.
    pub fn truncated_input(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::TruncatedInput, message)
    }

    /// Convenience constructor for unsupported non-PLY feature errors.
    pub fn unsupported_input(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::UnsupportedInput, message)
    }
}

impl fmt::Display for PlyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for PlyError {}

/// Result alias used throughout the engine.
pub type Result<T> = std::result::Result<T, PlyError>;

/// Map an `io::Error` hit while *reading the input* to a descriptive
/// ScanForge error. `context` names the file/stage, e.g. the input path.
pub fn input_io_error(context: &str, err: &std::io::Error) -> PlyError {
    use std::io::ErrorKind as Io;
    let why = match err.kind() {
        Io::NotFound => "the file does not exist (check the path for typos, and that the \
                          drive or network share holding it is connected)"
            .to_string(),
        Io::PermissionDenied => {
            "ScanForge does not have permission to read it (check the file's permissions, \
             or copy it somewhere readable and convert the copy)"
                .to_string()
        }
        Io::UnexpectedEof => {
            "the file ended unexpectedly while reading (it is likely truncated or still \
             being written by another program)"
                .to_string()
        }
        _ => format!("the operating system reported: {err}"),
    };
    PlyError::new(
        ErrorKind::InputUnreadable,
        format!("Cannot read {context}: {why}."),
    )
}

/// Map an `io::Error` hit while *writing output* (the partial file, the
/// spill file, or the checkpoint) to a descriptive ScanForge error.
pub fn output_io_error(context: &str, err: &std::io::Error) -> PlyError {
    use std::io::ErrorKind as Io;
    // ENOSPC on Unix (28), ERROR_DISK_FULL on Windows (112). Rust's
    // ErrorKind::StorageFull covers both on current toolchains; the raw
    // OS code check keeps older/other platforms honest too.
    let disk_full =
        err.kind() == Io::StorageFull || matches!(err.raw_os_error(), Some(28) | Some(112));
    if disk_full {
        return PlyError::new(
            ErrorKind::DiskFull,
            format!(
                "Ran out of disk space while writing {context}. DXF is a text format and \
                 is usually much larger than the PLY it came from. Free up space (or \
                 choose an output folder on a larger drive with -o/--output) and run \
                 ScanForge again — the checkpoint is saved, so the conversion resumes \
                 where it stopped instead of starting over."
            ),
        );
    }
    let why = match err.kind() {
        Io::PermissionDenied => {
            "permission was denied (the folder may be read-only, or the output file may \
             be open in another program such as AutoCAD — close it there, or choose a \
             different output with -o/--output)"
                .to_string()
        }
        Io::NotFound => {
            "part of the output path does not exist (check the folder name for typos)".to_string()
        }
        Io::AlreadyExists => "the destination already exists and could not be replaced \
                               (it may be open in another program — close it and retry)"
            .to_string(),
        _ => format!("the operating system reported: {err}"),
    };
    PlyError::new(
        ErrorKind::OutputUnwritable,
        format!("Cannot write {context}: {why}."),
    )
}
