mod lookup;
mod native;
mod rpc;

use serde::{Deserialize, Serialize};
use std::{io, path::PathBuf, time::Duration};
use tokio::{
    signal::unix::{SignalKind, signal},
    sync::oneshot,
    time::{sleep, timeout},
};
use winstate_umbriel::{
    model::{Selection, read_core},
    reactive::{UmbrielReactiveDriver, UmbrielReactiveOptions},
};

use crate::umbriel_ipc::{Native, SocketId};

pub(crate) use lookup::Direction;
use lookup::{Anchor, Placement, lookup};

const PLACE_SELECTION: Selection = Selection {
    windows: true,
    workspaces: true,
    outputs: false,
    layout_state: false,
};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PlaceConfig {
    pub direction: Direction,
}

#[derive(Debug, clap::Args)]
pub struct OracleCommand {
    /// Native Umbriel socket (otherwise use Umbriel discovery).
    #[arg(long)]
    socket: Option<PathBuf>,
    /// Lookup socket in a private directory (default: $XDG_RUNTIME_DIR/zk-oracle.sock).
    #[arg(long)]
    oracle_socket: Option<PathBuf>,
}

#[derive(Debug, clap::Args)]
pub struct PlaceCommand {
    /// Exact native window ID to place beside (see `umbriel windows --json`).
    #[arg(
        required_unless_present = "title",
        conflicts_with = "title",
        value_name = "ANCHOR_ID"
    )]
    anchor: Option<String>,
    /// Instead select one window by its exact, case-sensitive title.
    #[arg(long)]
    title: Option<String>,
    /// Also match the exact application ID when selecting by title.
    #[arg(long, requires = "title")]
    app_id: Option<String>,
    /// Which side of the anchor row (default: below).
    #[arg(long, value_enum)]
    direction: Option<Direction>,
    /// Perform the lookup in this process, with no resident daemon.
    #[arg(long, conflicts_with = "oracle_socket")]
    oneshot: bool,
    /// Print the resolved pair and first step without sending any actions.
    #[arg(long)]
    dry_run: bool,
    #[command(flatten)]
    endpoints: OracleCommand,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Question {
    compositor: SocketId,
    anchor: Anchor,
}

fn rpc_path(path: Option<PathBuf>) -> io::Result<PathBuf> {
    path.map_or_else(rpc::default_path, Ok)
}

pub async fn serve(cmd: OracleCommand) -> io::Result<()> {
    let native = Native::open(cmd.socket)?;
    let path = rpc_path(cmd.oracle_socket)?;
    let mut term = signal(SignalKind::terminate())?;
    let mut driver = UmbrielReactiveDriver::open(
        &native.path,
        UmbrielReactiveOptions {
            selection: PLACE_SELECTION,
            ..Default::default()
        },
    )
    .await
    .map_err(io::Error::other)?;
    native.check()?;
    let collector = driver.collector().clone();
    let source = driver.source_id();
    let (stop_tx, mut stop_rx) = oneshot::channel::<()>();
    // Drive this single non-reconnecting watch. Family-scoped decode rejections
    // stay connected and recover on the next valid frame; stream disconnects
    // emit a Gap (serving `layout unavailable`) without opening a second socket.
    let driver_task = tokio::spawn(async move {
        loop {
            if !driver.is_connected() {
                let _ = (&mut stop_rx).await;
                break;
            }
            tokio::select! {
                biased;
                _ = &mut stop_rx => break,
                step = driver.step() => {
                    if step.is_err() {
                        let _ = (&mut stop_rx).await;
                        break;
                    }
                }
            }
        }
        let _ = driver.close().await;
    });
    let server = rpc::Server::bind(&path)?;
    let answer = |q: Question| {
        if q.compositor != native.id {
            return Err(io::Error::other(
                "oracle is watching a different Umbriel socket",
            ));
        }
        native.check()?;
        let cut = collector.cut();
        lookup(cut.view(source), &q.anchor)
    };
    let result = tokio::select! {
        result = server.serve(answer) => result,
        stop = tokio::signal::ctrl_c() => stop,
        _ = term.recv() => Ok(()),
    };
    let _ = stop_tx.send(());
    let _ = driver_task.await;
    result
}

