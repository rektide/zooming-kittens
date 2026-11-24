//! Stock Umbriel's placement actions target focus, not a pair of IDs. Check
//! the facts they depend on immediately before each write, then observe the
//! actual transition. These separate requests aren't a compositor transaction.
use std::{
    io,
    os::unix::fs::{FileTypeExt, MetadataExt},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use winstate::umbriel::{NativeWindow, NativeWorkspace};

use super::lookup::{At, Placement, Slot, Step, ordinary};

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub(super) struct SocketId {
    dev: u64,
    ino: u64,
}

#[derive(Clone)]
pub(super) struct Native {
    pub path: PathBuf,
    pub id: SocketId,
}

fn socket_id(path: &Path) -> io::Result<SocketId> {
    let m = std::fs::metadata(path)?;
    if !m.file_type().is_socket() {
        return Err(io::Error::other("Umbriel endpoint isn't a socket"));
    }
    Ok(SocketId {
        dev: m.dev(),
        ino: m.ino(),
    })
}

impl Native {
    pub fn open(explicit: Option<PathBuf>) -> io::Result<Self> {
        let endpoint = zk_umbriel::Discovery {
            explicit,
            ..zk_umbriel::Discovery::from_env()
        }
        .resolve()
        .map_err(io::Error::other)?;
        let path = endpoint.path().to_owned();
        Ok(Self {
            id: socket_id(&path)?,
            path,
        })
    }

    pub fn check(&self) -> io::Result<()> {
        if socket_id(&self.path)? != self.id {
            return Err(io::Error::other("Umbriel socket was replaced"));
        }
        Ok(())
    }

    async fn exchange<T: DeserializeOwned>(&self, request: Value) -> io::Result<T> {
        self.check()?;
        let mut bytes = serde_json::to_vec(&request)?;
        bytes.push(b'\n');
        let reply = winstate_ipc::exchange_line(&self.path, &bytes).await?;
        #[derive(Deserialize)]
        #[serde(rename_all = "snake_case")]
        enum Reply<T> {
            Ok(T),
            Err(String),
        }
        match serde_json::from_slice(&reply)? {
            Reply::Ok(value) => Ok(value),
            Reply::Err(message) => Err(io::Error::other(message)),
        }
    }

    pub async fn confirm_strip(&self, p: &Placement) -> io::Result<()> {
        let windows: Vec<NativeWindow> = self.exchange(json!({"cmd":"windows"})).await?;
        if !matches_strip(p, &windows) {
            return Err(io::Error::other(
                "focus or destination strip changed since lookup",
            ));
        }
        Ok(())
    }

    pub async fn apply(&self, p: &Placement, step: Step) -> io::Result<()> {
        // The resident owns the joined desktop. These one-shot checks test
        // the native operands (including a mutable workspace display index);
        // they never choose a substitute window or start another watch.
        if step == Step::Transfer {
            let workspaces: Vec<NativeWorkspace> =
                self.exchange(json!({"cmd":"workspaces"})).await?;
            let mut matches = workspaces.iter().filter(|w| {
                w.output == p.output && usize::try_from(w.index) == Ok(p.workspace_index)
            });
            if !matches.next().is_some_and(|w| {
                w.id.as_str() == p.anchor.workspace && w.layout.as_str() == "scrolling"
            }) || matches.next().is_some()
            {
                return Err(io::Error::other("destination workspace selector changed"));
            }
        }
        self.confirm_strip(p).await?;
        let focus: NativeWindow = self.exchange(json!({"cmd":"focused-window"})).await?;
        if !focus.active || !at(&focus, &p.source) {
            return Err(io::Error::other("native action target changed"));
        }
        let action = match step {
            Step::Transfer => {
                json!({"cmd":"action", "action":"window-move-to-workspace", "workspace":p.workspace_index, "output":p.output})
            }
            Step::Tile => {
                json!({"cmd":"action", "action":"window-toggle-floating", "window":p.source.id})
            }
            Step::ConsumeLeft => json!({"cmd":"action","action":"window-consume-left"}),
            Step::ConsumeRight => json!({"cmd":"action","action":"window-consume-right"}),
            Step::MoveUp => json!({"cmd":"action","action":"window-move-up"}),
            Step::MoveDown => json!({"cmd":"action","action":"window-move-down"}),
        };
        self.exchange::<()>(action).await.map_err(|e| {
            io::Error::other(format!(
                "{step:?}: no successful native acknowledgement ({e}); inspect the layout before trying again"
            ))
        })
    }
}

fn at(w: &NativeWindow, at: &At<Option<Slot>>) -> bool {
    w.id.as_str() == at.id
        && w.workspace.as_str() == at.workspace
        && ordinary(w)
        && match at.slot {
            Some(slot) => {
                !w.floating
                    && w.column.and_then(|c| usize::try_from(c).ok()) == Some(slot.column)
                    && w.row.and_then(|r| usize::try_from(r).ok()) == Some(slot.row)
            }
            None => w.floating && w.column == Some(-1) && w.row == Some(-1),
        }
}

fn matches_strip(p: &Placement, windows: &[NativeWindow]) -> bool {
    let mut active = windows.iter().filter(|w| w.active);
    if !active.next().is_some_and(|w| at(w, &p.source)) || active.next().is_some() {
        return false;
    }
    let mut seen = std::collections::HashSet::new();
    for w in windows
        .iter()
        .filter(|w| w.workspace.as_str() == p.anchor.workspace)
    {
        if w.floating && w.column == Some(-1) && w.row == Some(-1) {
            continue;
        }
        if w.floating || !ordinary(w) || !seen.insert(&w.id) {
            return false;
        }
        let (Some(c), Some(r)) = (
            w.column.and_then(|c| usize::try_from(c).ok()),
            w.row.and_then(|r| usize::try_from(r).ok()),
        ) else {
            return false;
        };
        if p.columns
            .get(c)
            .and_then(|col| col.get(r))
            .map(String::as_str)
            != Some(w.id.as_str())
        {
            return false;
        }
    }
    seen.len() == p.columns.iter().map(Vec::len).sum::<usize>()
}
