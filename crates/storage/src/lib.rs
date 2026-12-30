mod coalesce;
mod error;
mod key;
mod local_read;
mod storage;
mod writer;

use speichr_settings::Settings;

pub use error::{Operation, StorageError};
pub use key::{KeyProblem, ObjectKey, ObjectKeyError};
pub use storage::{ByteRange, ObjectEntry, ObjectMeta, Storage, StoredObject};
pub use writer::{ObjectWriter, PartSize};

/// The storage the settings select: S3 when `s3.enabled`, else the directory `storage` below
/// `local.data_dir`.
pub fn init_storage(settings: &Settings) -> Result<Storage, StorageError> {
    let part_size = PartSize::default();
    if settings.s3.enabled {
        return Storage::s3(&settings.s3, part_size);
    }
    Storage::local(&settings.local.data_dir.join("storage"), part_size)
}
