//! Sandbox mode: nothing from the repository decides what runs or what is fetched (ADR 0073).
//!
//! The trust model (ADR 0059) withholds the exec-capable keys of an untrusted `poly.toml`. Sandbox mode
//! is its stricter companion for a CI job linting a stranger's contribution, a long-running host such as
//! `poly mcp`, or an embedding in a privileged process: it treats every repository as untrusted whatever
//! the trust store says, never starts a subprocess, never uses the network, refuses remote `extends`
//! bases and local ones outside the checkout, and bounds the run with operator caps a repository config
//! cannot loosen.
//!
//! Like [`crate::network`] and [`crate::trust`], the switch is process-wide: the front end sets it
//! ([`set_enabled`]) and the lower crates that spawn, fetch or size a run read it here, so there is one
//! answer per process.

use std::sync::atomic::{AtomicBool, Ordering};

use crate::DEFAULT_MAX_FILE_SIZE;

/// Environment variable that turns sandbox mode on.
pub const SANDBOX_ENV: &str = "POLY_SANDBOX";
/// Environment variable capping `[discovery] max_file_size`, in bytes.
pub const MAX_FILE_SIZE_ENV: &str = "POLY_MAX_FILE_SIZE";
/// Environment variable capping the worker threads of a run.
pub const JOBS_ENV: &str = "POLY_JOBS";

/// Reason recorded for a file whose tool engine did not run because sandbox mode starts no subprocess.
pub const SANDBOX_SKIP: &str = "sandbox";

static ENABLED: AtomicBool = AtomicBool::new(false);

/// Record that this process runs in sandbox mode (`--sandbox`). Sticky for the process: it only ever
/// turns the mode on, and `POLY_SANDBOX` still applies when this was never called.
pub fn set_enabled(value: bool) {
    if value {
        ENABLED.store(true, Ordering::Relaxed);
    }
}

/// Whether the process runs in sandbox mode: [`set_enabled`] was called with `true`, or `POLY_SANDBOX`
/// is set to anything but a falsey word.
#[must_use]
pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed) || env_flag(SANDBOX_ENV)
}

/// Whether `POLY_SANDBOX` asks for sandbox mode, for a front end that must also set the process switch.
#[must_use]
pub fn env_requests_sandbox() -> bool {
    env_flag(SANDBOX_ENV)
}

fn env_flag(name: &str) -> bool {
    std::env::var(name).is_ok_and(|value| crate::network::is_truthy(&value))
}

/// A positive integer from the environment variable `name`; `None` when it is unset, zero or not a number.
fn env_cap(name: &str) -> Option<u64> {
    std::env::var(name)
        .ok()?
        .trim()
        .parse::<u64>()
        .ok()
        .filter(|&value| value > 0)
}

/// The file size limit a run applies, given the config's `[discovery] max_file_size`.
///
/// `POLY_MAX_FILE_SIZE` bounds it from above, and a configured `0` (no limit) is replaced by the bound.
/// In sandbox mode the bound defaults to [`DEFAULT_MAX_FILE_SIZE`], so no repository config removes or
/// raises the limit above what the operator chose. Without either, the configured value stands.
#[must_use]
pub fn effective_max_file_size(configured: u64) -> u64 {
    let cap = env_cap(MAX_FILE_SIZE_ENV).or_else(|| enabled().then_some(DEFAULT_MAX_FILE_SIZE));
    match cap {
        None => configured,
        Some(cap) if configured == 0 => cap,
        Some(cap) => configured.min(cap),
    }
}

/// The worker count a run uses, given the requested `--jobs`.
///
/// `POLY_JOBS` bounds it from above; an unset or zero request (all logical cores) becomes the bound.
/// Without the variable the request stands.
#[must_use]
pub fn effective_jobs(requested: Option<usize>) -> Option<usize> {
    let Some(cap) = env_cap(JOBS_ENV).and_then(|cap| usize::try_from(cap).ok()) else {
        return requested;
    };
    Some(requested.filter(|&jobs| jobs > 0).map_or(cap, |jobs| jobs.min(cap)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Run `body` with `vars` set, serialised because the environment is process-wide.
    fn with_env<R>(vars: &[(&str, Option<&str>)], body: impl FnOnce() -> R) -> R {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _guard = LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let saved: Vec<_> = vars.iter().map(|(name, _)| (*name, std::env::var(name).ok())).collect();
        for (name, value) in vars {
            // SAFETY: the lock above serialises every test that touches these variables.
            unsafe {
                match value {
                    Some(value) => std::env::set_var(name, value),
                    None => std::env::remove_var(name),
                }
            }
        }
        let out = body();
        for (name, value) in saved {
            // SAFETY: as above.
            unsafe {
                match value {
                    Some(value) => std::env::set_var(name, value),
                    None => std::env::remove_var(name),
                }
            }
        }
        out
    }

    #[test]
    fn env_switch_turns_the_mode_on_only_for_truthy_values() {
        for (value, expected) in [("1", true), ("true", true), ("0", false), ("off", false), ("", false)] {
            let seen = with_env(&[(SANDBOX_ENV, Some(value))], enabled);
            assert_eq!(seen, expected, "POLY_SANDBOX={value:?}");
        }
        assert!(!with_env(&[(SANDBOX_ENV, None)], enabled));
    }

    #[test]
    fn configured_size_stands_without_a_cap_or_sandbox() {
        with_env(&[(SANDBOX_ENV, None), (MAX_FILE_SIZE_ENV, None)], || {
            assert_eq!(effective_max_file_size(0), 0);
            assert_eq!(effective_max_file_size(7), 7);
        });
    }

    #[test]
    fn sandbox_keeps_the_default_cap_against_a_loosening_config() {
        with_env(&[(SANDBOX_ENV, Some("1")), (MAX_FILE_SIZE_ENV, None)], || {
            assert_eq!(effective_max_file_size(0), DEFAULT_MAX_FILE_SIZE);
            assert_eq!(
                effective_max_file_size(DEFAULT_MAX_FILE_SIZE * 4),
                DEFAULT_MAX_FILE_SIZE
            );
            assert_eq!(effective_max_file_size(1024), 1024);
        });
    }

    #[test]
    fn the_environment_cap_wins_over_the_config_and_ignores_garbage() {
        with_env(&[(SANDBOX_ENV, None), (MAX_FILE_SIZE_ENV, Some("2048"))], || {
            assert_eq!(effective_max_file_size(0), 2048);
            assert_eq!(effective_max_file_size(1 << 20), 2048);
            assert_eq!(effective_max_file_size(100), 100);
        });
        for garbage in ["", "0", "-1", "lots"] {
            with_env(&[(SANDBOX_ENV, None), (MAX_FILE_SIZE_ENV, Some(garbage))], || {
                assert_eq!(effective_max_file_size(0), 0, "POLY_MAX_FILE_SIZE={garbage:?}");
            });
        }
    }

    #[test]
    fn jobs_are_bounded_by_the_environment_only_when_it_is_set() {
        with_env(&[(JOBS_ENV, None)], || {
            assert_eq!(effective_jobs(None), None);
            assert_eq!(effective_jobs(Some(16)), Some(16));
        });
        with_env(&[(JOBS_ENV, Some("4"))], || {
            assert_eq!(effective_jobs(None), Some(4));
            assert_eq!(effective_jobs(Some(0)), Some(4));
            assert_eq!(effective_jobs(Some(16)), Some(4));
            assert_eq!(effective_jobs(Some(2)), Some(2));
        });
    }
}
