//! What upstream asks Windows about processes and sessions.

use anyhow::Result;

/// Names the account that a journal's entries belong to.
pub(crate) fn own_sid() -> Result<String> {
    // SAFETY: a query without arguments that cannot fail.
    Ok(format!("uid:{}", unsafe { libc::getuid() }))
}
