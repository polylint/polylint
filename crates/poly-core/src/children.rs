//! Registry of live subprocess process groups, so an interrupt can kill them.
//!
//! Every group is recorded process-wide, for [`kill_all`], and also in the
//! [`RunControl`] of the run that started it, so stopping one run ([`kill_run`])
//! kills that run's groups and no others (ADR 0084).
//!
//! Tools run in their own process group (see [`crate::tool_run`]), which a
//! terminal's Ctrl-C no longer reaches; without this the interrupt handler would
//! exit while a tool kept running detached over scratch directories it just
//! deleted.

use std::collections::BTreeSet;
use std::sync::{Mutex, MutexGuard};

use poly_config::RunControl;

static LIVE: Mutex<BTreeSet<u32>> = Mutex::new(BTreeSet::new());

fn live() -> MutexGuard<'static, BTreeSet<u32>> {
    LIVE.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Record the process group led by `pid` as running, for the run pinned on this thread too.
pub(crate) fn register(pid: u32) {
    live().insert(pid);
    if let Some(control) = poly_config::run_context::pinned_control() {
        control.register_group(pid);
    }
}

/// Forget `pid`; call once its owner has waited for it.
pub(crate) fn unregister(pid: u32) {
    live().remove(&pid);
    if let Some(control) = poly_config::run_context::pinned_control() {
        control.unregister_group(pid);
    }
}

/// Kill the process groups `control`'s run started and no others. Best effort.
pub(crate) fn kill_run(control: &RunControl) {
    let taken = control.take_groups();
    let mut groups = live();
    for pid in taken {
        groups.remove(&pid);
        kill_group(pid);
    }
}

/// Kill every registered process group. Best effort, for the interrupt handler.
pub fn kill_all() {
    let taken = std::mem::take(&mut *live());
    for pid in taken {
        kill_group(pid);
    }
}

/// Kill the process group led by `pid` and the process itself.
pub(crate) fn kill_group(pid: u32) {
    #[cfg(unix)]
    if let Ok(pgid) = i32::try_from(pid) {
        // SAFETY: `kill` takes no memory operands. Tools lead their own process
        // group (`process_group(0)` at spawn), so `-pgid` signals only their tree.
        unsafe {
            libc::kill(-pgid, libc::SIGKILL);
            libc::kill(pgid, libc::SIGKILL);
        }
    }
    #[cfg(not(unix))]
    {
        let _ = std::process::Command::new("taskkill")
            .args(["/F", "/T", "/PID", &pid.to_string()])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::process::CommandExt;
    use std::os::unix::process::ExitStatusExt;

    #[test]
    fn killing_a_registered_group_ends_the_child_and_unregister_forgets_it() {
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .process_group(0)
            .spawn()
            .expect("spawn sleep");
        register(child.id());
        assert!(live().contains(&child.id()));
        kill_group(child.id());
        let status = child.wait().expect("wait");
        assert_eq!(status.signal(), Some(libc::SIGKILL));
        unregister(child.id());
        assert!(!live().contains(&child.id()));
    }

    #[test]
    fn killing_a_run_kills_its_groups_and_not_another_runs() {
        let spawn = || {
            std::process::Command::new("sleep")
                .arg("30")
                .process_group(0)
                .spawn()
                .expect("spawn sleep")
        };
        let (mut mine, mut theirs) = (spawn(), spawn());
        let (mine_control, theirs_control) = (RunControl::default(), RunControl::default());
        mine_control.register_group(mine.id());
        theirs_control.register_group(theirs.id());
        kill_run(&mine_control);
        assert_eq!(mine.wait().expect("wait").signal(), Some(libc::SIGKILL));
        assert!(
            theirs.try_wait().expect("try_wait").is_none(),
            "the other run's group lives"
        );
        kill_run(&theirs_control);
        assert_eq!(theirs.wait().expect("wait").signal(), Some(libc::SIGKILL));
    }
}
