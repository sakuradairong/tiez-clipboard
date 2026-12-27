//! Per-download Windows staging. The release policy and signature verifier
//! live in the host. This module only owns the files and directory leases.
use crate::managed_file::{self as managed, OwnedFile};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf, Prefix};
use windows::Win32::Storage::FileSystem::{
    DELETE, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE,
};

const INSTALLER: &str = "tiez-gpui-setup.exe";
fn invalid() -> io::Error { io::Error::from(io::ErrorKind::InvalidData) }

fn lease(path: &Path, remove: bool) -> io::Result<File> {
    let access = FILE_READ_ATTRIBUTES.0 | if remove { DELETE.0 } else { 0 };
    let handle = OpenOptions::new().access_mode(access)
        .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)?;
    if managed::is_reparse(&handle.metadata()?) || managed::opened_path(&handle)? != path {
        return Err(invalid());
    }
    Ok(handle)
}

pub struct Package {
    root: PathBuf,
    partial: Option<OwnedFile>,
    locked: Option<File>,
    identity: Option<u128>,
    directory: File,
    _parents: Vec<File>,
    keep: bool,
}

impl Package {
    pub fn create() -> io::Result<Self> {
        let temp = std::env::temp_dir();
        if !matches!(temp.components().next(), Some(Component::Prefix(p))
            if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))) {
            return Err(invalid());
        }
        let parent = managed::directory(&temp)?;
        let mut parents = Vec::new();
        let ancestors = parent.ancestors().take_while(|path| path.file_name().is_some()).collect::<Vec<_>>();
        for path in ancestors.into_iter().rev() { parents.push(lease(path, false)?); }
        if managed::directory(&temp)? != parent { return Err(invalid()); }
        let root = parent.join(format!("tiez-gpui-update-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root)?;
        let directory = lease(&root, true)?;
        let mut package = Self {
            root, partial: None, locked: None, identity: None,
            directory, _parents: parents, keep: false,
        };
        package.partial = Some(OwnedFile::create(&package.root, &package.root.join("package.partial"))?);
        Ok(package)
    }

    pub fn append(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.partial.as_mut().ok_or_else(invalid)?.file.write_all(bytes)
    }

    pub fn source(&self) -> io::Result<&File> {
        let file = self.locked.as_ref().or_else(|| self.partial.as_ref().map(|p| &p.file)).ok_or_else(invalid)?;
        managed::require_single_link(file)?;
        Ok(file)
    }

    /// Called after verifying the partial file. Reopen read-only, compare
    /// identity and verify its signature again on the retained read handle.
    pub fn seal(&mut self) -> io::Result<()> {
        self.source()?.sync_all()?;
        let id = managed::identity(self.source()?)?;
        self.partial.as_ref().ok_or_else(invalid)?.rename(INSTALLER.as_ref())?;
        self.identity = Some(id);
        drop(self.partial.take());
        let file = managed::open_image_source(&self.root, &self.root.join(INSTALLER))?;
        if managed::identity(&file)? != id { return Err(invalid()); }
        self.locked = Some(file);
        self.launch_path().map(|_| ())
    }

    pub fn launch_path(&self) -> io::Result<PathBuf> {
        let file = self.locked.as_ref().ok_or_else(invalid)?;
        let path = self.root.join(INSTALLER);
        managed::require_single_link(file)?;
        if self.identity != Some(managed::identity(file)?) || managed::opened_path(file)? != path
            || managed::directory(&self.root)? != self.root || managed::opened_path(&self.directory)? != self.root {
            return Err(invalid());
        }
        // Refuse extra files in the installer's DLL search directory.
        let mut listing = fs::read_dir(&self.root)?;
        if listing.next().transpose()?.is_none_or(|e| e.path() != path) || listing.next().is_some() {
            return Err(invalid());
        }
        Ok(path)
    }

    pub fn retain_after_launch(mut self) { self.keep = true; }
}

impl Drop for Package {
    fn drop(&mut self) {
        if self.keep { return; }
        if let Some(partial) = self.partial.take() { let _ = partial.delete(); }
        drop(self.locked.take());
        if let Some(id) = self.identity {
            let _ = managed::remove_identical(&self.root, &self.root.join(INSTALLER), id);
        }
        // Never recurse or remove an unexpected file introduced by another process.
        let _ = managed::mark_deletion(&self.directory);
    }
}
