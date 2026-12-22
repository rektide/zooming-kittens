//! Workspace moves planned from the workspace family alone, powered by
//! `winstate-umbriel` one-shot reads and `winstate-query::zk`.
use std::{
    io,
    num::{NonZeroIsize, NonZeroUsize},
    path::PathBuf,
    str::FromStr,
};

use clap::{ArgGroup, Args, Subcommand};
use serde::Serialize;
use serde_json::{Value, json};
use winstate_model::WorkspaceId;
use winstate_query::zk::{RowPlan, RowSelector, RowsError, RowsSnapshot, ZkRow, rows_plan, rows_snapshot};
use winstate_umbriel::model::read_workspaces_core;

use crate::umbriel_ipc::Native;

#[derive(Debug, Args)]
#[command(
    arg_required_else_help = true,
    subcommand_precedence_over_arg = true,
    subcommand_negates_reqs = true,
    group(ArgGroup::new("move_intent").args(["selectors", "count", "dry_run"]).multiple(true).required(true))
)]
pub(crate) struct RowsCommand {
    /// Native Umbriel socket (otherwise use Umbriel discovery).
    #[arg(long, global = true)]
    socket: Option<PathBuf>,
    #[command(flatten)]
    implicit_move: MoveArgs,
    #[command(subcommand)]
    operation: Option<Operation>,
}

#[derive(Debug, Subcommand)]
enum Operation {
    /// List workspaces, sorted by output and row position, as JSON.
    List,
    /// Move the selected workspace(s) within their own output stacks.
    Move(MoveArgs),
}

#[derive(Debug, Args)]
struct MoveArgs {
    /// One-based row number, `u:ID` (exact ID across outputs or `:suffix` on the preferred output),
    /// or `id:ID` (unambiguous exact workspace ID). Omit rows to move the focused workspace.
    #[arg(value_name = "ROW")]
    selectors: Vec<Selector>,
    /// Signed slots: negative moves up; positive moves down, stopping at the bottom (default: 1).
    #[arg(short = 'n', long = "count", allow_negative_numbers = true, value_name = "SLOTS")]
    count: Option<NonZeroIsize>,
    /// Preview the swaps without switching or moving workspaces.
    #[arg(long)]
    dry_run: bool,
}

#[derive(Clone, Debug)]
enum Selector {
    Ordinal(NonZeroUsize),
    ExactId(String),
    Umbriel(String),
}

impl FromStr for Selector {
    type Err = &'static str;

    fn from_str(arg: &str) -> Result<Self, Self::Err> {
        if let Some(id) = arg.strip_prefix("id:") {
            if !id.is_empty() {
                Ok(Self::ExactId(id.into()))
            } else {
                Err("expected an exact workspace ID after id:")
            }
        } else if let Some(id) = arg.strip_prefix("u:") {
            if !id.is_empty() {
                Ok(Self::Umbriel(id.into()))
            } else {
                Err("expected an Umbriel ID such as u:ws-1, u:16, or u:DP-3:16")
            }
        } else if arg.bytes().all(|b| b.is_ascii_digit()) {
            arg.parse().map(Self::Ordinal).map_err(|_| "row numbers must be positive, one-based integers")
        } else {
            Err("expected a one-based row number, an Umbriel ID prefixed with u:, or an exact ID prefixed with id:")
        }
    }
}

impl Selector {
    fn to_query(&self) -> RowSelector {
        match self {
            Self::Ordinal(n) => RowSelector::Ordinal(n.get()),
            Self::ExactId(id) => RowSelector::WorkspaceId(WorkspaceId::from(id.as_str())),
            Self::Umbriel(token) => RowSelector::UmbrielIdOrSuffix(token.clone()),
        }
    }
}

#[derive(Serialize)]
struct ListRow<'a> {
    id: &'a str,
    name: &'a str,
    output: &'a str,
    index: usize,
    active: bool,
    focused: bool,
    window_count: Option<u32>,
}

impl<'a> From<&'a ZkRow> for ListRow<'a> {
    fn from(row: &'a ZkRow) -> Self {
        Self {
            id: row.id.as_str(),
            name: row.name.as_str(),
            output: row.output.as_str(),
            index: row.index,
            active: row.active,
            focused: row.focused,
            window_count: row.window_count,
        }
    }
}

fn snapshot_matches(now: &RowsSnapshot, basis: &RowsSnapshot, ids: &[&str]) -> bool {
    now.rows.len() == ids.len()
        && now
            .rows
            .iter()
            .zip(&basis.rows)
            .zip(ids)
            .all(|((got, slot), id)| {
                got.id.as_str() == *id && got.output == slot.output && got.index == slot.index
            })
}

