//! Private, bounded local oracle RPC. Each request carries a fresh return socket.

use std::{
    fs,
    io::{self, Write},
    os::{
        fd::AsFd,
        unix::{fs::MetadataExt, net::UnixDatagram},
    },
    path::{Path, PathBuf},
    time::Duration,
};

use handle_off_unix_rights::{self as rights, ReceiveLimits};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::{io::unix::AsyncFd, time::timeout};

const VERSION: u32 = 1;
const REQUEST_LIMIT: usize = 8 * 1024;
const REPLY_LIMIT: usize = 128 * 1024;
const DEADLINE: Duration = Duration::from_secs(3);

#[derive(Serialize, Deserialize)]
struct Request<T> {
    version: u32,
    request: T,
}

#[derive(Serialize, Deserialize)]
struct Reply<T> {
    version: u32,
    result: Result<T, String>,
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

// Do not allocate a potentially unbounded intermediate JSON buffer.
fn encode<T: Serialize>(value: &T, limit: usize) -> io::Result<Vec<u8>> {
    struct Bounded {
        data: Vec<u8>,
        limit: usize,
    }
    impl Write for Bounded {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if bytes.len() > self.limit.saturating_sub(self.data.len()) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "oracle message too large",
                ));
            }
            self.data.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut writer = Bounded {
        data: Vec::new(),
        limit,
    };
    serde_json::to_writer(&mut writer, value).map_err(io::Error::other)?;
    Ok(writer.data)
}

pub(super) fn default_path() -> io::Result<PathBuf> {
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "XDG_RUNTIME_DIR is not set"))?;
    let dir = PathBuf::from(dir);
    if !dir.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "XDG_RUNTIME_DIR must be absolute",
        ));
    }
    Ok(dir.join("zk-oracle.sock"))
}

pub(super) struct Client {
    socket: AsyncFd<UnixDatagram>,
}

impl Client {
    pub(super) fn connect(path: &Path) -> io::Result<Self> {
        private_parent(path)?;
        let socket = UnixDatagram::unbound()?;
        socket.set_nonblocking(true)?;
        socket.connect(path)?;
        Ok(Self {
            socket: AsyncFd::new(socket)?,
        })
    }

    pub(super) async fn ask<Q: Serialize, R: DeserializeOwned>(
        &self,
        request: &Q,
    ) -> io::Result<R> {
        let payload = encode(
            &Request {
                version: VERSION,
                request,
            },
            REQUEST_LIMIT,
        )?;
        let (receive, send) = UnixDatagram::pair()?;
        receive.set_nonblocking(true)?;
        let receive = AsyncFd::new(receive)?;
        timeout(DEADLINE, async {
            loop {
                let mut ready = self.socket.writable().await?;
                match ready
                    .try_io(|socket| rights::send(socket.get_ref(), &payload, &[send.as_fd()]))
                {
                    Ok(result) => {
                        result?;
                        break;
                    }
                    Err(_) => continue,
                }
            }
            drop(send);
            let message = loop {
                let mut ready = receive.readable().await?;
                match ready.try_io(|socket| {
                    rights::receive(
                        socket.get_ref(),
                        ReceiveLimits {
                            max_payload: REPLY_LIMIT,
                            max_fds: 0,
                        },
                    )
                }) {
                    Ok(result) => break result?,
                    Err(_) => continue,
                }
            };
            let reply: Reply<R> = serde_json::from_slice(&message.payload).map_err(invalid_json)?;
            if reply.version != VERSION {
                return Err(invalid("unsupported oracle version"));
            }
            reply.result.map_err(io::Error::other)
        })
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "oracle request timed out"))?
    }
}

fn invalid_json(error: serde_json::Error) -> io::Error {
    invalid(error.to_string())
}

pub(super) struct Server {
    socket: AsyncFd<UnixDatagram>,
    _bound: BoundPath,
}

fn private_parent(path: &Path) -> io::Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "socket needs a parent directory",
            )
        })?;
    // Reject a symlink as the immediate parent, rather than following it.
    let metadata = fs::symlink_metadata(parent)?;
    if !metadata.is_dir()
        || metadata.uid() != rustix::process::geteuid().as_raw()
        || metadata.mode() & 0o077 != 0
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "oracle parent must be an owned private directory",
        ));
    }
    Ok(())
}

impl Server {
    pub(super) fn bind(path: &Path) -> io::Result<Self> {
        private_parent(path)?;
        // Never remove an existing entry, even if it looks like a stale socket.
        let socket = UnixDatagram::bind(path)?;
        let metadata = fs::symlink_metadata(path)?;
        let guard = BoundPath {
            path: path.to_owned(),
            dev: metadata.dev(),
            ino: metadata.ino(),
        };
        socket.set_nonblocking(true)?;
        let socket = AsyncFd::new(socket)?;
        Ok(Self {
            socket,
            _bound: guard,
        })
    }

