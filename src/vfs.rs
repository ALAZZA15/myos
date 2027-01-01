//! Antarmuka filesystem kernel dan namespace root.
use crate::myosfs;
use core::fmt;

const MAX_NAME_LEN: usize = 32;
pub const FILESYSTEM_NAME: &str = "MyOS";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FsError {
    InvalidPath,
    NotFound,
    FileTooLarge,
    NoSpace,
    BufferTooSmall,
    IoError,
}

impl fmt::Display for FsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidPath => "path tidak valid",
            Self::NotFound => "berkas tidak ditemukan",
            Self::FileTooLarge => "berkas melebihi batas ukuran",
            Self::NoSpace => "ruang MyOS filesystem penuh",
            Self::BufferTooSmall => "buffer baca terlalu kecil",
            Self::IoError => "kesalahan baca/tulis perangkat penyimpanan",
        })
    }
}

pub trait FileSystem: Sync {
    fn read(&self, path: &str, output: &mut [u8]) -> Result<usize, FsError>;
    fn write(&self, path: &str, contents: &[u8]) -> Result<(), FsError>;
    fn delete(&self, path: &str) -> Result<(), FsError>;
    fn list(&self, visit: &mut dyn FnMut(&str, usize));
}

fn root() -> &'static dyn FileSystem {
    myosfs::root()
}

pub fn read(path: &str, output: &mut [u8]) -> Result<usize, FsError> {
    root().read(normalize(path)?, output)
}

pub fn write(path: &str, contents: &[u8]) -> Result<(), FsError> {
    root().write(normalize(path)?, contents)
}

pub fn delete(path: &str) -> Result<(), FsError> {
    root().delete(normalize(path)?)
}

pub fn list(mut visit: impl FnMut(&str, usize)) {
    root().list(&mut visit);
}

fn normalize(path: &str) -> Result<&str, FsError> {
    let path = path.strip_prefix('/').unwrap_or(path);
    if path.is_empty()
        || path.len() > MAX_NAME_LEN
        || path == "."
        || path == ".."
        || path.bytes().any(|byte| byte == b'/' || byte == 0)
    {
        return Err(FsError::InvalidPath);
    }
    Ok(path)
}
