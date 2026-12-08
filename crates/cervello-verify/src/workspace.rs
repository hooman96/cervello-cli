//! The checkpoint as an in-memory file set, the only thing a sandbox run sees.
//!
//! Nothing is written to the host disk: the base comes from `git archive
//! <head_commit>` (read-only), the change from the blob store, and the result
//! is shipped to the container as a tar on stdin. Secret, tool and excluded
//! paths and symlinks are dropped before they enter the set, so they never
//! reach a container or a prompt. Because the host never reads anything back
//! from a container except bounded stdout/stderr, every prompt built from a
//! `Workspace` sees the pristine checkpoint, not what sandboxed code left.

use anyhow::Context;
use cervello_contract::{Checkpoint, FileStatus};
use cervello_git::{BlobStore, Git, GitCmd, is_secret_path, is_tool_path};
use std::collections::BTreeMap;
use std::io;
use std::path::{Component, Path};

/// Total bytes of file content one workspace may hold (it must fit the
/// container's `/work` tmpfs).
pub const MAX_WORKSPACE_BYTES: usize = 96 << 20;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Workspace {
    files: BTreeMap<String, Vec<u8>>,
    bytes: usize,
}

fn checked(rel: &str) -> io::Result<()> {
    let p = Path::new(rel);
    let ok = !rel.is_empty()
        && rel.len() <= 4096
        && !rel.contains('\0')
        && !rel.contains('\\')
        && p.components().all(|c| matches!(c, Component::Normal(_)));
    if ok { Ok(()) } else { Err(io::Error::new(io::ErrorKind::InvalidInput, format!("unsafe workspace path {rel:?}"))) }
}

impl Workspace {
    pub fn empty() -> Self {
        Self::default()
    }

    /// Add or replace a file. Paths with `..`, a leading `/`, `\` or NUL are refused.
    pub fn write(&mut self, rel: &str, content: impl AsRef<[u8]>) -> io::Result<()> {
        checked(rel)?;
        let content = content.as_ref();
        let old = self.files.get(rel).map_or(0, Vec::len);
        let bytes = self.bytes - old + content.len();
        if bytes > MAX_WORKSPACE_BYTES {
            return Err(io::Error::other(format!("workspace exceeds {} MiB", MAX_WORKSPACE_BYTES >> 20)));
        }
        self.files.insert(rel.to_string(), content.to_vec());
        self.bytes = bytes;
        Ok(())
    }

    /// A copy with one more file (the original stays pristine).
    pub fn with_file(&self, rel: &str, content: impl AsRef<[u8]>) -> io::Result<Self> {
        let mut ws = self.clone();
        ws.write(rel, content)?;
        Ok(ws)
    }

    pub fn read(&self, rel: &str) -> Option<String> {
        self.files.get(rel).map(|b| String::from_utf8_lossy(b).into_owned())
    }

    pub fn paths(&self) -> impl Iterator<Item = &str> {
        self.files.keys().map(String::as_str)
    }

    pub fn len(&self) -> usize {
        self.files.len()
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    fn remove(&mut self, rel: &str) {
        if let Some(old) = self.files.remove(rel) {
            self.bytes -= old.len();
        }
    }

    /// A ustar archive of regular files only (mode 0644, owner 0), with pax
    /// headers for long paths. No links, devices or directories are emitted.
    pub fn to_tar(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.bytes + 1024 * (self.files.len() + 2));
        for (path, data) in &self.files {
            if path.len() > 99 {
                let mut rec = format!(" path={path}\n");
                // The record length counts its own digits.
                let mut n = rec.len();
                while n != rec.len() + n.to_string().len() {
                    n = rec.len() + n.to_string().len();
                }
                rec = format!("{n}{rec}");
                out.extend(header("././@PaxHeader", b'x', rec.len()));
                push_padded(&mut out, rec.as_bytes());
                // The pax `path` wins; this name is only for readers without pax.
                out.extend(header("cervello-long-path", b'0', data.len()));
            } else {
                out.extend(header(path, b'0', data.len()));
            }
            push_padded(&mut out, data);
        }
        out.extend([0u8; 1024]);
        out
    }
}

fn push_padded(out: &mut Vec<u8>, data: &[u8]) {
    out.extend_from_slice(data);
    out.resize(out.len() + (512 - data.len() % 512) % 512, 0);
}

fn header(name: &str, kind: u8, size: usize) -> [u8; 512] {
    let mut h = [0u8; 512];
    let name = name.as_bytes();
    h[..name.len().min(100)].copy_from_slice(&name[..name.len().min(100)]);
    h[100..107].copy_from_slice(b"0000644");
    h[108..115].copy_from_slice(b"0000000");
    h[116..123].copy_from_slice(b"0000000");
    h[124..135].copy_from_slice(format!("{size:011o}").as_bytes());
    h[136..147].copy_from_slice(b"00000000000");
    h[156] = kind;
    h[257..263].copy_from_slice(b"ustar\0");
    h[263..265].copy_from_slice(b"00");
    h[148..156].copy_from_slice(b"        ");
    let sum: u32 = h.iter().map(|&b| b as u32).sum();
    h[148..155].copy_from_slice(format!("{sum:06o}\0").as_bytes());
    h
}

fn hidden(cp: &Checkpoint, path: &str) -> bool {
    is_secret_path(path) || is_tool_path(path) || cp.excluded.iter().any(|e| e.path == path)
}