fn map_snapshot_error(err: RowsError) -> io::Error {
    match err {
        RowsError::MissingOutput(_) => io::Error::other("workspace has no output"),
        RowsError::NonContiguousIndices(output) => {
            io::Error::other(format!("non-contiguous or duplicate workspace indices on {:?}", output.as_str()))
        }
        RowsError::MultipleActiveOnOutput(_) => io::Error::other("multiple active workspaces on one output"),
        RowsError::InconsistentFocused(_) => io::Error::other("inconsistent focused workspace"),
        other => io::Error::other(other.to_string()),
    }
}

fn map_plan_error(basis: &RowsSnapshot, selectors: &[Selector], err: RowsError) -> io::Error {
    match err {
        RowsError::NoFocusedWorkspace => {
            if selectors.is_empty() {
                io::Error::other("no focused workspace; use a full Umbriel ID with u:")
            } else {
                io::Error::other("no preferred output; use a full Umbriel ID with u:")
            }
        }
        RowsError::DuplicateSelection(id) => {
            io::Error::other(format!("duplicate workspace ID {:?} in selection", id.as_str()))
        }
        RowsError::AmbiguousSuffix { suffix, output } => io::Error::other(format!(
            "ambiguous workspace ID suffix {suffix:?} on {:?}; use id:<exact-id> or u:<full-id>",
            output.as_str()
        )),
        RowsError::ConflictingSelector {
            token,
            exact_id,
            suffix_id,
            output,
        } => io::Error::other(format!(
            "conflicting workspace selector {token:?}: matches exact ID {:?} and suffix on {:?} ({:?}); use id:{} or id:{}",
            exact_id.as_str(),
            output.as_str(),
            suffix_id.as_str(),
            exact_id.as_str(),
            suffix_id.as_str(),
        )),
        RowsError::UnknownSelector => {
            let pref = basis
                .rows
                .iter()
                .find(|r| r.focused)
                .map(|r| r.output.as_str());
            for selector in selectors {
                match selector {
                    Selector::Ordinal(index) => {
                        if let Some(output) = pref
                            && !basis.rows.iter().any(|r| r.output.as_str() == output && r.index == index.get())
                        {
                            return io::Error::other(format!("no row {index} on {output:?}; see `zk rows list`"));
                        }
                    }
                    Selector::ExactId(id) => {
                        if !basis.rows.iter().any(|r| r.id.as_str() == id) {
                            return io::Error::other(format!("unknown Umbriel workspace ID {id:?}; see `zk rows list`"));
                        }
                    }
                    Selector::Umbriel(token) => {
                        let exact_exists = basis.rows.iter().any(|r| r.id.as_str() == token);
                        if !exact_exists {
                            if token.contains(':') {
                                return io::Error::other(format!(
                                    "unknown Umbriel workspace ID {token:?}; see `zk rows list`"
                                ));
                            }
                            if let Some(output) = pref
                                && !basis.rows.iter().any(|r| {
                                    r.output.as_str() == output
                                        && r.id
                                            .as_str()
                                            .rsplit_once(':')
                                            .is_some_and(|(_, s)| s == token)
                                })
                            {
                                return io::Error::other(format!(
                                    "unknown Umbriel workspace ID suffix {token:?} on {output:?} (and no exact ID match); see `zk rows list`"
                                ));
                            }
                        }
                    }
                }
            }
            io::Error::other("selector matched no row; see `zk rows list`")
        }
        other => map_snapshot_error(other),
    }
}

async fn read(native: &Native) -> io::Result<RowsSnapshot> {
    native.check()?;
    let endpoint = zk_umbriel::Endpoint::new(&native.path);
    let core = read_workspaces_core(&endpoint).await.map_err(io::Error::other)?;
    rows_snapshot(core.view()).map_err(map_snapshot_error)
}

#[derive(Serialize)]
struct Move<'a> {
    id: &'a str,
    output: &'a str,
    from: usize,
    to: usize,
}

async fn action(native: &Native, request: Value, label: &str) -> io::Result<()> {
    native
        .exchange::<()>(request)
        .await
        .map_err(|error| io::Error::other(format!("{label}: no successful native acknowledgement ({error})")))
}