    pub(super) async fn serve<Q: DeserializeOwned, R: Serialize>(
        &self,
        answer: impl Fn(Q) -> io::Result<R>,
    ) -> io::Result<()> {
        loop {
            // A flood of invalid datagrams must not monopolize the executor.
            tokio::task::yield_now().await;
            let message = loop {
                let mut ready = self.socket.readable().await?;
                match ready.try_io(|socket| {
                    rights::receive(
                        socket.get_ref(),
                        ReceiveLimits {
                            max_payload: REQUEST_LIMIT,
                            max_fds: 1,
                        },
                    )
                }) {
                    Ok(Ok(message)) => break message,
                    // Invalid/truncated datagrams are consumed; the next request must still work.
                    Ok(Err(error)) if error.kind() == io::ErrorKind::InvalidData => {
                        tokio::task::yield_now().await;
                        continue;
                    }
                    Ok(Err(error)) => return Err(error),
                    Err(_) => continue,
                }
            };
            if message.descriptors.len() != 1 {
                continue;
            }
            let socket = UnixDatagram::from(message.descriptors.into_iter().next().unwrap());
            // Trusted same-user caller. Check the offered reply channel before
            // use; SCM_RIGHTS does not revoke the sender's aliases.
            if rustix::net::sockopt::socket_type(&socket).ok()
                != Some(rustix::net::SocketType::DGRAM)
                || !rustix::net::getsockname(&socket)
                    .is_ok_and(|addr| addr.address_family() == rustix::net::AddressFamily::UNIX)
                || !matches!(socket.local_addr(), Ok(addr) if addr.is_unnamed())
                || !matches!(socket.peer_addr(), Ok(addr) if addr.is_unnamed())
            {
                continue;
            }
            let result = match serde_json::from_slice::<Request<Q>>(&message.payload) {
                Ok(request) if request.version == VERSION => {
                    answer(request.request).map_err(|e| e.to_string())
                }
                Ok(_) => Err("unsupported oracle version".into()),
                Err(_) => Err("invalid oracle request".into()),
            };
            let reply = Reply {
                version: VERSION,
                result,
            };
            let payload = match encode(&reply, REPLY_LIMIT) {
                Ok(payload) => payload,
                Err(_) => encode(
                    &Reply::<()> {
                        version: VERSION,
                        result: Err("oracle reply too large or invalid".into()),
                    },
                    REPLY_LIMIT,
                )?,
            };
            // MSG_DONTWAIT is per-call: do not change the shared FD's status flags,
            // and never let a full or abandoned return queue stall the server.
            let _ = rustix::net::send(
                &socket,
                &payload,
                rustix::net::SendFlags::DONTWAIT | rustix::net::SendFlags::NOSIGNAL,
            );
        }
    }
}

struct BoundPath {
    path: PathBuf,
    dev: u64,
    ino: u64,
}
impl Drop for BoundPath {
    fn drop(&mut self) {
        if let Ok(meta) = fs::symlink_metadata(&self.path)
            && meta.dev() == self.dev
            && meta.ino() == self.ino
        {
            let _ = fs::remove_file(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[tokio::test]
    async fn rights_roundtrip_and_bad_messages_do_not_stop_server() {
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let path = dir.path().join("oracle.sock");
        let server = Server::bind(&path).unwrap();
        let client = Client::connect(&path).unwrap();
        let bad = UnixDatagram::unbound().unwrap();
        bad.connect(&path).unwrap();
        rights::send(&bad, b"{}", &[]).unwrap();
        let file = fs::File::open(dir.path()).unwrap();
        rights::send(&bad, b"{}", &[file.as_fd()]).unwrap();
        let (_peer, return_socket) = UnixDatagram::pair().unwrap();
        rights::send(&bad, b"not json", &[return_socket.as_fd()]).unwrap();
        rights::send(&bad, &vec![b'x'; REQUEST_LIMIT + 1], &[]).unwrap();
        let task = tokio::spawn(async move { server.serve(|n: u32| Ok(n + 1)).await });
        let result: u32 = client.ask(&41u32).await.unwrap();
        assert_eq!(result, 42);
        assert!(
            client
                .ask::<_, u32>(&"x".repeat(REQUEST_LIMIT))
                .await
                .is_err()
        );
        task.abort();
        let _ = task.await;
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn private_directory_and_existing_path_are_required() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("oracle.sock");
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755)).unwrap();
        assert!(Server::bind(&path).is_err());
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(&path, b"keep").unwrap();
        assert!(Server::bind(&path).is_err());
        assert_eq!(fs::read(path).unwrap(), b"keep");
    }
}
