//! A copy of everything the gateway writes to stderr (its `event=` lines and its tracing) in daily files, so the
//! timing logs outlive the container: `docker compose up` recreates it and its own log goes with it.
//!
//! Set `ICTL_EVENT_LOG_DIR` to a directory (a mounted volume); files are `gateway-YYYY-MM-DD.log` (UTC) and are
//! kept [`KEEP_DAYS`] days. stderr is a pipe read by one thread that writes each line to the original stderr and to
//! the day's file. A file that can't be written is skipped; the original stderr always gets the line.
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

/// How many days of files are kept
pub const KEEP_DAYS: i64 = 14;

/// The original stderr (to put back) and the copying thread, for [`finish`]
#[cfg(unix)]
static RUNNING: std::sync::Mutex<Option<(i32, std::thread::JoinHandle<()>)>> = std::sync::Mutex::new(None);

/// Starts the copy (call it before other threads write to stderr)
#[cfg(unix)]
pub fn tee_stderr(dir: PathBuf) -> std::io::Result<()> {
    use std::os::fd::FromRawFd;
    std::fs::create_dir_all(&dir)?;
    let mut fds = [0; 2];
    // SAFETY: plain POSIX calls on descriptors this function owns; fd 2 is replaced by the pipe's write end
    // (dup2 is atomic for other threads' writes)
    let (read, original) = unsafe {
        if libc::pipe(fds.as_mut_ptr()) != 0 {
            return Err(std::io::Error::last_os_error());
        }
        let original = libc::dup(2);
        if original < 0 || libc::dup2(fds[1], 2) < 0 {
            let e = std::io::Error::last_os_error();
            libc::close(fds[0]);
            libc::close(fds[1]);
            if original >= 0 {
                libc::close(original);
            }
            return Err(e);
        }
        libc::close(fds[1]);
        (File::from_raw_fd(fds[0]), File::from_raw_fd(original))
    };
    // SAFETY: duplicates a descriptor this function owns
    let restore = unsafe { libc::dup(std::os::fd::AsRawFd::as_raw_fd(&original)) };
    let thread = std::thread::Builder::new().name("event-log".into()).spawn(move || copy(read, original, &dir))?;
    *RUNNING.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some((restore, thread));
    Ok(())
}

/// Before the process exits: puts the original stderr back and waits until the lines written so far are copied
/// (a startup error printed just before `exit` would be lost otherwise). Later writes go to the original only
#[cfg(unix)]
pub fn finish() {
    let Some((restore, thread)) = RUNNING.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take() else {
        return;
    };
    // SAFETY: fd 2 becomes the original again; the pipe's write end closes with it, so the thread reads to the end
    unsafe {
        if restore >= 0 {
            libc::dup2(restore, 2);
            libc::close(restore);
        }
    }
    let _ = thread.join();
}

#[cfg(not(unix))]
pub fn finish() {}

#[cfg(not(unix))]
pub fn tee_stderr(_dir: PathBuf) -> std::io::Result<()> {
    Err(std::io::Error::other("ICTL_EVENT_LOG_DIR is supported on Unix only"))
}

/// Each line from `input` to `original` and the day's file in `dir`, until `input` ends
fn copy(input: File, mut original: File, dir: &Path) {
    let mut input = BufReader::new(input);
    let mut line = Vec::new();
    let (mut day, mut file) = (String::new(), None::<File>);
    loop {
        line.clear();
        match input.read_until(b'\n', &mut line) {
            Ok(0) => return,
            Ok(_) => {}
            // interrupted reads are retried; anything else can't happen on a pipe we own
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return,
        }
        let _ = original.write_all(&line);
        let today = chrono::Utc::now().format("%Y-%m-%d").to_string();
        if today != day {
            day = today;
            file = OpenOptions::new().create(true).append(true).open(dir.join(format!("gateway-{day}.log"))).ok();
            prune(dir);
        }
        if let Some(f) = file.as_mut()
            && f.write_all(&line).is_err()
        {
            file = None;
        }
    }
}

/// Deletes the day files older than [`KEEP_DAYS`]
fn prune(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let oldest = (chrono::Utc::now() - chrono::Duration::days(KEEP_DAYS)).format("%Y-%m-%d").to_string();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(date) = name.to_str().and_then(|n| n.strip_prefix("gateway-")).and_then(|n| n.strip_suffix(".log"))
        else {
            continue;
        };
        if date.len() == 10 && date < oldest.as_str() {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_go_to_both_and_old_days_are_pruned() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("gateway-2000-01-01.log"), "old\n").unwrap();
        std::fs::write(dir.path().join("other.txt"), "keep\n").unwrap();
        let out = dir.path().join("stderr.txt");
        let input = dir.path().join("input.txt");
        std::fs::write(&input, "event=a\nevent=b\n").unwrap();
        copy(File::open(&input).unwrap(), File::create(&out).unwrap(), dir.path());
        assert_eq!(std::fs::read_to_string(&out).unwrap(), "event=a\nevent=b\n");
        let today = chrono::Utc::now().format("%Y-%m-%d").to_string();
        let day = std::fs::read_to_string(dir.path().join(format!("gateway-{today}.log"))).unwrap();
        assert_eq!(day, "event=a\nevent=b\n");
        assert!(!dir.path().join("gateway-2000-01-01.log").exists());
        assert!(dir.path().join("other.txt").exists());
    }
}
