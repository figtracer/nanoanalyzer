//! Where trees and blobs come from. Git today; a nanoversion client can implement the same
//! trait later, since both address objects by content hash.

use std::{
    io::{self, BufRead, BufReader, Read, Write},
    path::Path,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
};

/// Hex object id of a tree or a blob.
pub type ObjectId = String;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryKind {
    Tree,
    /// A regular or executable file. Symlinks and submodules are left out.
    Blob,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TreeEntry {
    pub name: String,
    pub kind: EntryKind,
    pub id: ObjectId,
}

pub trait ObjectSource {
    /// Entries of a tree, in the source's canonical order.
    fn tree(&mut self, id: &str) -> io::Result<Vec<TreeEntry>>;
    fn blob(&mut self, id: &str) -> io::Result<Vec<u8>>;
}

/// Reads objects from a git repository through one long-lived `git cat-file --batch`.
pub struct GitSource {
    repo: std::path::PathBuf,
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl GitSource {
    pub fn open(repo: &Path) -> io::Result<GitSource> {
        let mut child = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(["cat-file", "--batch"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let stdin = child.stdin.take().expect("piped stdin");
        let stdout = BufReader::new(child.stdout.take().expect("piped stdout"));
        Ok(GitSource {
            repo: repo.to_path_buf(),
            child,
            stdin,
            stdout,
        })
    }

    /// Resolves any revision to the id of its root tree.
    pub fn resolve_tree(&self, rev: &str) -> io::Result<ObjectId> {
        let out = Command::new("git")
            .arg("-C")
            .arg(&self.repo)
            .args(["rev-parse", "--verify", "--quiet", "--end-of-options"])
            .arg(format!("{rev}^{{tree}}"))
            .output()?;
        if !out.status.success() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("unknown revision `{rev}`"),
            ));
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    fn object(&mut self, id: &str, want: &str) -> io::Result<Vec<u8>> {
        writeln!(self.stdin, "{id}")?;
        self.stdin.flush()?;
        let mut header = String::new();
        self.stdout.read_line(&mut header)?;
        let mut parts = header.split_whitespace();
        let (Some(_), Some(kind), Some(size)) = (parts.next(), parts.next(), parts.next()) else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("object {id}: {}", header.trim()),
            ));
        };
        let size: usize = size
            .parse()
            .map_err(|_| crate::codec::invalid("bad object size"))?;
        let mut data = vec![0; size + 1];
        self.stdout.read_exact(&mut data)?;
        data.pop();
        if kind != want {
            return Err(crate::codec::invalid(&format!(
                "object {id} is a {kind}, not a {want}"
            )));
        }
        Ok(data)
    }
}

impl ObjectSource for GitSource {
    fn tree(&mut self, id: &str) -> io::Result<Vec<TreeEntry>> {
        // Raw tree format: `<octal mode> <name>\0<binary id>`, repeated.
        let raw = self.object(id, "tree")?;
        let id_len = id.len() / 2;
        let mut entries = Vec::new();
        let mut rest = raw.as_slice();
        while !rest.is_empty() {
            let bad = || crate::codec::invalid("malformed tree object");
            let sp = rest.iter().position(|&b| b == b' ').ok_or_else(bad)?;
            let nul = rest.iter().position(|&b| b == 0).ok_or_else(bad)?;
            if nul < sp || rest.len() < nul + 1 + id_len {
                return Err(bad());
            }
            let mode = &rest[..sp];
            let name = String::from_utf8_lossy(&rest[sp + 1..nul]).into_owned();
            let oid: String = rest[nul + 1..nul + 1 + id_len]
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            rest = &rest[nul + 1 + id_len..];
            let kind = match mode {
                b"40000" => EntryKind::Tree,
                b"100644" | b"100755" => EntryKind::Blob,
                _ => continue,
            };
            entries.push(TreeEntry {
                name,
                kind,
                id: oid,
            });
        }
        Ok(entries)
    }

    fn blob(&mut self, id: &str) -> io::Result<Vec<u8>> {
        self.object(id, "blob")
    }
}

impl Drop for GitSource {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
