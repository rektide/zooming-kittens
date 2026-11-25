//! Workspace moves planned from the workspace family alone.
use std::{
    collections::BTreeSet,
    io,
    num::{NonZeroIsize, NonZeroUsize},
    path::PathBuf,
    str::FromStr,
};

use clap::{ArgGroup, Args, Subcommand};
use serde::Serialize;
use serde_json::{Value, json, value::RawValue};
use winstate::{
    inventory::prelude::{Catalog, WorkspaceFacts},
    umbriel::wire_workspaces,
};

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
    /// One-based row number or `u:ID` on the preferred output; `u:DP-3:16` for an exact Umbriel ID.
    /// Omit rows to move the focused workspace.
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
    UmbrielSuffix(String),
    UmbrielId(String),
}

impl FromStr for Selector {
    type Err = &'static str;

    fn from_str(arg: &str) -> Result<Self, Self::Err> {
        if let Some(id) = arg.strip_prefix("u:") {
            match id.rsplit_once(':') {
                Some((prefix, suffix)) if !prefix.is_empty() && !suffix.is_empty() => Ok(Self::UmbrielId(id.into())),
                None if !id.is_empty() => Ok(Self::UmbrielSuffix(id.into())),
                _ => Err("expected an Umbriel ID such as u:16 or u:DP-3:16"),
            }
        } else if arg.bytes().all(|b| b.is_ascii_digit()) {
            arg.parse().map(Self::Ordinal).map_err(|_| "row numbers must be positive, one-based integers")
        } else {
            Err("expected a one-based row number or an Umbriel ID prefixed with u:")
        }
    }
}

#[derive(Serialize)]
struct Row {
    id: String,
    name: String,
    output: String,
    index: usize,
    active: bool,
    focused: bool,
    window_count: Option<u32>,
    #[serde(skip)]
    trailing_empty_candidate: bool,
}

struct Snapshot {
    rows: Vec<Row>,
    focused: Option<String>,
}

impl Snapshot {
    fn checked(mut rows: Vec<Row>) -> io::Result<Self> {
        rows.sort_unstable_by(|a, b| (&a.output, a.index).cmp(&(&b.output, b.index)));
        let mut focused = None;
        let mut expected = 1;
        let mut active = false;
        let mut output = "";
        for row in &rows {
            if row.output.is_empty() {
                return Err(io::Error::other("workspace has no output"));
            }
            if row.output != output {
                output = &row.output;
                expected = 1;
                active = false;
            }
            if row.index != expected {
                return Err(io::Error::other(format!("non-contiguous or duplicate workspace indices on {output:?}")));
            }
            expected += 1;
            if row.active && std::mem::replace(&mut active, true) {
                return Err(io::Error::other("multiple active workspaces on one output"));
            }
            if row.focused && (!row.active || focused.replace(row.id.clone()).is_some()) {
                return Err(io::Error::other("inconsistent focused workspace"));
            }
        }
        Ok(Self { rows, focused })
    }

    fn order(&self) -> Vec<&str> {
        self.rows.iter().map(|r| r.id.as_str()).collect()
    }

    fn matches(&self, basis: &Self, ids: &[&str]) -> bool {
        self.rows.len() == ids.len()
            && self
                .rows
                .iter()
                .zip(&basis.rows)
                .zip(ids)
                .all(|((got, slot), id)| got.id == *id && got.output == slot.output && got.index == slot.index)
    }
}

async fn read(native: &Native) -> io::Result<Snapshot> {
    let payload: Box<RawValue> = native.exchange(json!({"cmd":"workspaces"})).await?;
    // Reuse WinState's stock workspace-family decoder without requesting the
    // windows family. See the consumer account for a public snapshot API ask.
    let catalog = wire_workspaces(payload.get().as_bytes(), |_| None).map_err(io::Error::other)?;
    Snapshot::checked(
        catalog
            .workspaces()
            .map(|row| Row {
                id: row.id().as_str().to_owned(),
                name: row.name().unwrap_or_default().to_owned(),
                output: row.output().unwrap_or_default().to_owned(),
                index: row.display_index(),
                active: row.is_active_on_output(),
                focused: row.is_focused(),
                window_count: row.native().window_count,
                trailing_empty_candidate: !row.native().named && !row.native().occupied,
            })
            .collect(),
    )
}

type MoveSlots = (usize, usize);

enum Plan<'a> {
    Boundary(&'a Row),
    Moves(Vec<MoveSlots>),
}

