//! Shared endpoint for the one-shot Umbriel utilities.
use std::{
    io,
    os::unix::fs::{FileTypeExt, MetadataExt},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct SocketId {
    dev: u64,
    ino: u64,
}

#[derive(Clone)]
pub(crate) struct Native {
    pub path: PathBuf,
    pub id: SocketId,
}

fn socket_id(path: &Path) -> io::Result<SocketId> {
    let m = std::fs::metadata(path)?;
    if !m.file_type().is_socket() {
        return Err(io::Error::other("Umbriel endpoint isn't a socket"));
    }
    Ok(SocketId { dev: m.dev(), ino: m.ino() })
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
        Ok(Self { id: socket_id(&path)?, path })
    }

    pub fn check(&self) -> io::Result<()> {
        if socket_id(&self.path)? != self.id {
            return Err(io::Error::other("Umbriel socket was replaced"));
        }
        Ok(())
    }

    pub async fn exchange<T: DeserializeOwned>(&self, request: Value) -> io::Result<T> {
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
}
