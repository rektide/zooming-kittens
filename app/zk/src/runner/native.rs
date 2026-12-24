#[cfg(feature = "umbriel")]
use crate::commands::longcat::UmbrielControl;
use crate::commands::longcat::{Backend, LongcatCommand};
#[cfg(any(feature = "niri", feature = "umbriel"))]
use futures::FutureExt;
use std::io;
use zk_desktop::Observer;
#[cfg(any(feature = "niri", feature = "umbriel"))]
use zk_desktop::SourceId;

// App-owned execution boundary: observation-only backends do not import niri.
#[derive(Debug, Clone)]
#[cfg_attr(not(feature = "niri"), allow(dead_code))]
pub struct HeightRequest {
    pub target: zk_desktop::WindowKey,
    pub basis: zk_desktop::ObservationVersion,
    pub height: i32,
}

#[derive(Debug, Clone)]
pub enum Request {
    #[cfg_attr(not(feature = "niri"), allow(dead_code))]
    Height(HeightRequest),
    #[cfg_attr(not(feature = "umbriel"), allow(dead_code))]
    Group(zk_desktop::GroupAllocationRequest),
    /// Stock feedback's one frozen, qualified internal-edge intent.
    #[cfg(feature = "umbriel")]
    Edge(Box<zk_umbriel::geometry::CompiledEdge>),
}

/// Stock composition installs this only after explicit epoch-bound native
/// grammar verification. No endpoint shortcut, focus fallback or implicit probe.
#[cfg(feature = "umbriel")]
pub fn stock_executor(actuator: zk_umbriel::edge::EdgeActuator) -> super::Executor {
    std::sync::Arc::new(move |request| {
        let actuator = actuator.clone();
        async move {
            let Request::Edge(edge) = request else {
                return Transmission::Unsent("wrong stock backend request".into());
            };
            match actuator.execute_frozen(*edge).await {
                zk_umbriel::edge::Transmission::Unsent(message) => Transmission::Unsent(message),
                zk_umbriel::edge::Transmission::Superseded(message) => {
                    Transmission::Superseded(message)
                }
                zk_umbriel::edge::Transmission::Rejected(message) => {
                    Transmission::Rejected(message)
                }
                zk_umbriel::edge::Transmission::Handled => Transmission::Handled,
                zk_umbriel::edge::Transmission::PossiblySent(message) => {
                    Transmission::PossiblySent(message)
                }
            }
        }
        .boxed()
    })
}

#[derive(Debug)]
#[cfg_attr(not(feature = "niri"), allow(dead_code))]
pub enum Transmission {
    Unsent(String),
    #[cfg_attr(not(feature = "umbriel"), allow(dead_code))]
    Superseded(String),
    Rejected(String),
    Handled,
    #[cfg_attr(not(feature = "umbriel"), allow(dead_code))]
    GroupHandled(zk_desktop::ConditionalAllocation),
    PossiblySent(String),
}

pub enum Owner {
    #[cfg(feature = "niri")]
    Niri(zk_niri::Source),
    #[cfg(feature = "umbriel")]
    Umbriel(zk_umbriel::Source),
}

impl Owner {
    pub async fn shutdown(self) -> io::Result<()> {
        match self {
            #[cfg(feature = "niri")]
            Self::Niri(owner) => owner.shutdown().await.map_err(io::Error::other),
            #[cfg(feature = "umbriel")]
            Self::Umbriel(owner) => owner.shutdown().await.map_err(io::Error::other),
        }
    }
}

#[cfg(feature = "umbriel")]
#[cfg_attr(not(test), allow(dead_code))]
pub async fn subscribe(
    command: &LongcatCommand,
) -> io::Result<(Owner, Observer, Option<super::Executor>)> {
    subscribe_with_live_obs(command, None).await
}

#[cfg(not(feature = "umbriel"))]
pub async fn subscribe(
    command: &LongcatCommand,
) -> io::Result<(Owner, Observer, Option<super::Executor>)> {
    subscribe_inner(command).await
}

#[cfg(feature = "umbriel")]
pub async fn subscribe_with_live_obs(
    command: &LongcatCommand,
    live_obs: Option<&mut super::shadow::LiveObservationSession>,
) -> io::Result<(Owner, Observer, Option<super::Executor>)> {
    subscribe_dispatch(command, live_obs).await
}

#[cfg(not(feature = "umbriel"))]
async fn subscribe_inner(
    command: &LongcatCommand,
) -> io::Result<(Owner, Observer, Option<super::Executor>)> {
    subscribe_dispatch(command).await
}

