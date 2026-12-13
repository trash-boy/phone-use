//! The CLI cwd stays fixed. Only transient inputs go in private request directories.
//! The service account and its path to the work root must be trusted; the directory
//! lock serializes cooperating bridges, not arbitrary writers running as that user.
use crate::Args;
use anyhow::{Result, ensure};
use std::{
    collections::HashMap,
    ffi::CString,
    fs::{self, File, Metadata},
    io::{self, BufRead, BufReader, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    rc::Rc,
};

const PREFIX: &str = ".phone-use-";
const OWNER: &str = ".owner";

fn identity(stat: &Metadata) -> (u64, u64) {
    (stat.dev(), stat.ino())
}

fn root_stat(path: &Path, lock: &File) -> Result<Metadata> {
    let stat = path.symlink_metadata()?;
    // SAFETY: geteuid takes no arguments and has no preconditions.
    ensure!(stat.is_dir() && stat.uid() == unsafe { libc::geteuid() } && stat.mode() & 0o022 == 0);
    ensure!(identity(&stat) == identity(&lock.metadata()?), "Work directory changed");
    Ok(stat)
}

fn open_dir(path: &Path) -> io::Result<File> {
    File::options().read(true).custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW).open(path)
}

fn private_file(stat: &Metadata, root: &Metadata) -> bool {
    stat.is_file()
        && stat.uid() == root.uid()
        && stat.dev() == root.dev()
        && stat.nlink() == 1
        && stat.mode() & 0o7777 == 0o600
}

fn temp_name(name: &str, prefix: &str, suffix: &str) -> bool {
    name.strip_prefix(prefix)
        .and_then(|s| s.strip_suffix(suffix))
        .is_some_and(|s| s.len() == 6 && s.bytes().all(|b| b.is_ascii_alphanumeric()))
}

fn image_name(name: &str) -> bool {
    let Some((number, ext)) = name.strip_prefix(['c', 'f']).and_then(|s| s.split_once('.')) else { return false };
    matches!(ext, "png" | "jpg" | "gif" | "webp") && !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit())
}

// Old releases never recorded ownership. Tolerate only their exact layout and
// permissions. Never delete, modify or reuse these paths, even when they match.
fn legacy(path: &Path, name: &str, stat: &Metadata, root: &Metadata) -> Result<bool> {
    if temp_name(name, ".system-", ".txt") {
        return Ok(private_file(stat, root));
    }
    if !temp_name(name, ".request-", "")
        || !stat.is_dir()
        || stat.uid() != root.uid()
        || stat.dev() != root.dev()
        || stat.mode() & 0o022 != 0
    {
        return Ok(false);
    }
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        if !entry.file_name().to_str().is_some_and(image_name) || !private_file(&entry.path().symlink_metadata()?, root)
        {
            return Ok(false);
        }
    }
    Ok(true)
}

pub fn prepare(path: &Path) -> Result<File> {
    ensure!(path.is_absolute(), "Work directory must be absolute");
    // Strip a trailing slash or `/.` so O_NOFOLLOW also covers those spellings.
    let path = path
        .parent()
        .zip(path.file_name())
        .map(|(parent, name)| parent.join(name))
        .ok_or_else(|| anyhow::anyhow!("Invalid work directory"))?;
    fs::DirBuilder::new().recursive(true).mode(0o700).create(&path)?;
    let lock = open_dir(&path)?;
    lock.try_lock()?;
    let root = root_stat(&path, &lock)?;
    let mut managed = Vec::new();
    let mut residue = false;
    for entry in fs::read_dir(&path)? {
        let path = entry?.path();
        let name = path.file_name().and_then(|s| s.to_str()).unwrap_or_default();
        if temp_name(name, PREFIX, "") {
            managed.push(path);
        } else {
            ensure!(legacy(&path, name, &path.symlink_metadata()?, &root)?, "Unexpected work directory contents");
            residue = true;
        }
    }
    for path in managed {
        cleanup(&path, &lock, None)?;
    }
    if residue {
        eprintln!("Legacy bridge inputs left untouched; review the work directory after stopping the bridge");
    }
    Ok(lock)
}

fn header(root: &Metadata, stage: &Metadata, owner: &Metadata) -> String {
    format!("phone-use-v1 {} {} {} {}", root.dev(), root.ino(), stage.ino(), owner.ino())
}

