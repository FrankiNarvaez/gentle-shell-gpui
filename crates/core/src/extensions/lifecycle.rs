//! How the host starts and stops extensions (docs/adr/0005-user-extensions.md,
//! Decision "Stopping is confirmed, never assumed").

use std::time::Duration;

/// How long a stopped extension's thread has to end before the host shows it
/// as not stopped. A thread can't be killed: one that hasn't ended isn't
/// started again and its files aren't deleted until it ends or the app
/// restarts.
pub const STOP_WAIT: Duration = Duration::from_secs(5);
