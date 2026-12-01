//! Client side of the `macrdpdisplay` helper (`display-host/macrdpdisplay.m`):
//! one helper process owns one virtual display. Replacing the display means
//! starting a fresh helper; dropping [`HostProcess`] removes the display.

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};

use super::host_proto::{parse_reply, HostReply};
use crate::sync_ext::LockExt;

/// Upper bound for one command. A create can wait up to 5 s for the previous
/// display to leave, 2-6 s for the mode, then up to 5 s for WindowServer to
/// settle, all after queueing behind another host's change.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(45);
/// How long `Drop` waits for the helper to remove its display before killing it.
/// The helper's removal is itself bounded: it takes the machine-wide lock, then
/// waits up to 5 s for the display to leave and up to 5 s for the arrangement to
/// settle. The old 10 s limit sat right at that budget, so 21 of 23 removals in
/// the log were killed; a kill frees the lock while WindowServer is still
/// reconfiguring, which is the overlap the lock exists to prevent. Both times a
/// replace-first removal was killed (2026-10-19 14:08, 2026-12-01 15:01), the
/// next host took ~20 s to create and never published a Retina mode again.
const QUIT_TIMEOUT: Duration = Duration::from_secs(20);
/// A host whose create starts this soon after a helper was killed, or during
/// whose create a helper was killed, is suspect.
const KILL_SHADOW: Duration = Duration::from_secs(15);
/// At most one replacement of a suspect host per this long, so a WindowServer
/// that stays slow cannot be driven into a create/destroy loop.
const SUSPECT_REPLACE_INTERVAL: Duration = Duration::from_secs(600);

static LAST_FORCED_KILL: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);
static LAST_SUSPECT_REPLACE: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);

/// Whether a host whose create started at `started` and took `took` was made
/// right after (or while) a helper was killed mid-removal. Create time alone is
/// no signal: a create whose Retina mode is not published normally takes ~12 s.
pub(super) fn created_under_stress(started: Instant, took: Duration) -> bool {
    let killed = *LAST_FORCED_KILL.lock_or_recover();
    stress_verdict(started, took, killed)
}

fn stress_verdict(started: Instant, took: Duration, last_kill: Option<Instant>) -> bool {
    last_kill.is_some_and(|k| k + KILL_SHADOW >= started && k <= started + took)
}

/// Claim the rate-limited right to replace a suspect host.
pub(super) fn take_suspect_replace_slot() -> bool {
    let mut last = LAST_SUSPECT_REPLACE.lock_or_recover();
    let now = Instant::now();
    if last.is_some_and(|t| now.duration_since(t) < SUSPECT_REPLACE_INTERVAL) {
        return false;
    }
    *last = Some(now);
    true
}

pub(super) struct HostProcess {
    child: Child,
    stdin: ChildStdin,
    replies: Receiver<String>,
    /// A command timed out or the helper died: a late reply would be read as the
    /// answer to the next command, so this host is never used again.
    broken: bool,
    /// Created while WindowServer was struggling (see `created_under_stress`).
    suspect: bool,
}

impl HostProcess {
    pub(super) fn spawn(name: &str) -> Result<Self> {
        let path = locate().ok_or_else(|| {
            anyhow!(
                "MACRDP_DISPLAY_HOST=1 needs the macrdpdisplay helper, which was not found \
                 (bundled in Contents/Resources, or set MACRDP_DISPLAY_HOST_HELPER)"
            )
        })?;
        let mut child = Command::new(&path)
            .arg(name)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("starting {}", path.display()))?;
        let stdin = child.stdin.take().context("helper stdin")?;
        let stdout = child.stdout.take().context("helper stdout")?;
        let stderr = child.stderr.take().context("helper stderr")?;
        let pid = child.id();