// Unlink only a basename relative to the pinned directory. A replacement
// symlink anywhere in the original path cannot redirect deletion elsewhere.
fn remove_entry(parent: &File, path: &Path, stat: &Metadata) -> Result<()> {
    let current = path.symlink_metadata()?;
    ensure!(identity(&current) == identity(stat) && (stat.is_dir() || current.nlink() == 1));
    let name = CString::new(path.file_name().unwrap().as_encoded_bytes())?;
    let flags = if stat.is_dir() { libc::AT_REMOVEDIR } else { 0 };
    // SAFETY: parent and the NUL-terminated basename live through the call.
    if unsafe { libc::unlinkat(parent.as_raw_fd(), name.as_ptr(), flags) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(())
}

/// Never recursively delete a subtree. Check every entry against its original
/// inode before unlinking anything. A recorded file may already be gone if
/// recovery itself was interrupted, so remove the owner record last.
fn cleanup(path: &Path, lock: &File, expected: Option<&File>) -> Result<()> {
    let root = &root_stat(path.parent().unwrap(), lock)?;
    let dir = open_dir(path)?;
    let stage = dir.metadata()?;
    ensure!(stage.dev() == root.dev() && stage.uid() == root.uid() && stage.mode() & 0o7777 == 0o700);
    let record = path.join(OWNER);
    let mut entries = fs::read_dir(path)?.peekable();
    if entries.peek().is_none() {
        // Crash before creating the record or just after unlinking it. No proof
        // of ownership remains, so do not remove even this empty directory.
        return Ok(());
    }
    let stat = record.symlink_metadata()?;
    ensure!(private_file(&stat, root) && stat.len() <= 32 * 1024 * 1024);
    if stat.len() == 0 {
        // Killed between create_new and writing the header. No inputs can have
        // been written yet; keep the unverified, empty record in place.
        for entry in entries {
            ensure!(entry?.file_name() == OWNER);
        }
        return Ok(());
    }
    if let Some(expected) = expected {
        ensure!(identity(&expected.metadata()?) == identity(&stat));
    }
    let owner = File::options().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(&record)?;
    ensure!(identity(&owner.metadata()?) == identity(&stat));
    let mut lines = BufReader::new(owner).lines();
    ensure!(lines.next().transpose()? == Some(header(root, &stage, &stat)));
    let mut manifest = HashMap::new();
    for line in lines {
        let line = line?;
        let (ino, name) = line.split_once(' ').ok_or_else(|| anyhow::anyhow!("Incomplete record"))?;
        ensure!(name == "system.txt" || image_name(name));
        ensure!(manifest.insert(name.to_owned(), ino.parse::<u64>()?).is_none());
    }
    let mut verified = Vec::new();
    let mut unfinished = false;
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        if name == OWNER {
            continue;
        }
        let file = entry.path();
        let stat = file.symlink_metadata()?;
        ensure!(private_file(&stat, root));
        let name = name.to_str().unwrap_or_default();
        match manifest.get(name) {
            Some(&ino) if ino == stat.ino() => verified.push((file, stat)),
            // Between creating a file and publishing its inode, it must still
            // be empty. Never unlink that unverified file or its directory.
            None if stat.len() == 0 && (name == "system.txt" || image_name(name)) => unfinished = true,
            _ => anyhow::bail!("Unexpected staged input"),
        }
    }
    for (file, stat) in verified {
        remove_entry(&dir, &file, &stat)?;
    }
    if !unfinished {
        // A reboot must not restore an input after its ownership record is gone.
        dir.sync_all()?;
        remove_entry(&dir, &record, &stat)?;
        remove_entry(lock, path, &stage)?;
    }
    Ok(())
}

pub struct RequestDir {
    path: PathBuf,
    owner: File,
    lock: Rc<File>,
}

impl Args {
    pub fn request_dir(&self) -> Result<RequestDir> {
        let lock = self.work_lock.as_ref().expect("prepared in server mode").clone();
        let root = root_stat(self.work(), &lock)?;
        let path = tempfile::Builder::new()
            .prefix(PREFIX)
            .rand_bytes(6)
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(self.work())?
            .keep();
        let mut owner = File::options().write(true).create_new(true).mode(0o600).open(path.join(OWNER))?;
        let header = header(&root, &path.symlink_metadata()?, &owner.metadata()?);
        owner.write_all(format!("{header}\n").as_bytes())?;
        owner.sync_all()?;
        open_dir(&path)?.sync_all()?;
        Ok(RequestDir { path, owner, lock })
    }
}

impl RequestDir {
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn create_file(&self, path: &Path) -> Result<File> {
        ensure!(path.parent() == Some(self.path()));
        let name = path.file_name().and_then(|s| s.to_str()).unwrap_or_default();
        ensure!(name == "system.txt" || image_name(name));
        let file = File::options().write(true).create_new(true).mode(0o600).open(path)?;
        // Record the file before the caller can put any private data in it.
        (&self.owner).write_all(format!("{} {name}\n", file.metadata()?.ino()).as_bytes())?;
        self.owner.sync_data()?;
        Ok(file)
    }
}

impl Drop for RequestDir {
    fn drop(&mut self) {
        if cleanup(&self.path, &self.lock, Some(&self.owner)).is_err() {
            eprintln!("Could not verify or remove bridge inputs; review the work directory");
        }
    }
}