fn select(basis: &Snapshot, selectors: &[Selector]) -> io::Result<BTreeSet<usize>> {
    let focused = basis.rows.iter().position(|r| r.focused);
    if selectors.is_empty() {
        return focused
            .map(|slot| BTreeSet::from([slot]))
            .ok_or_else(|| io::Error::other("no focused workspace; use a full Umbriel ID with u:"));
    }
    let preferred_output = || {
        focused
            .map(|slot| basis.rows[slot].output.as_str())
            .ok_or_else(|| io::Error::other("no preferred output; use a full Umbriel ID with u:"))
    };
    let mut selected = BTreeSet::new();
    for selector in selectors {
        let slot = match selector {
            Selector::Ordinal(index) => {
                let output = preferred_output()?;
                basis
                    .rows
                    .iter()
                    .position(|r| r.output == output && r.index == index.get())
                    .ok_or_else(|| io::Error::other(format!("no row {index} on {output:?}; see `zk rows list`")))?
            }
            Selector::UmbrielId(id) => basis
                .rows
                .iter()
                .position(|r| r.id == *id)
                .ok_or_else(|| io::Error::other(format!("unknown Umbriel workspace ID {id:?}; see `zk rows list`")))?,
            Selector::UmbrielSuffix(id) => {
                let output = preferred_output()?;
                // IDs can retain their original prefix after an output transfer.
                let mut matches = basis
                    .rows
                    .iter()
                    .enumerate()
                    .filter(|(_, r)| r.output == output && r.id.rsplit_once(':').map_or(r.id.as_str(), |(_, suffix)| suffix) == id);
                let slot = matches
                    .next()
                    .map(|(i, _)| i)
                    .ok_or_else(|| io::Error::other(format!("unknown Umbriel workspace ID suffix {id:?} on {output:?}; see `zk rows list`")))?;
                if matches.next().is_some() {
                    return Err(io::Error::other(format!("ambiguous workspace ID suffix {id:?} on {output:?}; use u:<full-id>")));
                }
                slot
            }
        };
        if !selected.insert(slot) {
            return Err(io::Error::other(format!("duplicate workspace ID {:?} in selection", basis.rows[slot].id)));
        }
    }
    Ok(selected)
}

fn plan<'a>(basis: &'a Snapshot, selectors: &[Selector], distance: NonZeroIsize) -> io::Result<Plan<'a>> {
    let slots = select(basis, selectors)?;
    let mut moves = Vec::with_capacity(slots.len());
    if distance.get() > 0 {
        let bottommost = &basis.rows[*slots.last().expect("nonempty selection")];
        let mut output = "";
        let mut limit = 0;
        for from in slots.into_iter().rev() {
            let row = &basis.rows[from];
            if row.output != output {
                output = &row.output;
                limit = from + basis.rows[from..].partition_point(|r| r.output == output) - 1;
                // Stock refuses a final anonymous empty row in dynamic mode.
                // The workspace family cannot distinguish it from an empty
                // numbered static slot, so leave that row at the end.
                if basis.rows[limit].trailing_empty_candidate {
                    if from == limit {
                        limit = limit.saturating_sub(1);
                        continue;
                    }
                    limit -= 1;
                }
            }
            let to = from.saturating_add_signed(distance.get()).min(limit);
            if from != to {
                moves.push((from, to));
            }
            // Keep the next selected row ahead of this one's destination.
            limit = to.saturating_sub(1);
        }
        return Ok(if moves.is_empty() { Plan::Boundary(bottommost) } else { Plan::Moves(moves) });
    }
    for from in slots {
        let row = &basis.rows[from];
        let to = from
            .checked_add_signed(distance.get())
            .filter(|&n| basis.rows.get(n).is_some_and(|other| other.output == row.output));
        let Some(to) = to else {
            return Ok(Plan::Boundary(row));
        };
        moves.push((from, to));
    }
    Ok(Plan::Moves(moves))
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

async fn apply(native: &Native, basis: &Snapshot, moves: &[MoveSlots]) -> io::Result<()> {
    let mut order = basis.order();
    let mut focused = basis.focused.as_deref();
    let total: usize = moves.iter().map(|&(from, to)| from.abs_diff(to)).sum();
    let mut done = 0;
    for &(from, to) in moves {
        let row = &basis.rows[from];
        let stop = |done: usize, error: io::Error| {
            io::Error::other(format!(
                "stopped at workspace {:?} after {done}/{total} verified swaps: {error}; inspect `zk rows list` before trying again",
                row.id
            ))
        };
        if focused != Some(&row.id) {
            action(
                native,
                json!({"cmd":"action", "action":"workspace-switch", "workspace":row.index, "output":row.output}),
                "workspace-switch",
            )
            .await
            .map_err(|error| stop(done, error))?;
            let now = read(native).await.map_err(|error| stop(done, error))?;
            if !now.matches(basis, &order) || now.focused.as_deref() != Some(&row.id) {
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
            if now.matches(basis, &order) {
                return Err(stop(
                    done,
                    io::Error::other("Umbriel acknowledged the action but did not move the row (possibly a reserved empty workspace)"),
                ));
            }
            order.swap(slot, next);
            if !now.matches(basis, &order) {
                return Err(stop(done, io::Error::other("observed order differs from the requested swap")));
            }
            done += 1;
            if now.focused.as_deref() != Some(&row.id) && done < total {
                return Err(stop(done, io::Error::other("focus changed")));
            }
            slot = next;
        }
        focused = Some(&row.id);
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
        Some(Operation::List) => return print_json(&basis.rows),
        Some(Operation::Move(args)) => args,
        None => implicit,
    };
    let planned = match plan(&basis, &args.selectors, args.count.unwrap_or(NonZeroIsize::new(1).unwrap()))? {
        Plan::Boundary(row) => {
            return print_json(json!({"status":"boundary", "id":row.id, "output":row.output}));
        }
        Plan::Moves(moves) => moves,
    };
    if !args.dry_run {
        apply(&native, &basis, &planned).await?;
    }
    let moves: Vec<_> = planned
        .iter()
        .map(|&(from, to)| Move {
            id: &basis.rows[from].id,
            output: &basis.rows[from].output,
            from: basis.rows[from].index,
            to: basis.rows[to].index,
        })
        .collect();
    print_json(json!({"status":if args.dry_run { "preview" } else { "moved" }, "moves":moves}))
}