async fn apply(native: &Native, basis: &RowsSnapshot, moves: &[winstate_query::zk::RowMove]) -> io::Result<()> {
    let mut order: Vec<&str> = basis.rows.iter().map(|r| r.id.as_str()).collect();
    let mut focused = basis.focused.as_ref().map(|id| id.as_str());
    let resolved: Vec<(usize, usize)> = moves
        .iter()
        .map(|m| {
            let from = basis
                .rows
                .iter()
                .position(|r| r.output == m.output && r.index == m.from_index)
                .expect("planned source slot belongs to basis");
            let to = basis
                .rows
                .iter()
                .position(|r| r.output == m.output && r.index == m.to_index)
                .expect("planned destination slot belongs to basis");
            (from, to)
        })
        .collect();
    let total: usize = resolved.iter().map(|&(from, to)| from.abs_diff(to)).sum();
    let mut done = 0;
    for &(from, to) in &resolved {
        let row = &basis.rows[from];
        let stop = |done: usize, error: io::Error| {
            io::Error::other(format!(
                "stopped at workspace {:?} after {done}/{total} verified swaps: {error}; inspect `zk rows list` before trying again",
                row.id.as_str()
            ))
        };
        if focused != Some(row.id.as_str()) {
            action(
                native,
                json!({"cmd":"action", "action":"workspace-switch", "workspace":row.index, "output":row.output.as_str()}),
                "workspace-switch",
            )
            .await
            .map_err(|error| stop(done, error))?;
            let now = read(native).await.map_err(|error| stop(done, error))?;
            if !snapshot_matches(&now, basis, &order) || now.focused.as_ref().map(|id| id.as_str()) != Some(row.id.as_str()) {
                return Err(stop(done, io::Error::other("switch did not leave the expected order and focus")));
            }
        }
        let up = to < from;
        let verb = if up { "workspace-move-up" } else { "workspace-move-down" };
        let mut slot = from;
        while slot != to {
            let next = if up { slot - 1 } else { slot + 1 };
            action(native, json!({"cmd":"action", "action":verb}), verb)
                .await
                .map_err(|error| stop(done, error))?;
            let now = read(native).await.map_err(|error| stop(done, error))?;
            if snapshot_matches(&now, basis, &order) {
                return Err(stop(
                    done,
                    io::Error::other("Umbriel acknowledged the action but did not move the row (possibly a reserved empty workspace)"),
                ));
            }
            order.swap(slot, next);
            if !snapshot_matches(&now, basis, &order) {
                return Err(stop(done, io::Error::other("observed order differs from the requested swap")));
            }
            done += 1;
            if now.focused.as_ref().map(|id| id.as_str()) != Some(row.id.as_str()) && done < total {
                return Err(stop(done, io::Error::other("focus changed")));
            }
            slot = next;
        }
        focused = Some(row.id.as_str());
    }
    Ok(())
}

fn print_json(value: impl Serialize) -> io::Result<()> {
    use io::Write;
    let mut out = io::stdout().lock();
    serde_json::to_writer_pretty(&mut out, &value)?;
    writeln!(out)
}

pub(crate) async fn run(cmd: RowsCommand) -> io::Result<()> {
    let implicit = cmd.implicit_move;
    if cmd.operation.is_some() && (!implicit.selectors.is_empty() || implicit.count.is_some() || implicit.dry_run) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "put move arguments after `zk rows move`, or omit `move` entirely",
        ));
    }
    let native = Native::open(cmd.socket)?;
    let basis = read(&native).await?;
    let args = match cmd.operation {
        Some(Operation::List) => {
            let rows: Vec<ListRow<'_>> = basis.rows.iter().map(ListRow::from).collect();
            return print_json(&rows);
        }
        Some(Operation::Move(args)) => args,
        None => implicit,
    };
    let query_selectors: Vec<RowSelector> = args.selectors.iter().map(Selector::to_query).collect();
    let distance = args.count.unwrap_or(NonZeroIsize::new(1).unwrap()).get();
    let planned = match rows_plan(&basis, &query_selectors, distance).map_err(|err| map_plan_error(&basis, &args.selectors, err))? {
        RowPlan::Boundary(row) => {
            return print_json(json!({"status":"boundary", "id":row.id.as_str(), "output":row.output.as_str()}));
        }
        RowPlan::Moves(moves) => moves,
    };
    if !args.dry_run {
        apply(&native, &basis, &planned).await?;
    }
    let moves: Vec<_> = planned
        .iter()
        .map(|m| Move {
            id: m.id.as_str(),
            output: m.output.as_str(),
            from: m.from_index,
            to: m.to_index,
        })
        .collect();
    print_json(json!({"status":if args.dry_run { "preview" } else { "moved" }, "moves":moves}))
}
