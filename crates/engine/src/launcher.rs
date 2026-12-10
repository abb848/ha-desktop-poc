//! Second launch of the app: hand the request to the running engine and exit.

use anyhow::{Result, bail};
use ipc::{EngineToUi, PROTOCOL_VERSION, Role, UiToEngine};
use tracing::info;

use crate::Args;

pub async fn run(args: Args) -> Result<()> {
    let (mut rx, mut tx) = ipc::split(ipc::connect().await?);
    tx.send(&UiToEngine::Hello {
        role: Role::Launcher,
        protocol_version: PROTOCOL_VERSION,
        pid: std::process::id(),
    })
    .await?;
    match rx.recv::<EngineToUi>().await? {
        Some(EngineToUi::Welcome { engine_pid, .. }) => {
            info!(engine_pid, "engine already running, forwarding request")
        }
        Some(EngineToUi::Rejected { reason }) => bail!("engine refused launcher: {reason}"),
        other => bail!("unexpected reply from engine: {other:?}"),
    }
    let request = if args.quit {
        UiToEngine::Quit
    } else if args.background {
        // Already running in the background: nothing to do.
        return Ok(());
    } else {
        UiToEngine::OpenMainWindow
    };
    tx.send(&request).await?;
    Ok(())
}
