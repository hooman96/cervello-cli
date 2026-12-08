use cervello_contract::sha256_hex;
use std::fs;
use std::io;
use std::path::PathBuf;

/// Content-addressed, write-once store of snapshotted file contents.
#[derive(Debug, Clone)]
pub struct BlobStore {
    dir: PathBuf,
}

impl BlobStore {
    pub fn new(dir: impl Into<PathBuf>) -> io::Result<Self> {
        let dir = dir.into();
        fs::create_dir_all(&dir)?;
        Ok(Self { dir })
    }

    /// Store `bytes`, returning their sha256. Existing blobs are never rewritten.
    pub fn put(&self, bytes: &[u8]) -> io::Result<String> {
        let sha = sha256_hex(bytes);
        let path = self.dir.join(&sha);
        if !path.exists() {
            let tmp = self.dir.join(format!(".{sha}.{}.tmp", std::process::id()));
            fs::write(&tmp, bytes)?;
            fs::rename(&tmp, &path)?;
        }
        Ok(sha)
    }

    pub fn get(&self, sha: &str) -> io::Result<Vec<u8>> {
        if sha.len() != 64 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid blob id"));
        }
        fs::read(self.dir.join(sha))
    }
}
