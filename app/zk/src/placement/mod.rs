mod lookup;
mod native;
mod rpc;

use serde::{Deserialize, Serialize};
use std::{io, path::PathBuf, time::Duration};
use tokio::{
    signal::unix::{SignalKind, signal},
    time::{sleep, timeout},
};
use winstate::{
    live::Status,
    umbriel::{DesktopWatch, Umbriel},
};

use crate::umbriel_ipc::{Native, SocketId};

pub(crate) use lookup::Direction;
use lookup::{Anchor, Placement, lookup};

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
    let watch = DesktopWatch::open(&native.path)
        .await
        .map_err(io::Error::other)?;
    native.check()?;
    let source = watch.source();
    let server = rpc::Server::bind(&path)?;
    let answer = |q: Question| {
        if q.compositor != native.id {
            return Err(io::Error::other(
                "oracle is watching a different Umbriel socket",
            ));
        }
        native.check()?;
        let cut = source.current();
        let desktop = cut.desktop().ok_or_else(|| {
            let reason = match (cut.windows(), cut.workspaces()) {
                (Status::Stale { cause, .. }, _) | (_, Status::Stale { cause, .. }) => {
                    cause.to_string()
                }
                _ => format!("waiting for windows and workspaces ({:?})", cut.phase()),
            };
            io::Error::other(format!("layout unavailable: {reason}"))
        })?;
        lookup(desktop, &q.anchor, |id| {
            cut.window_key(id).map(|key| key.first_seen)
        })
    };
    let result = tokio::select! {
        result = server.serve(answer) => result,
        stop = tokio::signal::ctrl_c() => stop,
        _ = term.recv() => Ok(()),
    };
    watch.shutdown().await?;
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
                let (path, anchor) = (native.path.clone(), anchor.clone());
                tokio::task::spawn_blocking(move || {
                    let backend = Umbriel::new(path).map_err(io::Error::other)?;
                    let desktop = backend.read_desktop().map_err(io::Error::other)?;
                    lookup(&desktop, &anchor, |_| None)
                })
                .await?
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
                        "focus, layout or window lifetime changed unexpectedly",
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
