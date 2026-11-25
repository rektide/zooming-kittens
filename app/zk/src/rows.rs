//! One workspace-order step, planned from the workspace family alone.
use std::{collections::BTreeSet, io, path::PathBuf};

use clap::{Args, Subcommand};
use serde::Serialize;
use serde_json::{Value, json, value::RawValue};
use winstate::{
    inventory::prelude::{Catalog, WorkspaceFacts},
    umbriel::wire_workspaces,
};

use crate::umbriel_ipc::Native;

#[derive(Debug, Args)]
pub(crate) struct RowsCommand {
    /// Native Umbriel socket (otherwise use Umbriel discovery).
    #[arg(long, global = true)]
    socket: Option<PathBuf>,
    #[command(subcommand)]
    operation: Operation,
}

#[derive(Debug, Subcommand)]
enum Operation {
    /// List workspaces, sorted by output and row position, as JSON.
    List,
    /// Move the selected workspace(s) up by one position on their outputs.
    Up(MoveArgs),
    /// Move the selected workspace(s) down by one position on their outputs.
    Down(MoveArgs),
}

#[derive(Debug, Args)]
struct MoveArgs {
    /// Exact workspace IDs from `zk rows list`; omit to use the focused row.
    #[arg(value_name = "WORKSPACE_ID")]
    ids: Vec<String>,
    /// Preview the swaps without switching or moving workspaces.
    #[arg(long)]
    dry_run: bool,
}

#[derive(Clone, Copy)]
enum Direction {
    Up,
    Down,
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
            })
            .collect(),
    )
}

type Swap = (usize, usize);

enum Plan<'a> {
    Boundary(&'a Row),
    Swaps(Vec<Swap>),
}

fn plan<'a>(basis: &'a Snapshot, ids: &[String], dir: Direction) -> io::Result<Plan<'a>> {
    let selected = if ids.is_empty() {
        BTreeSet::from([basis
            .focused
            .as_deref()
            .ok_or_else(|| io::Error::other("no focused workspace; select an ID from `zk rows list`"))?])
    } else {
        let selected: BTreeSet<_> = ids.iter().map(String::as_str).collect();
        if selected.len() != ids.len() {
            return Err(io::Error::other("duplicate workspace ID in selection"));
        }
        selected
    };
    let mut slots: Vec<_> = basis.rows.iter().enumerate().filter(|(_, row)| selected.contains(row.id.as_str())).collect();
    if slots.len() != selected.len() {
        let found = slots.iter().map(|(_, r)| r.id.as_str()).collect();
        let unknown: Vec<_> = selected.difference(&found).collect();
        return Err(io::Error::other(format!("unknown workspace ID(s): {unknown:?}")));
    }
    // Move each selected row into the adjacent slot, starting at the leading
    // edge of the selection. Even a contiguous run advances each ID once.
    if matches!(dir, Direction::Down) {
        slots.reverse();
    }
    let mut swaps = Vec::with_capacity(slots.len());
    for (from, row) in slots {
        let to = match dir {
            Direction::Up => from.checked_sub(1),
            Direction::Down => Some(from + 1),
        }
        .filter(|&n| basis.rows.get(n).is_some_and(|other| other.output == row.output));
        let Some(to) = to else {
            return Ok(Plan::Boundary(row));
        };
        swaps.push((from, to));
    }
    Ok(Plan::Swaps(swaps))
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

async fn apply(native: &Native, basis: &Snapshot, steps: &[Swap], dir: Direction) -> io::Result<()> {
    let mut order = basis.order();
    let mut focused = basis.focused.clone();
    let verb = match dir {
        Direction::Up => "workspace-move-up",
        Direction::Down => "workspace-move-down",
    };
    for (done, &(from, to)) in steps.iter().enumerate() {
        let row = &basis.rows[from];
        let stop = |error: io::Error| {
            io::Error::other(format!(
                "stopped at workspace {:?} after {done}/{} verified swaps: {error}; inspect `zk rows list` before trying again",
                row.id,
                steps.len(),
            ))
        };
        if focused.as_deref() != Some(&row.id) {
            action(
                native,
                json!({"cmd":"action", "action":"workspace-switch", "workspace":row.index, "output":row.output}),
                "workspace-switch",
            )
            .await
            .map_err(stop)?;
            let now = read(native).await.map_err(stop)?;
            if !now.matches(basis, &order) || now.focused.as_deref() != Some(&row.id) {
                return Err(stop(io::Error::other("switch did not leave the expected order and focus")));
            }
        }
        action(native, json!({"cmd":"action", "action":verb}), verb).await.map_err(stop)?;
        let now = read(native).await.map_err(stop)?;
        if now.matches(basis, &order) {
            return Err(stop(io::Error::other(
                "Umbriel acknowledged the action but did not move the row (possibly a reserved empty workspace)",
            )));
        }
        order.swap(from, to);
        if !now.matches(basis, &order) {
            return Err(stop(io::Error::other("observed order differs from the requested swap")));
        }
        if now.focused.as_deref() != Some(&row.id) && done + 1 < steps.len() {
            return Err(io::Error::other(format!(
                "focus changed after {}/{} verified swaps; inspect `zk rows list` before trying again",
                done + 1,
                steps.len(),
            )));
        }
        focused = now.focused;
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
    let native = Native::open(cmd.socket)?;
    let basis = read(&native).await?;
    let (args, dir) = match cmd.operation {
        Operation::List => return print_json(&basis.rows),
        Operation::Up(args) => (args, Direction::Up),
        Operation::Down(args) => (args, Direction::Down),
    };
    let steps = match plan(&basis, &args.ids, dir)? {
        Plan::Boundary(row) => {
            return print_json(json!({"status":"boundary", "id":row.id, "output":row.output}));
        }
        Plan::Swaps(steps) => steps,
    };
    if !args.dry_run {
        apply(&native, &basis, &steps, dir).await?;
    }
    let moves: Vec<_> = steps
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
