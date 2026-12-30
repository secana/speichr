use std::time::Duration;

use speichr_settings::Upload;

use crate::Error;

const ZSTD_LEVELS: std::ops::RangeInclusive<u8> = 1..=19;

/// The JSON bytes that one path of a request may take: its dependency list included.
const BYTES_PER_PATH: usize = 64 * 1024;

/// The limits of the upload API, checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UploadConfig {
    /// Bytes of the largest NAR an upload may have
    pub max_nar_size: u64,
    pub zstd_level: i32,
    /// Store paths per request to `uploads/missing` and `pushes`
    pub max_batch_paths: usize,
    /// The longest wait for the next data of an upload or of a JSON request body
    pub idle_timeout: Duration,
    /// The most JSON bytes that one path of a request to `uploads/missing` or `pushes` may take
    pub bytes_per_path: usize,
}

impl Default for UploadConfig {
    fn default() -> Self {
        Self::from_settings(&Upload::default()).expect("the default upload settings are valid")
    }
}

impl UploadConfig {
    /// Checks the settings; the error names the setting and the value that is invalid.
    pub fn from_settings(settings: &Upload) -> Result<Self, Error> {
        if settings.max_nar_size.0 == 0 {
            return Err(Error::setting(
                "upload.max_nar_size",
                settings.max_nar_size,
                "it must be at least 1",
            ));
        }
        if i64::try_from(settings.max_nar_size.0).is_err() {
            return Err(Error::setting(
                "upload.max_nar_size",
                settings.max_nar_size,
                format!("it must be at most {}", i64::MAX),
            ));
        }
        if settings.max_batch_paths.0 == 0 {
            return Err(Error::setting(
                "upload.max_batch_paths",
                settings.max_batch_paths,
                "it must be at least 1",
            ));
        }
        if settings.idle_timeout_seconds.0 == 0 {
            return Err(Error::setting(
                "upload.idle_timeout_seconds",
                settings.idle_timeout_seconds,
                "it must be at least 1",
            ));
        }
        if !ZSTD_LEVELS.contains(&settings.zstd_level.0) {
            return Err(Error::setting(
                "upload.zstd_level",
                settings.zstd_level,
                "it must be between 1 and 19",
            ));
        }
        Ok(Self {
            max_nar_size: settings.max_nar_size.0,
            zstd_level: i32::from(settings.zstd_level.0),
            max_batch_paths: usize::try_from(settings.max_batch_paths.0).unwrap_or(usize::MAX),
            idle_timeout: Duration::from_secs(settings.idle_timeout_seconds.0),
            bytes_per_path: BYTES_PER_PATH,
        })
    }
}
