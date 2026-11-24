//! One question over one borrowed WinState desktop. No sockets or actions.
use std::io;

use serde::{Deserialize, Serialize};
use winstate::{
    inventory::{Location, prelude::*},
    umbriel::{Desktop, DesktopWindowId, NativeWindow, WindowRow},
};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Anchor {
    Id(String),
    Title {
        title: String,
        app_id: Option<String>,
    },
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, clap::ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Direction {
    Above,
    #[default]
    Below,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(super) struct Slot {
    pub column: usize,
    pub row: usize,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(super) struct At<P> {
    pub id: String,
    // Publication-local lifetime; a one-shot census has no continuity evidence.
    pub first_seen: Option<u64>,
    pub workspace: String,
    pub slot: P,
}

impl<P> At<P> {
    fn new(w: &WindowRow, slot: P, first_seen: Option<u64>) -> io::Result<Self> {
        let ws = w
            .workspace_id()
            .ok_or_else(|| io::Error::other("window is outside a workspace"))?;
        Ok(Self {
            id: w.id().to_string(),
            workspace: ws.to_string(),
            first_seen,
            slot,
        })
    }

    pub fn same_window(&self, other: &Self) -> bool {
        self.id == other.id && self.first_seen == other.first_seen
    }
}

/// The answer is placement evidence, never arbitrary command text. Only the
/// anchor's workspace strip travels to the client (IDs, not native rows).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(super) struct Placement {
    pub source: At<Option<Slot>>,
    pub anchor: At<Slot>,
    pub output: String,
    pub workspace_index: usize,
    pub columns: Vec<Vec<String>>,
}

pub(super) fn ordinary(w: &NativeWindow) -> bool {
    w.scratchpad.is_empty()
        && w.tabbed == Some(false)
        && w.tab_hidden == Some(false)
        && w.fullscreen == Some(false)
        && w.maximized == Some(false)
        && w.pinned == Some(false)
        && w.minimized == Some(false)
        && (!w.floating
            || w.parent
                .as_ref()
                .is_some_and(|parent| parent.as_str().is_empty()))
}

pub(super) fn lookup(
    desktop: &Desktop,
    selector: &Anchor,
    first_seen: impl Fn(&DesktopWindowId) -> Option<u64>,
) -> io::Result<Placement> {
    let source = desktop
        .active()
        .ok_or_else(|| io::Error::other("no active window"))?;
    let anchor = match selector {
        Anchor::Id(id) => desktop
            .window(&DesktopWindowId::new(id.as_str()))
            .ok_or_else(|| io::Error::other("anchor ID not found"))?,
        Anchor::Title { title, app_id } => {
            let mut matches = desktop.windows().filter(|w| {
                w.title() == Some(title)
                    && app_id.as_deref().is_none_or(|app| w.app_id() == Some(app))
            });
            let first = matches
                .next()
                .ok_or_else(|| io::Error::other("no window matches the anchor title"))?;
            if matches.next().is_some() {
                return Err(io::Error::other(
                    "ambiguous anchor title; qualify with --app-id or use a window ID",
                ));
            }
            first
        }
    };
    if source.id() == anchor.id() {
        return Err(io::Error::other("the anchor is the active window"));
    }

    let locate = |w: &WindowRow| -> io::Result<Option<Slot>> {
        let p = desktop
            .placement(w.id())
            .expect("row belongs to this census");
        match (ordinary(w.native()), w.is_floating(), p.location) {
            (true, false, Location::Slot(pos)) => Ok(Some(Slot {
                column: pos.column,
                row: pos.row,
            })),
            (true, true, Location::Floating) => Ok(None),
            _ => Err(io::Error::other(format!(
                "window {} has unsupported placement or presentation",
                w.id()
            ))),
        }
    };
    let source = At::new(source, locate(source)?, first_seen(source.id()))?;
    let anchor = At::new(
        anchor,
        locate(anchor)?
            .ok_or_else(|| io::Error::other("anchor is floating; choose a tiled window"))?,
        first_seen(anchor.id()),
    )?;
    let scope = |id: &str| {
        desktop
            .workspace_layout(&id.into())
            .map_err(io::Error::other)?
            .ok_or_else(|| io::Error::other("workspace missing from layout"))
    };
    if source.workspace != anchor.workspace {
        let from = scope(&source.workspace)?;
        if from.scrolling().map_err(io::Error::other)?.is_none() {
            return Err(io::Error::other("source workspace is not scrolling"));
        }
    }
    let dest = scope(&anchor.workspace)?;
    let strip = dest
        .scrolling()
        .map_err(io::Error::other)?
        .ok_or_else(|| io::Error::other("anchor workspace is not scrolling"))?;
    let mut columns = Vec::new();
    let mut previous_x = None;
    for col in strip.columns() {
        if col.index() != columns.len() {
            return Err(io::Error::other("cannot move through a sparse strip"));
        }
        let mut rows = Vec::new();
        let mut previous_y = None;
        for tile in col.tiles() {
            let w = tile.window().native();
            if tile.index() != rows.len() || w.floating || !ordinary(w) {
                return Err(io::Error::other(
                    "anchor strip contains a sparse row, tab group or unsupported tile",
                ));
            }
            // Stock doesn't expose the strip axis. Require positive horizontal
            // column order and vertical row order before interpreting 'below'.
            if rows.is_empty() {
                if previous_x.is_some_and(|x| w.x <= x) {
                    return Err(io::Error::other(
                        "anchor columns are not observably left-to-right",
                    ));
                }
                previous_x = Some(w.x);
            }
            if previous_y.is_some_and(|y| w.y <= y) {
                return Err(io::Error::other(
                    "anchor rows are not observably top-to-bottom",
                ));
            }
            previous_y = Some(w.y);
            rows.push(w.id.to_string());
        }
        columns.push(rows);
    }
    let ws = dest.workspace();
    Ok(Placement {
        source,
        anchor,
        columns,
        output: ws.native().output.clone(),
        workspace_index: ws.display_index(),
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Step {
    Transfer,
    Tile,
    ConsumeLeft,
    ConsumeRight,
    MoveUp,
    MoveDown,
}

impl Placement {
    pub fn next(&self, dir: Direction) -> Option<Step> {
        if self.source.workspace != self.anchor.workspace {
            return Some(Step::Transfer);
        }
        let Some(s) = self.source.slot else {
            return Some(Step::Tile);
        };
        let a = self.anchor.slot;
        if s.column < a.column {
            Some(Step::ConsumeRight)
        } else if s.column > a.column {
            Some(Step::ConsumeLeft)
        } else if (dir == Direction::Above && s.row.checked_add(1) == Some(a.row))
            || (dir == Direction::Below && a.row.checked_add(1) == Some(s.row))
        {
            None
        } else if s.row < a.row {
            Some(Step::MoveDown)
        } else {
            Some(Step::MoveUp)
        }
    }

    fn without_source(&self) -> Vec<Vec<&str>> {
        self.columns
            .iter()
            .map(|c| {
                c.iter()
                    .map(String::as_str)
                    .filter(|id| *id != self.source.id)
                    .collect::<Vec<_>>()
            })
            .filter(|c| !c.is_empty())
            .collect()
    }

    /// Confirm exactly one permitted transition before another relative action.
    /// Compare ordered IDs, not the old ordinal of a column that can collapse.
    pub fn accepts(&self, step: Step, after: &Self) -> bool {
        let s = &self.source;
        let new = &after.source;
        if !s.same_window(new)
            || !self.anchor.same_window(&after.anchor)
            || after.anchor.workspace != self.anchor.workspace
            || new.workspace != self.anchor.workspace
            || self.output != after.output
            || self.without_source() != after.without_source()
        {
            return false;
        }
        match step {
            Step::Transfer => return true,
            Step::Tile => return s.slot.is_none() && new.slot.is_some(),
            _ => {}
        }
        let (Some(s), Some(new)) = (s.slot, new.slot) else {
            return false;
        };
        match step {
            Step::MoveUp => s.column == new.column && new.row.checked_add(1) == Some(s.row),
            Step::MoveDown => s.column == new.column && s.row.checked_add(1) == Some(new.row),
            Step::ConsumeLeft | Step::ConsumeRight => {
                let neighbor = if step == Step::ConsumeLeft {
                    s.column.checked_sub(1)
                } else {
                    s.column.checked_add(1)
                };
                let witness = neighbor
                    .and_then(|i| self.columns.get(i))
                    .and_then(|c| c.first());
                witness.is_some_and(|id| {
                    after
                        .columns
                        .get(new.column)
                        .is_some_and(|col| col.contains(id))
                })
            }
            Step::Tile | Step::Transfer => unreachable!(),
        }
    }
}
