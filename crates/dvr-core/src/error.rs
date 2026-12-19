//! The single error type every DVR crate returns.
//!
//! A runtime draws across several fallible subsystems — it opens a window, picks a GPU adapter, configures
//! a surface, compiles shaders and submits frames, any of which can fail. Rather than leak a different
//! error type per subsystem, each layer maps its failure into [`Error`] so the application sees one enum
//! and can decide, per variant, whether the condition is fatal (no adapter) or recoverable next frame
//! (surface lost, outdated).

use std::fmt;

/// Any failure surfaced while bringing up or driving the DVR runtime.
#[derive(Debug)]
pub enum Error {
    /// Reading an asset (image, font, shader) failed. Carries the path for diagnosis.
    Io {
        path: String,
        source: std::io::Error,
    },
    /// The windowing layer could not create or keep a window.
    Window(String),
    /// No GPU adapter satisfied the requested capabilities.
    NoAdapter,
    /// The GPU device/queue could not be created (feature/limit request refused, or driver failure).
    Device(String),
    /// The surface could not be configured for the chosen format/size.
    Surface(String),
    /// The surface was lost (driver reset, monitor change) and must be rebuilt. Usually recoverable.
    SurfaceLost,
    /// The swapchain is outdated relative to the window; reconfigure before presenting. Recoverable.
    SurfaceOutOfDate,
    /// The GPU ran out of memory for the requested resource.
    OutOfMemory,
    /// An operation did not complete within its budget (typically device polling on shutdown).
    Timeout,
    /// A shader failed to compile or a pipeline could not be created.
    Shader(String),
    /// A runtime configuration value was invalid.
    Config(String),
}

impl Error {
    /// Wrap an IO failure with the path it concerns.
    pub fn io(path: impl Into<String>, source: std::io::Error) -> Self {
        Error::Io {
            path: path.into(),
            source,
        }
    }

    /// Whether the runtime can plausibly recover by rebuilding the surface and continuing, as opposed to a
    /// hard failure that should end the process. Drives the frame-loop's error handling.
    pub fn is_transient(&self) -> bool {
        matches!(self, Error::SurfaceLost | Error::SurfaceOutOfDate)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io { path, source } => write!(f, "failed to read {path}: {source}"),
            Error::Window(msg) => write!(f, "window error: {msg}"),
            Error::NoAdapter => write!(f, "no suitable GPU adapter was found"),
            Error::Device(msg) => write!(f, "device error: {msg}"),
            Error::Surface(msg) => write!(f, "surface error: {msg}"),
            Error::SurfaceLost => write!(f, "surface was lost and must be recreated"),
            Error::SurfaceOutOfDate => {
                write!(f, "surface is out of date; reconfigure before presenting")
            }
            Error::OutOfMemory => write!(f, "GPU out of memory"),
            Error::Timeout => write!(f, "operation timed out"),
            Error::Shader(msg) => write!(f, "shader error: {msg}"),
            Error::Config(msg) => write!(f, "configuration error: {msg}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

/// The result alias used across the DVR crates.
pub type Result<T> = std::result::Result<T, Error>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transient_classification() {
        assert!(Error::SurfaceLost.is_transient());
        assert!(Error::SurfaceOutOfDate.is_transient());
        assert!(!Error::NoAdapter.is_transient());
        assert!(!Error::OutOfMemory.is_transient());
    }

    #[test]
    fn display_is_readable_per_variant() {
        let e = Error::io("logo.png", std::io::Error::other("missing"));
        let text = e.to_string();
        assert!(text.contains("logo.png"), "{text}");
        assert_eq!(
            Error::NoAdapter.to_string(),
            "no suitable GPU adapter was found"
        );
    }

    #[test]
    fn io_error_is_chained_as_source() {
        let e = Error::io(
            "font.ttf",
            std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied"),
        );
        assert!(std::error::Error::source(&e).is_some());
        // Non-IO variants report no source.
        assert!(std::error::Error::source(&Error::Timeout).is_none());
    }

    #[test]
    fn result_alias_carries_values_and_errors() {
        fn load(good: bool) -> Result<u32> {
            if good {
                Ok(7)
            } else {
                Err(Error::Config("bad size".into()))
            }
        }
        assert_eq!(load(true).unwrap(), 7);
        assert!(load(false).is_err());
    }
}
