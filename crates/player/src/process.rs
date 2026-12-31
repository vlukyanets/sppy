//! A player's process: how it is started, watched and ended, the same for every backend.

use std::io::ErrorKind;
use std::path::Path;
use std::process::Stdio;

use tokio::process::{Child, Command};
use tokio::sync::oneshot;

use crate::{PlayerError, PlayerResult};

/// A command for `program` that shares no input or output with sppy.
pub(crate) fn command(program: &Path) -> Command {
    let mut command = Command::new(program);
    command
        .envs(crate::proxy::exception())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    command
}

/// Start `player`; `path` is where the user has it, for the error when it is not there.
pub(crate) fn spawn(
    mut command: Command,
    player: &'static str,
    path: &Path,
) -> PlayerResult<Child> {
    command.spawn().map_err(|e| match e.kind() {
        ErrorKind::NotFound => {
            PlayerError::NotInstalled { player, path: path.display().to_string() }
        }
        _ => {
            let program = Path::new(command.as_std().get_program()).display();
            PlayerError::Launch(format!("{program}: {e}"))
        }
    })
}

/// Tell `exited` the exit code once the process has ended. Dropping what this returns kills
/// the process, which then has no code.
pub(crate) fn watch(
    mut child: Child,
    exited: impl FnOnce(Option<i32>) + Send + 'static,
) -> oneshot::Sender<()> {
    let (kill, killed) = oneshot::channel();
    tokio::spawn(async move {
        let code = tokio::select! {
            status = child.wait() => status.ok().and_then(|s| s.code()),
            _ = killed => {
                let _ = child.kill().await;
                None
            }
        };
        exited(code);
    });
    kill
}
