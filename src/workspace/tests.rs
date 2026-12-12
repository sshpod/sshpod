use std::{
    fmt::Write,
    thread,
    time::{Duration, Instant},
};

use anyhow::{Result, bail};

use super::*;
use crate::config::{LockError, TempDir};

const CHANGED: &str = "the configuration of workspace \"demo\" changed while sshpod was starting; run the command again";

fn config(workspaces: &str, default_provider: Option<&str>) -> Result<Config> {
    let default =
        default_provider.map_or_else(String::new, |name| format!("defaultProvider: {name}\n"));
    Ok(serde_saphyr::from_str(&format!(
        "{default}providers:\n  a:\n    type: local\n  b:\n    type: local\n{workspaces}"
    ))?)
}

fn bound_to(providers: &[&str]) -> Result<String> {
    let mut yaml = String::from("workspaces:\n  demo:\n    targets:\n");
    for provider in providers {
        write!(yaml, "      {provider}:\n        source: /src/demo\n")?;
    }
    Ok(yaml)
}

fn refused(snapshot: &Config, fresh: &Config, chosen: &str) -> bool {
    revalidate_up_provider(snapshot, fresh, "demo", chosen)
        .is_err_and(|error| error.to_string() == CHANGED)
}

/// Takes again a lock this test has just released, retrying while it is busy
/// for at most two seconds.
///
/// `flock` locks belong to the open file description. A child that another
/// test thread spawns while this test holds a lock inherits that description
/// and keeps it open until it execs (close-on-exec acts only at exec), so a
/// released lock can stay busy for a moment. A lock that was really leaked
/// never becomes free, so a leak still fails the test.
fn reacquire<T>(mut attempt: impl FnMut() -> Result<T>) -> Result<T> {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match attempt() {
            Err(error) if is_lock_busy(&error) && Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(10));
            }
            result => return result,
        }
    }
}

fn is_lock_busy(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        matches!(
            cause.downcast_ref(),
            Some(LockError::TargetBusy { .. } | LockError::ProviderBusy { .. })
        )
    })
}

#[test]
fn a_failed_provider_guard_releases_the_target_guard() -> Result<()> {
    let temp = TempDir::new()?;
    let store = Store::new(temp.path().join("config.yaml"));
    let deleting = store.lock_provider_exclusive("local")?;
    let Err(error) = TargetGuards::acquire(&store, "demo", "local") else {
        bail!("guarded a target of a provider being deleted");
    };
    assert_eq!(
        error.to_string(),
        "provider \"local\" is in use by another sshpod operation"
    );
    // The target lock taken first was released with the failure.
    drop(reacquire(|| store.lock_target("demo", "local"))?);
    drop(deleting);
    let _retry = reacquire(|| TargetGuards::acquire(&store, "demo", "local"))?;
    Ok(())
}

#[test]
fn an_unchanged_choice_is_accepted() -> Result<()> {
    let bound = config(&bound_to(&["a", "b"])?, None)?;
    revalidate_up_provider(&bound, &bound, "demo", "b")?;
    let new = config("", Some("a"))?;
    revalidate_up_provider(&new, &new, "demo", "a")?;
    // Unrelated changes leave a choice among the same candidates valid.
    let fresh = config(&bound_to(&["a", "b"])?, Some("c"))?;
    revalidate_up_provider(&bound, &fresh, "demo", "b")?;
    Ok(())
}

#[test]
fn refuses_a_workspace_created_elsewhere_while_starting() -> Result<()> {
    let snapshot = config("", Some("a"))?;
    assert!(refused(
        &snapshot,
        &config(&bound_to(&["b"])?, Some("a"))?,
        "a"
    ));
    Ok(())
}

#[test]
fn refuses_a_workspace_whose_targets_disappeared_while_starting() -> Result<()> {
    let snapshot = config(&bound_to(&["a"])?, None)?;
    assert!(refused(&snapshot, &config("", Some("a"))?, "a"));
    let fresh = config(&bound_to(&["b"])?, None)?;
    assert!(refused(&snapshot, &fresh, "a"));
    Ok(())
}

#[test]
fn refuses_a_choice_that_the_fresh_configuration_overrides() -> Result<()> {
    let snapshot = config(&bound_to(&["a", "b"])?, None)?;
    // A new default provider would now be chosen instead.
    assert!(refused(
        &snapshot,
        &config(&bound_to(&["a", "b"])?, Some("a"))?,
        "b"
    ));
    // A new workspace would now default to another provider.
    let new = config("", Some("a"))?;
    assert!(refused(&new, &config("", Some("b"))?, "a"));
    Ok(())
}
