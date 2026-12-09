//! Where `bingle_cli` and `bingle_webserver` get the account's recovery phrase (issue #628).
//!
//! A process's arguments can be read by anything on the host that can list processes (`ps`,
//! `/proc/<pid>/cmdline`), so services should not pass the phrase as `--passphrase <text>`. The
//! phrase can come from, in order of precedence:
//!
//! 1. `--passphrase <text>`, for interactive use;
//! 2. `--passphrase-file <path>`, a file holding the phrase; with `--remove-passphrase-file` the
//!    binary deletes the file once it has read it, for a file written just for this start;
//! 3. the `BINGLE_PASSPHRASE` environment variable.
//!
//! [`resolve_passphrase_args`](crate::util::passphrase_source::resolve_passphrase_args) turns the second and third into an in-memory `--passphrase <text>`
//! argument, so every command's existing parser sees the phrase the same way, whichever source it
//! came from. [`take_passphrase_env`](crate::util::passphrase_source::take_passphrase_env) reads `BINGLE_PASSPHRASE` and removes it from the process
//! environment so child processes don't inherit it.
//!
//! Removing the variable only edits the C library's copy of the environment: on Linux,
//! `/proc/<pid>/environ` still shows the environment the process was started with, to the same
//! user and to root. A file read with `--remove-passphrase-file` leaves the phrase in neither the
//! arguments nor the environment, so the container start scripts use that.

use std::path::Path;

/// The environment variable that can hold the account's recovery phrase.
pub const PASSPHRASE_ENV: &str = "BINGLE_PASSPHRASE";

/// Read `BINGLE_PASSPHRASE` and remove it from the process environment, so child processes don't
/// inherit it. Returns `None` when it is unset, empty or not valid UTF-8 (it is removed in every
/// case).
///
/// # Safety
///
/// Removing an environment variable is unsound while another thread may read or write the
/// environment (see [`std::env::remove_var`]). Call this at the very start of `main`, before any
/// thread (an async runtime, a logger, a signal handler) has started.
pub unsafe fn take_passphrase_env() -> Option<String> {
    let value = std::env::var_os(PASSPHRASE_ENV)?;
    // SAFETY: the caller guarantees no other thread is running, so nothing else can be reading or
    // writing the environment while the variable is removed.
    unsafe { std::env::remove_var(PASSPHRASE_ENV) };
    value.into_string().ok().filter(|v| !v.trim().is_empty())
}

/// Resolve the phrase from `args` (`--passphrase`, `--passphrase-file`) or `env_value` (the
/// value [`take_passphrase_env`] returned), and return the arguments with the phrase, if any, as a
/// single `--passphrase <text>` pair.
///
/// - `--passphrase <text>` takes precedence: the arguments keep it, and the file and environment
///   value are ignored.
/// - Otherwise `--passphrase-file <path>` is read, and surrounding white space (such as the
///   trailing newline an editor adds) is trimmed. An unreadable or empty file is an error.
/// - Otherwise a non-empty `env_value` is used.
///
/// `--passphrase-file <path>` and `--remove-passphrase-file` are always taken out of the returned
/// arguments, so command parsers never see them. With `--remove-passphrase-file`, the file is
/// deleted once it has been read. When `--passphrase` wins, the file isn't read and is left as it
/// is: the binary only deletes a file it took the phrase from.
///
/// Error messages never include the phrase.
pub fn resolve_passphrase_args(
    args: Vec<String>,
    env_value: Option<String>,
) -> Result<Vec<String>, String> {
    let mut out = Vec::with_capacity(args.len() + 2);
    let mut have_passphrase = false;
    let mut file: Option<String> = None;
    let mut remove_file = false;

    let mut it = args.into_iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--passphrase" => {
                have_passphrase = true;
                out.push(arg);
                // keep the value with its flag, so the loop doesn't read it as a flag
                if let Some(value) = it.next() {
                    out.push(value);
                }
            }
            "--passphrase-file" => {
                let path = it
                    .next()
                    .ok_or("--passphrase-file requires a <path> value")?;
                if file.is_some() {
                    return Err("--passphrase-file given more than once".to_string());
                }
                file = Some(path);
            }
            "--remove-passphrase-file" => remove_file = true,
            _ => out.push(arg),
        }
    }

    if remove_file && file.is_none() {
        return Err("--remove-passphrase-file needs --passphrase-file <path>".to_string());
    }

    let resolved = if have_passphrase {
        Ok(None)
    } else if let Some(path) = file.as_deref() {
        read_passphrase_file(Path::new(path)).map(Some)
    } else {
        Ok(env_value.filter(|v| !v.trim().is_empty()))
    };

    if remove_file
        && !have_passphrase
        && let Some(path) = file.as_deref()
    {
        remove_passphrase_file(Path::new(path))?;
    }

    if let Some(phrase) = resolved? {
        out.push("--passphrase".to_string());
        out.push(phrase);
    }
    Ok(out)
}

/// Read the phrase from `path`, trimming surrounding white space.
fn read_passphrase_file(path: &Path) -> Result<String, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read --passphrase-file {}: {e}", path.display()))?;
    let phrase = text.trim();
    if phrase.is_empty() {
        return Err(format!("--passphrase-file {} is empty", path.display()));
    }
    Ok(phrase.to_string())
}

/// Delete the phrase file. A file that is already gone is not an error.
fn remove_passphrase_file(path: &Path) -> Result<(), String> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!(
            "cannot remove --passphrase-file {}: {e}",
            path.display()
        )),
    }
}
