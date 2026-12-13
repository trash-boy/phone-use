//! Unix process groups shared by local agents and the host planning bridge.
use std::{io, process::ExitStatus};
use tokio::process::{Child, Command};

mod procgroup;
pub use procgroup::{GRACE, any_left, stop, stop_and_wait};

/// Spawn the command as the leader of a fresh process group. Explicit shutdown
/// and cancellation can then include subprocesses even if a pipe is still open.
pub fn spawn_group(command: &mut Command) -> io::Result<Child> {
    command.process_group(0).kill_on_drop(true).spawn()
}

/// A bridge process has no interactive shutdown phase. Reap the leader on
/// normal completion and close remaining descendants on every cancellation path.
#[derive(Debug)]
pub struct ProcessGroup {
    child: Child,
    pid: u32,
    armed: bool,
}

impl ProcessGroup {
    pub fn spawn(command: &mut Command) -> io::Result<Self> {
        let child = spawn_group(command)?;
        let pid = child
            .id()
            .filter(|p| (2..=i32::MAX as u32).contains(p))
            .ok_or_else(|| io::Error::other("missing process group"))?;
        Ok(Self { child, pid, armed: true })
    }

    pub fn id(&self) -> u32 {
        self.pid
    }

    /// For taking the piped stdio handles. Use the group methods for waiting.
    pub fn child_mut(&mut self) -> &mut Child {
        &mut self.child
    }

    fn terminate(&mut self) -> io::Result<()> {
        if !std::mem::take(&mut self.armed) {
            return Ok(());
        }
        // After wait(2) the leader is gone. Only signal a remaining group
        // immediately, never schedule a later retry against a reusable ID.
        if self.child.id().is_none() && !any_left(self.pid) {
            return Ok(());
        }
        // SAFETY: pid is the positive group leader assigned at spawn, never 0 or 1.
        if unsafe { libc::kill(-(self.pid as libc::pid_t), libc::SIGKILL) } == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ESRCH) { Ok(()) } else { Err(error) }
    }

    pub async fn kill_and_wait(&mut self) -> io::Result<()> {
        self.terminate()?;
        self.child.wait().await.map(|_| ())
    }

    pub async fn wait(&mut self) -> io::Result<ExitStatus> {
        let status = self.child.wait().await?;
        self.terminate()?;
        Ok(status)
    }

    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        let status = self.child.try_wait()?;
        if status.is_some() {
            self.terminate()?;
        }
        Ok(status)
    }
}

impl Drop for ProcessGroup {
    fn drop(&mut self) {
        // Synchronous even when the owning future is aborted during shutdown.
        // Tokio reaps the dropped Child. Never signal the numeric ID again.
        let _ = self.terminate();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::{io::AsyncReadExt, time::timeout};

    #[tokio::test]
    async fn a_reaped_leader_closes_descendant_pipes_and_disarms_cleanup() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "sleep 30 & exit 0"]).stdout(std::process::Stdio::piped());
        let mut group = ProcessGroup::spawn(&mut cmd).unwrap();
        let mut pipe = group.child_mut().stdout.take().unwrap();
        let status = group.wait().await.unwrap();
        assert!(status.success());
        assert!(!group.armed);
        assert_eq!(group.try_wait().unwrap(), Some(status));
        assert_eq!(timeout(Duration::from_secs(3), pipe.read_to_end(&mut Vec::new())).await.unwrap().unwrap(), 0);
        group.kill_and_wait().await.unwrap();
    }

    #[tokio::test]
    async fn cancelled_wait_keeps_the_group_owned_until_shutdown() {
        let mut group = ProcessGroup::spawn(Command::new("sleep").arg("30")).unwrap();
        assert!(timeout(Duration::from_millis(10), group.wait()).await.is_err());
        assert!(group.armed && any_left(group.id()));
        timeout(Duration::from_secs(3), group.kill_and_wait()).await.unwrap().unwrap();
        assert!(!group.armed && !any_left(group.id()));
    }
}
