//! One question over one borrowed WinState [`DesktopView`]. No sockets or actions.
use std::io;

use serde::{Deserialize, Serialize};
use winstate_model::WindowId;
use winstate_query::{
    DesktopView,
    zk::{AnchorSelector, Direction as QueryDirection, PlaceRefusal, PlacementQuestion, RefusalKind, place},
};
use winstate_umbriel::NativeWindow;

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_first_seen: Option<u64>,
    pub slot: P,
}

impl<P> At<P> {
    pub fn same_window(&self, other: &Self) -> bool {
        self.id == other.id && self.first_seen == other.first_seen
    }

    pub fn same_workspace<Q>(&self, other: &At<Q>) -> bool {
        self.workspace == other.workspace && self.workspace_first_seen == other.workspace_first_seen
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

/// Stock pre-action operand predicate used by `native.rs` when re-confirming
/// one-shot `windows` / `focused-window` replies immediately before a write.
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

fn map_refusal(refusal: PlaceRefusal) -> io::Error {
    match refusal.kind {
        RefusalKind::MissingSource(_)
        | RefusalKind::FamilyUnavailable { .. }
        | RefusalKind::IncompletePopulation { .. }
        | RefusalKind::TooOld { .. } => {
            let detail = refusal
                .witness
                .as_ref()
                .map_or_else(|| format!("{:?}", refusal.kind), |w| w.detail.clone());
            io::Error::other(format!("layout unavailable: {detail}"))
        }
        RefusalKind::NoActiveWindow => io::Error::other("no active window"),
        RefusalKind::AnchorNotFound => io::Error::other("anchor not found"),
        RefusalKind::AmbiguousAnchorTitle { .. } => io::Error::other(
            "ambiguous anchor title; qualify with --app-id or use a window ID",
        ),
        RefusalKind::AnchorIsActiveWindow => io::Error::other("the anchor is the active window"),
        RefusalKind::OutsideWorkspace => io::Error::other("window is outside a workspace"),
        RefusalKind::WorkspaceMissing(_) => io::Error::other("workspace missing from layout"),
        RefusalKind::AnchorFloating => {
            io::Error::other("anchor is floating; choose a tiled window")
        }
        RefusalKind::NotScrolling { .. } => io::Error::other("workspace is not scrolling"),
        RefusalKind::MissingLayoutMode => {
            io::Error::other("workspace layout mode is unreported; scrolling mode is required")
        }
        RefusalKind::IncompleteStrip => {
            let detail = refusal
                .witness
                .as_ref()
                .map_or_else(|| "destination strip is incomplete".to_owned(), |w| w.detail.clone());
            io::Error::other(format!("incomplete destination strip: {detail}"))
        }
        RefusalKind::SparseStrip => io::Error::other("cannot move through a sparse strip"),
        RefusalKind::ColumnsNotLeftToRight { .. } => {
            io::Error::other("anchor columns are not observably left-to-right")
        }
        RefusalKind::RowsNotTopToBottom { .. } => {
            io::Error::other("anchor rows are not observably top-to-bottom")
        }
        RefusalKind::NonOrdinary(_)
        | RefusalKind::MissingSlot
        | RefusalKind::ContradictedFloatingWithSlot(_)
        | RefusalKind::MalformedFloatSlot { .. } => {
            let detail = refusal
                .witness
                .as_ref()
                .map_or_else(|| format!("{:?}", refusal.kind), |w| w.detail.clone());
            io::Error::other(format!("window has unsupported placement or presentation: {detail}"))
        }
        other => io::Error::other(format!("placement unavailable: {other:?}")),
    }
}

pub(super) fn lookup(view: DesktopView<'_>, selector: &Anchor) -> io::Result<Placement> {
    let anchor = match selector {
        Anchor::Id(id) => AnchorSelector::Id(WindowId::from(id.as_str())),
        Anchor::Title { title, app_id } => AnchorSelector::Title {
            title: title.clone(),
            app_id: app_id.clone(),
        },
    };
    let question = PlacementQuestion::new(anchor, QueryDirection::Below);
    let preview = place(view, &question).map_err(|err| map_refusal(*err))?;
    let output = preview
        .output
        .ok_or_else(|| io::Error::other("anchor workspace has no reported output"))?
        .as_str()
        .to_owned();
    let workspace_index = preview
        .workspace_index
        .ok_or_else(|| io::Error::other("anchor workspace has no reported index"))?;
    Ok(Placement {
        source: At {
            id: preview.source.id.as_str().to_owned(),
            first_seen: preview.source.first_seen.map(|seq| seq.0),
            workspace: preview.source.workspace.as_str().to_owned(),
            workspace_first_seen: preview.source.workspace_first_seen.map(|seq| seq.0),
            slot: preview.source.slot.map(|pos| Slot {
                column: pos.column,
                row: pos.row,
            }),
        },
        anchor: At {
            id: preview.anchor.id.as_str().to_owned(),
            first_seen: preview.anchor.first_seen.map(|seq| seq.0),
            workspace: preview.anchor.workspace.as_str().to_owned(),
            workspace_first_seen: preview.anchor.workspace_first_seen.map(|seq| seq.0),
            slot: Slot {
                column: preview.anchor.slot.column,
                row: preview.anchor.slot.row,
            },
        },
        output,
        workspace_index,
        columns: preview
            .columns
            .into_iter()
            .map(|col| col.into_iter().map(|id| id.as_str().to_owned()).collect())
            .collect(),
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
            || !self.anchor.same_workspace(&after.anchor)
            || !new.same_workspace(&self.anchor)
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
