//! Persisted when-done configuration; no action is executed by this module.
use dm_store::{Store, StoreError};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// A user-selected action. Command arguments are fixed configuration, never
/// interpolated from download metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum WhenDone {
    /// Do nothing (the default).
    #[default]
    None,
    /// Gracefully exit the desktop application.
    QuitApp,
    /// Suspend the computer.
    Sleep,
    /// Hibernate the computer.
    Hibernate,
    /// Shut down the computer.
    Shutdown,
    /// Run the exact executable and argument array configured by the user.
    RunCommand { program: PathBuf, args: Vec<String> },
}

const KEY: &str = "when_done";

/// Read the user setting, defaulting to no action if it has never been set.
/// Corrupt values are errors, not silently interpreted as an action.
pub fn get(store: &Store) -> Result<WhenDone, StoreError> {
    match store.get_setting(KEY)? {
        None => Ok(WhenDone::None),
        Some(value) => {
            let action = serde_json::from_str(&value)
                .map_err(|_| StoreError::Invalid("invalid persisted when_done setting".into()))?;
            validate(&action)?;
            Ok(action)
        }
    }
}

fn validate(value: &WhenDone) -> Result<(), StoreError> {
    if let WhenDone::RunCommand { program, args } = value {
        if !program.is_absolute()
            || program.to_string_lossy().contains('\0')
            || args.len() > 64
            || args
                .iter()
                .any(|arg| arg.contains('\0') || arg.len() > 4096)
        {
            return Err(StoreError::Invalid(
                "command requires an absolute executable path and at most 64 fixed arguments"
                    .into(),
            ));
        }
    }
    Ok(())
}

/// Persist exactly the user-supplied action and fixed argument vector.
pub fn set(store: &Store, value: &WhenDone) -> Result<(), StoreError> {
    validate(value)?;
    let value = serde_json::to_string(value)
        .map_err(|_| StoreError::Invalid("invalid when_done setting".into()))?;
    store.set_setting(KEY, &value)
}
