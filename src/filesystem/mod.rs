//! Filesystem safety: allowed roots, path resolution, hashing and storage.

pub mod paths;
pub mod storage;

pub use paths::{PathPolicy, ResolvedPath, ResolvedRoot, collect_files, display_path};
pub use storage::{
    ContentHash, atomic_write, atomic_write_guarded, backup_file, hash_bytes, hash_hex,
    read_file_limited,
};