        let (tx, replies) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                tracing::info!(target: "macrdp::display_host", pid, "{line}");
            }
        });
        tracing::info!(pid, helper = %path.display(), "display host started");
        Ok(Self {
            child,
            stdin,
            replies,
            broken: false,
            suspect: false,
        })
    }

    pub(super) fn is_broken(&self) -> bool {
        self.broken
    }

    pub(super) fn mark_suspect(&mut self) {
        self.suspect = true;
    }

    /// Created while WindowServer was struggling; a mode it cannot reach may
    /// be reachable on a fresh host.
    pub(super) fn is_suspect(&self) -> bool {
        self.suspect
    }

    pub(super) fn command(&mut self, line: &str) -> Result<HostReply> {
        if self.broken {
            return Err(anyhow!("display host is no longer usable"));
        }
        self.broken = true;
        let reply = self.command_inner(line)?;
        self.broken = false;
        Ok(reply)
    }

    fn command_inner(&mut self, line: &str) -> Result<HostReply> {
        writeln!(self.stdin, "{line}")
            .and_then(|()| self.stdin.flush())
            .context("writing to the display host")?;
        match self.replies.recv_timeout(COMMAND_TIMEOUT) {
            Ok(reply) => Ok(parse_reply(&reply)),
            Err(mpsc::RecvTimeoutError::Timeout) => Err(anyhow!(
                "display host did not answer `{line}` within {}s",
                COMMAND_TIMEOUT.as_secs()
            )),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                Err(anyhow!("display host exited while handling `{line}`"))
            }
        }
    }
}

impl Drop for HostProcess {
    fn drop(&mut self) {
        let _ = writeln!(self.stdin, "quit").and_then(|()| self.stdin.flush());
        let deadline = Instant::now() + QUIT_TIMEOUT;
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                _ => break,
            }
        }
        tracing::warn!(
            pid = self.child.id(),
            "display host did not exit after quit; killing it"
        );
        *LAST_FORCED_KILL.lock_or_recover() = Some(Instant::now());
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub(super) fn helper_available() -> bool {
    locate().is_some()
}

fn locate() -> Option<PathBuf> {
    if let Some(p) = crate::tunables::var_os("MACRDP_DISPLAY_HOST_HELPER") {
        let p = PathBuf::from(p);
        if p.is_file() {
            return Some(p);
        }
    }
    let exe = std::env::current_exe().ok()?;
    if let Some(bundled) = exe
        .parent()
        .map(|macos_dir| macos_dir.join("../Resources/macrdpdisplay"))
    {
        if bundled.is_file() {
            return Some(bundled);
        }
    }
    exe.ancestors()
        .nth(3)
        .map(|root| root.join("target/display-host/macrdpdisplay"))
        .filter(|p| p.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_normal_create_is_not_suspect() {
        let t = Instant::now();
        assert!(!stress_verdict(t, Duration::from_millis(970), None));
    }

    #[test]
    fn a_slow_create_alone_is_not_suspect() {
        // A create whose Retina mode is not published takes ~12 s normally.
        let t = Instant::now();
        assert!(!stress_verdict(t, Duration::from_millis(12_204), None));
    }

    #[test]
    fn a_kill_after_the_create_does_not_count() {
        // Deferred swap: the old host is removed after the new one exists.
        let started = Instant::now();
        let kill = started + Duration::from_secs(22);
        assert!(!stress_verdict(started, Duration::from_millis(12_204), Some(kill)));
    }

    #[test]
    fn a_create_right_after_a_kill_is_suspect() {
        let kill = Instant::now();
        let started = kill + Duration::from_millis(10);
        assert!(stress_verdict(started, Duration::from_secs(1), Some(kill)));
    }

    #[test]
    fn a_kill_during_the_create_counts() {
        let started = Instant::now();
        let kill = started + Duration::from_millis(500);
        assert!(stress_verdict(started, Duration::from_secs(1), Some(kill)));
    }

    #[test]
    fn an_old_kill_does_not_count() {
        let kill = Instant::now();
        let started = kill + KILL_SHADOW + Duration::from_secs(1);
        assert!(!stress_verdict(started, Duration::from_secs(1), Some(kill)));
    }
}