async fn subscribe_dispatch(
    command: &LongcatCommand,
    #[cfg(feature = "umbriel")] live_obs: Option<&mut super::shadow::LiveObservationSession>,
) -> io::Result<(Owner, Observer, Option<super::Executor>)> {
    match command.backend {
        #[cfg(feature = "niri")]
        Backend::Niri => {
            let id = SourceId::new(zk_desktop::Backend::Niri, "longcat");
            let (owner, observer) = if let Some(path) = &command.socket {
                zk_niri::subscribe(path, id, zk_niri::Options::default()).await?
            } else {
                zk_niri::subscribe_env(id, zk_niri::Options::default()).await?
            };
            let actuator = owner.actuator();
            let executor: super::Executor = std::sync::Arc::new(move |request| {
                let actuator = actuator.clone();
                async move {
                    let Request::Height(request) = request else {
                        return Transmission::Unsent("wrong backend request".into());
                    };
                    match actuator
                        .set_height(zk_niri::HeightRequest {
                            target: request.target,
                            basis: request.basis,
                            height: request.height,
                        })
                        .await
                    {
                        zk_niri::Transmission::Unsent(message) => Transmission::Unsent(message),
                        zk_niri::Transmission::Rejected(message) => Transmission::Rejected(message),
                        zk_niri::Transmission::Handled => Transmission::Handled,
                        zk_niri::Transmission::PossiblySent(message) => {
                            Transmission::PossiblySent(message)
                        }
                    }
                }
                .boxed()
            });
            Ok((Owner::Niri(owner), observer, Some(executor)))
        }
        #[cfg(not(feature = "niri"))]
        Backend::Niri => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "feature `niri` is disabled in this build",
        )),
        #[cfg(feature = "umbriel")]
        Backend::Umbriel | Backend::WinstateUmbriel => {
            let endpoint = match &command.socket {
                Some(path) => zk_umbriel::Endpoint::new(path.clone()),
                None => zk_umbriel::Discovery::from_env()
                    .resolve()
                    .map_err(io::Error::other)?,
            };
            if command.umbriel_control == UmbrielControl::Stock {
                let mut options = zk_umbriel::Options::default();
                options.native.reconnect = zk_umbriel::Reconnect::Retry {
                    delay: std::time::Duration::from_millis(250),
                    max_attempts: 8,
                };
                let source_id = SourceId::new(zk_desktop::Backend::Umbriel, "longcat");
                let (owner, observer) = if command.backend == Backend::WinstateUmbriel {
                    if let Some(taps) = live_obs.and_then(|s| s.take_winstate_taps()) {
                        zk_umbriel::subscribe_winstate_stock_with_tap(
                            endpoint,
                            source_id,
                            options,
                            Some(taps),
                        )
                        .await
                    } else {
                        zk_umbriel::subscribe_winstate_stock(endpoint, source_id, options).await
                    }
                } else if let Some(session) = live_obs {
                    let run_id = session.run_id();
                    let tap = session.take_legacy_tap();
                    zk_umbriel::subscribe_with_tap(endpoint, source_id, options, run_id, tap).await
                } else {
                    zk_umbriel::subscribe(endpoint, source_id, options).await
                }
                .map_err(io::Error::other)?;
                return Ok((Owner::Umbriel(owner), observer, None));
            }
            let available = zk_umbriel::layout::available(&endpoint)
                .await
                .map_err(io::Error::other)?;
            if !available {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "explicit conditional control requires layout-state/layout-allocate; use ordinary stock control on the working line; no focus workaround",
                ));
            }
            let (owner, observer) = if available {
                zk_umbriel::subscribe_layout(
                    endpoint.clone(),
                    SourceId::new(zk_desktop::Backend::Umbriel, "longcat"),
                    zk_umbriel::Options::default(),
                )
                .await
            } else {
                zk_umbriel::subscribe(
                    endpoint.clone(),
                    SourceId::new(zk_desktop::Backend::Umbriel, "longcat"),
                    zk_umbriel::Options::default(),
                )
                .await
            }
            .map_err(io::Error::other)?;
            let executor: super::Executor = std::sync::Arc::new(move |request| {
                let endpoint = endpoint.clone();
                async move {
                    let Request::Group(request) = request else {
                        return Transmission::Unsent("wrong backend request".into());
                    };
                    match zk_umbriel::layout::execute(&endpoint, request).await {
                        zk_umbriel::layout::Transmission::Handled(receipt) => {
                            Transmission::GroupHandled(receipt)
                        }
                        zk_umbriel::layout::Transmission::Rejected(message) => {
                            Transmission::Rejected(message)
                        }
                        zk_umbriel::layout::Transmission::Unsent(message) => {
                            Transmission::Unsent(message)
                        }
                        zk_umbriel::layout::Transmission::PossiblySent(message) => {
                            Transmission::PossiblySent(message)
                        }
                    }
                }
                .boxed()
            });
            Ok((
                Owner::Umbriel(owner),
                observer,
                available.then_some(executor),
            ))
        }
        #[cfg(not(feature = "umbriel"))]
        Backend::Umbriel | Backend::WinstateUmbriel => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "feature `umbriel` is disabled in this build",
        )),
    }
}