enum Oracle {
    Local,
    Resident(rpc::Client),
}

impl Oracle {
    async fn ask(&self, native: &Native, anchor: &Anchor) -> io::Result<Placement> {
        native.check()?;
        match self {
            Self::Resident(client) => {
                client
                    .ask(&Question {
                        compositor: native.id,
                        anchor: anchor.clone(),
                    })
                    .await
            }
            Self::Local => {
                let endpoint = zk_umbriel::Endpoint::new(&native.path);
                let core = read_core(&endpoint, PLACE_SELECTION)
                    .await
                    .map_err(io::Error::other)?;
                lookup(core.view(), anchor)
            }
        }
    }
}

pub async fn place(cmd: PlaceCommand) -> io::Result<()> {
    let dir = match cmd.direction {
        Some(direction) => direction,
        None => {
            crate::config::Config::load(None, None)
                .map_err(|e| io::Error::other(e.to_string()))?
                .place
                .direction
        }
    };
    let selector = match (cmd.anchor, cmd.title) {
        (Some(id), None) => Anchor::Id(id),
        (None, Some(title)) => Anchor::Title {
            title,
            app_id: cmd.app_id,
        },
        _ => unreachable!("clap requires exactly one selector"),
    };
    let native = Native::open(cmd.endpoints.socket)?;
    let oracle = if cmd.oneshot {
        Oracle::Local
    } else {
        let path = rpc_path(cmd.endpoints.oracle_socket)?;
        Oracle::Resident(rpc::Client::connect(&path).map_err(|e| {
            io::Error::new(
                e.kind(),
                format!(
                    "connecting to {}: {e}; start `zk oracle` or use --oneshot",
                    path.display()
                ),
            )
        })?)
    };
    let mut p = oracle.ask(&native, &selector).await?;
    let anchor_id = Anchor::Id(p.anchor.id.clone()); // Never re-select by name mid-move.
    let mut actions = 0;
    while let Some(step) = p.next(dir) {
        if cmd.dry_run {
            break;
        }
        if actions == 128 {
            return Err(io::Error::other(
                "stopped at the 128-action placement limit; inspect current layout",
            ));
        }
        native.apply(&p, step).await.map_err(|e| {
            io::Error::other(format!(
                "placement stopped after {actions} verified actions: {e}"
            ))
        })?;
        let observed = timeout(Duration::from_secs(2), async {
            loop {
                let after = oracle.ask(&native, &anchor_id).await?;
                if p.accepts(step, &after) {
                    return Ok(after);
                }
                if after != p {
                    return Err(io::Error::other(
                        "focus, layout, window or workspace lifetime changed unexpectedly",
                    ));
                }
                sleep(Duration::from_millis(20)).await; // Re-read only; never resend a step.
            }
        })
        .await
        .unwrap_or_else(|_| {
            Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "layout did not confirm the acknowledged action",
            ))
        });
        p = observed.map_err(|e| {
            io::Error::other(format!(
                "placement stopped after {actions} verified actions; {step:?} acknowledged but not verified: {e}"
            ))
        })?;
        actions += 1;
    }
    let status = if cmd.dry_run {
        "preview"
    } else if actions == 0 {
        // A healthy watch can still be one event behind. Don't report a
        // cached no-op as successful placement if the operands moved.
        native.confirm_strip(&p).await?;
        "already_placed"
    } else {
        "placed"
    };
    println!(
        "{}",
        serde_json::json!({"status":status, "source":p.source, "anchor":p.anchor, "direction":dir, "next":p.next(dir), "actions":actions})
    );
    Ok(())
}
