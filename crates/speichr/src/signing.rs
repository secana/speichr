//! The key that signs the narinfos of own builds.

use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use speichr_protocol::SecretKey;
use speichr_settings::Settings;
use tempfile::TempPath;
use tracing::{info, warn};
use zeroize::Zeroizing;

use crate::Error;

const DEFAULT_KEY_FILE: &str = "signing.key";
const KEY_FILE_MODE: u32 = 0o600;

/// `signing.key_file`, else `signing.key` in the data directory.
pub fn key_file(settings: &Settings) -> PathBuf {
    settings
        .signing
        .key_file
        .clone()
        .unwrap_or_else(|| settings.local.data_dir.join(DEFAULT_KEY_FILE))
}

/// The key of the key file. When `signing.key_file` is not set and the default file does
/// not exist, generates a key named `signing.key_name` and writes it, readable by the owner
/// only. A configured file that does not exist is an error, so a mistyped path never
/// replaces the key of the cache.
///
/// The key is written to a temporary file in the same directory, synced, and then linked to
/// the key file, which fails if the file exists, and the directory is synced. A crash
/// therefore never leaves a partial key
/// file, and servers that start at once end up with the key of the one that linked first. A
/// crash can leave the temporary file (`.signing.key.*`) behind; it is not used again.
pub fn load_or_generate(settings: &Settings) -> Result<SecretKey, Error> {
    let path = key_file(settings);
    if let Some(key) = read_key(&path)? {
        return Ok(key);
    }
    if settings.signing.key_file.is_some() {
        return Err(missing_key(settings, &path));
    }
    generate_key(settings)
}

/// The key of the key file; fails when there is none, so that asking for the public key
/// never creates a key.
pub fn load_existing(settings: &Settings) -> Result<SecretKey, Error> {
    let path = key_file(settings);
    read_key(&path)?.ok_or_else(|| missing_key(settings, &path))
}

fn missing_key(settings: &Settings, path: &Path) -> Error {
    let path = path.display().to_string();
    if settings.signing.key_file.is_some() {
        Error::SigningKeyFileMissing { path }
    } else {
        Error::NoSigningKey { path }
    }
}

/// `None` when the file does not exist. Errors name the path, never the content.
fn read_key(path: &Path) -> Result<Option<SecretKey>, Error> {
    let text = match fs::read_to_string(path) {
        Ok(text) => Zeroizing::new(text),
        Err(source) if source.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(Error::SigningKeyRead {
                path: path.display().to_string(),
                source,
            });
        }
    };
    text.parse()
        .map(Some)
        .map_err(|source| Error::SigningKeyInvalid {
            path: path.display().to_string(),
            source,
        })
}

/// Generates the key of the default key file `signing.key` in the data directory.
fn generate_key(settings: &Settings) -> Result<SecretKey, Error> {
    let dir = &settings.local.data_dir;
    let name = &settings.signing.key_name;
    let key = SecretKey::generate(name).map_err(|source| Error::SigningKeyGenerate {
        name: name.clone(),
        source,
    })?;
    let path = dir.join(DEFAULT_KEY_FILE);
    let write_error = |source| Error::SigningKeyWrite {
        path: path.display().to_string(),
        source,
    };
    fs::create_dir_all(dir).map_err(write_error)?;
    let temporary = write_temporary(dir, &key).map_err(write_error)?;
    let linked = fs::hard_link(&temporary, &path);
    let temporary_path = temporary.to_path_buf();
    if let Err(error) = temporary.close() {
        warn!(
            path = %temporary_path.display(),
            %error,
            "cannot remove the temporary signing key file"
        );
    }
    match linked {
        // The directory entry of the link must reach the disk too, or a power loss could
        // lose a key that already signed narinfos
        Ok(()) => fs::File::open(dir)
            .and_then(|dir| dir.sync_all())
            .map_err(write_error)?,
        // Another server linked its key between the read and now
        Err(source) if source.kind() == io::ErrorKind::AlreadyExists => {
            return read_key(&path)?.ok_or_else(|| missing_key(settings, &path));
        }
        Err(source) => return Err(write_error(source)),
    }
    info!(
        path = %path.display(),
        public_key = %key.public_key(),
        "generated a signing key"
    );
    Ok(key)
}

/// A new file next to the key file with the key in it, readable by the owner only, on disk
/// when this returns.
fn write_temporary(dir: &Path, key: &SecretKey) -> io::Result<TempPath> {
    let mut file = tempfile::Builder::new()
        .prefix(&format!(".{DEFAULT_KEY_FILE}."))
        .permissions(fs::Permissions::from_mode(KEY_FILE_MODE))
        .tempfile_in(dir)?;
    file.write_all(key.to_nix_string().as_bytes())?;
    file.as_file().sync_all()?;
    Ok(file.into_temp_path())
}