/// Build the workspace for `cp`: HEAD tree, then the snapshotted changes.
pub fn materialize(git: &Git, blobs: &BlobStore, cp: &Checkpoint) -> anyhow::Result<Workspace> {
    let mut ws = Workspace::empty();
    let tar = git.run(&GitCmd::Archive { rev: cp.head_commit.clone() }).context("git archive")?;
    for entry in tar_entries(&tar)? {
        if entry.regular && !hidden(cp, &entry.path) {
            ws.write(&entry.path, entry.data).with_context(|| format!("adding {}", entry.path))?;
        }
    }
    for f in &cp.files {
        if hidden(cp, &f.path) {
            continue;
        }
        match (&f.status, &f.content_sha256) {
            (FileStatus::Deleted, _) | (_, None) => ws.remove(&f.path),
            (_, Some(sha)) => ws.write(&f.path, blobs.get(sha)?)?,
        }
    }
    Ok(ws)
}

pub(crate) struct TarEntry<'a> {
    pub path: String,
    pub regular: bool,
    pub data: &'a [u8],
}

fn field(block: &[u8], at: usize, len: usize) -> &[u8] {
    let raw = &block[at..at + len];
    &raw[..raw.iter().position(|&b| b == 0).unwrap_or(len)]
}

fn octal(block: &[u8], at: usize, len: usize) -> anyhow::Result<usize> {
    let text = String::from_utf8_lossy(field(block, at, len)).trim().to_string();
    if text.is_empty() {
        return Ok(0);
    }
    usize::from_str_radix(&text, 8).with_context(|| format!("bad tar number {text:?}"))
}

/// `path=` from a pax extended header (`<len> path=<value>\n` records).
fn pax_path(data: &[u8]) -> Option<String> {
    String::from_utf8_lossy(data).lines().find_map(|rec| rec.split_once(" path=").map(|(_, v)| v.to_string()))
}

/// Minimal ustar/pax reader for `git archive --format=tar` output (and for
/// `Workspace::to_tar`): regular files, directories, symlinks (reported
/// non-regular) and pax path headers.
pub(crate) fn tar_entries(tar: &[u8]) -> anyhow::Result<Vec<TarEntry<'_>>> {
    let mut out = Vec::new();
    let mut pos = 0;
    let mut long_path = None;
    while pos + 512 <= tar.len() {
        let block = &tar[pos..pos + 512];
        if block.iter().all(|&b| b == 0) {
            break;
        }
        let size = octal(block, 124, 12)?;
        let start = pos + 512;
        anyhow::ensure!(start + size <= tar.len(), "truncated tar entry");
        let data = &tar[start..start + size];
        pos = start + size.div_ceil(512) * 512;
        let kind = block[156];
        match kind {
            b'x' => long_path = pax_path(data),
            b'g' => {}
            _ => {
                let name = String::from_utf8_lossy(field(block, 0, 100)).into_owned();
                let prefix = String::from_utf8_lossy(field(block, 345, 155)).into_owned();
                let joined = if prefix.is_empty() { name } else { format!("{prefix}/{name}") };
                let path = long_path.take().unwrap_or(joined);
                out.push(TarEntry { path, regular: kind == b'0' || kind == 0, data });
            }
        }
    }
    Ok(out)
}

/// Every entry of `tar` as `(path, kind byte, data)`; for tests and audits.
pub fn tar_listing(tar: &[u8]) -> anyhow::Result<Vec<(String, bool, Vec<u8>)>> {
    Ok(tar_entries(tar)?.into_iter().map(|e| (e.path, e.regular, e.data.to_vec())).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw_header(name: &str, kind: u8, size: usize) -> Vec<u8> {
        let mut h = vec![0u8; 512];
        h[..name.len()].copy_from_slice(name.as_bytes());
        let sz = format!("{size:011o}");
        h[124..135].copy_from_slice(sz.as_bytes());
        h[156] = kind;
        h
    }

    fn padded(data: &[u8]) -> Vec<u8> {
        let mut v = data.to_vec();
        v.resize(data.len().div_ceil(512) * 512, 0);
        v
    }

    #[test]
    fn reads_files_pax_paths_and_flags_links() {
        let pax = b"30 path=deep/very/long/name.py\n";
        let mut tar = raw_header("pax_global_header", b'g', 0);
        tar.extend(raw_header("a.py", b'0', 3));
        tar.extend(padded(b"x=1"));
        tar.extend(raw_header("PaxHeader", b'x', pax.len()));
        tar.extend(padded(pax));
        tar.extend(raw_header("ignored-short-name", b'0', 2));
        tar.extend(padded(b"ok"));
        tar.extend(raw_header("link", b'2', 0));
        tar.extend(vec![0u8; 1024]);
        let entries = tar_entries(&tar).unwrap();
        let got: Vec<(&str, bool, &[u8])> = entries.iter().map(|e| (e.path.as_str(), e.regular, e.data)).collect();
        assert_eq!(
            got,
            vec![("a.py", true, &b"x=1"[..]), ("deep/very/long/name.py", true, &b"ok"[..]), ("link", false, &b""[..])]
        );
    }

    #[test]
    fn truncated_tar_is_an_error() {
        let mut tar = raw_header("a.py", b'0', 600);
        tar.extend(vec![b'x'; 100]);
        assert!(tar_entries(&tar).is_err());
    }

    #[test]
    fn header_checksum_is_valid() {
        let h = header("a.py", b'0', 3);
        let stored = usize::from_str_radix(std::str::from_utf8(&h[148..154]).unwrap(), 8).unwrap();
        let mut copy = h;
        copy[148..156].copy_from_slice(b"        ");
        assert_eq!(stored, copy.iter().map(|&b| b as usize).sum::<usize>());
    }
}
