//! Focus-free stock relative-edge boundary. Geometry eligibility is separate
//! from server grammar verification. No bare fallback, replay or convergence
//! promise is provided here; the application owns each admitted future/receipt.
use std::sync::Arc;
use tokio::sync::{Semaphore, watch};
use umbriel_client::{Endpoint, Error, Options};
use umbriel_protocol::action::{Action, ExtentDelta, QualifiedSizing, WindowEdge};
use zk_desktop::*;

// Foreign toplevel identifiers are native C strings: this nonempty ID with an
// embedded NUL cannot equal any mapped identifier. The native structured action
// decoder preserves the full window field (checked by native conformance).
const CAPABILITY_TARGET: &str = "zk-qualified-edge-check\0";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdmissionError {
    NotStock,
    Unavailable,
    Busy,
    UnsupportedReply(String),
    Probe(String),
}
impl std::fmt::Display for AdmissionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "qualified edge admission: {self:?}")
    }
}
impl std::error::Error for AdmissionError {}

#[derive(Clone)]
pub(crate) struct SourceAdmission {
    pub origin: PublicationOrigin,
    pub handle: winstate_reactive::AdmissionHandle,
    pub latest: watch::Receiver<(
        PublicationOrigin,
        ObservationVersion,
        Option<winstate_reactive::AdmissionToken>,
    )>,
}

impl SourceAdmission {
    #[inline]
    pub fn is_live(&self) -> bool {
        self.handle.is_live()
    }

    pub fn token_for(
        &self,
        origin: PublicationOrigin,
        basis: ObservationVersion,
    ) -> Option<winstate_reactive::AdmissionToken> {
        if !origin.is_bound() || origin != self.origin {
            return None;
        }
        let (latest_origin, version, token) = *self.latest.borrow();
        if latest_origin == origin && version == basis {
            token.filter(|&t| self.handle.is_current(t))
        } else {
            None
        }
    }

    pub fn is_superseded(&self, origin: PublicationOrigin, basis: ObservationVersion) -> bool {
        if !origin.is_bound()
            || origin != self.origin
            || !self.handle.is_live()
            || self.latest.has_changed().is_err()
        {
            return false;
        }
        let (latest_origin, version, token) = *self.latest.borrow();
        latest_origin == origin
            && (version > basis
                || (version == basis && token.is_some_and(|t| !self.handle.is_current(t))))
    }
}

#[derive(Clone)]
pub(crate) struct Factory {
    pub origin: PublicationOrigin,
    pub endpoint: Endpoint,
    pub current: watch::Receiver<Arc<DesktopCapture>>,
    pub options: Options,
    pub serial: Arc<Semaphore>,
    pub source_admission: Option<SourceAdmission>,
}
impl Factory {
    pub async fn verify(&self) -> Result<EdgeActuator, AdmissionError> {
        let _permit = self
            .serial
            .try_acquire()
            .map_err(|_| AdmissionError::Busy)?;
        if !self.origin.is_bound()
            || self
                .source_admission
                .as_ref()
                .is_some_and(|guard| !guard.is_live() || guard.origin != self.origin)
            || self.current.has_changed().is_err()
            || !self.current.borrow().is_ready()
            || self.current.borrow().origin != self.origin
        {
            return Err(AdmissionError::Unavailable);
        }
        let scope = self.current.borrow().scope.clone();
        for edge in [WindowEdge::Down, WindowEdge::Right] {
            let action = Action::window_modify_edge_for_window(
                edge,
                ExtentDelta::new(0.001).expect("valid probe delta"),
                CAPABILITY_TARGET,
            )
            .expect("nonempty probe ID");
            let result = self
                .endpoint
                .request_if(action.request(), &self.options, || self.live_scope(&scope))
                .await;
            match result.and_then(|reply| reply.decode::<()>()) {
                Err(Error::Remote(message))
                    if message == format!("unknown window: {CAPABILITY_TARGET}") => {}
                Err(Error::Remote(message)) => {
                    return Err(AdmissionError::UnsupportedReply(message));
                }
                Ok(()) => {
                    return Err(AdmissionError::UnsupportedReply(
                        "server handled an impossible window ID".into(),
                    ));
                }
                Err(error) => return Err(AdmissionError::Probe(error.to_string())),
            }
        }
        if !self.live_scope(&scope) {
            return Err(AdmissionError::Unavailable);
        }
        Ok(EdgeActuator {
            origin: self.origin,
            endpoint: self.endpoint.clone(),
            current: self.current.clone(),
            options: self.options.clone(),
            scope,
            serial: self.serial.clone(),
            source_admission: self.source_admission.clone(),
        })
    }
    fn live_scope(&self, scope: &Scope) -> bool {
        self.origin.is_bound()
            && self
                .source_admission
                .as_ref()
                .is_none_or(|guard| guard.is_live() && guard.origin == self.origin)
            && self.current.has_changed().is_ok()
            && {
                let capture = self.current.borrow();
                capture.is_ready() && capture.origin == self.origin && &capture.scope == scope
            }
    }
}

/// Pure request compilation from the exact latest semantic capture. A command
/// must use target's cross-end and an actual next row; last/outer edges are refused.
pub fn prepare(
    capture: &DesktopCapture,
    request: &RelativeEdgeRequest,
) -> Result<QualifiedSizing, String> {
    prepare_inner(capture, request, None)
}

/// Mixed-time own progress may temporarily hide the candidate axis. Only a
/// validated frozen model token can replace that one check; all other current
/// presentation, family, context and adjacency admission still applies.
pub fn prepare_frozen(
    capture: &DesktopCapture,
    request: &RelativeEdgeRequest,
    authority: &crate::geometry::FrozenAuthority,
) -> Result<QualifiedSizing, String> {
    if !authority.validates(capture, request) {
        return Err("invalid frozen geometry authority".into());
    }
    prepare_inner(capture, request, Some(authority))
}

fn prepare_inner(
    capture: &DesktopCapture,
    request: &RelativeEdgeRequest,
    authority: Option<&crate::geometry::FrozenAuthority>,
) -> Result<QualifiedSizing, String> {
    if !capture.is_ready()
        || capture.scope.source.backend != Backend::Umbriel
        || request.origin != capture.origin
        || request.group.workspace.scope != capture.scope
        || request.target.scope != capture.scope
        || request.following.scope != capture.scope
        || request.basis != capture.version
    {
        return Err("stale or unavailable stock edge basis".into());
    }
    let group = capture
        .groups
        .get(&request.group)
        .ok_or("unknown edge group")?;
    if group.membership != Evidence::Reported
        || (authority.is_none()
            && (group.edge_eligibility != EdgeEligibility::Eligible
                || group.secondary_axis != Some(request.axis)))
        || !group
            .members
            .windows(2)
            .any(|pair| pair[0] == request.target && pair[1] == request.following)
    {
        return Err("edge must be an eligible internal secondary boundary".into());
    }
    let NativeId::Text(id) = &request.target.native else {
        return Err("not an Umbriel text window ID".into());
    };
    let delta = ExtentDelta::new(request.fraction).map_err(|e| e.to_string())?;
    let edge = match request.axis {
        Axis::Vertical => WindowEdge::Down,
        Axis::Horizontal => WindowEdge::Right,
    };
    Action::window_modify_edge_for_window(edge, delta, id).map_err(|e| e.to_string())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Transmission {
    Unsent(String),
    /// Provably zero-byte local refusal because a newer observation on this
    /// live attachment superseded the planned basis before transmission.
    Superseded(String),
    Rejected(String),
    /// Native handling, not target-position progress or committed convergence.
    Handled,
    PossiblySent(String),
}

/// Verified for one source epoch. A reconnect requires a fresh handle/probe;
/// retaining this handle cannot prolong source ownership or replay an old delta.
#[derive(Clone)]
pub struct EdgeActuator {
    origin: PublicationOrigin,
    endpoint: Endpoint,
    current: watch::Receiver<Arc<DesktopCapture>>,
    options: Options,
    scope: Scope,
    serial: Arc<Semaphore>,
    source_admission: Option<SourceAdmission>,
}
impl EdgeActuator {
    pub fn scope(&self) -> &Scope {
        &self.scope
    }

    /// One owned command, no waiting queue or retry. Keep polling this future
    /// after admission even if observation changes; retain its lasting outcome.
    /// Local freshness (both source-issued admission token and projector watch)
    /// is rechecked after connect, before any bytes are written, but is not
    /// server atomicity.
    pub async fn execute(&self, request: RelativeEdgeRequest) -> Transmission {
        self.execute_inner_with_hook(request, None, |_| {}).await
    }

    pub async fn execute_frozen(&self, edge: crate::geometry::CompiledEdge) -> Transmission {
        self.execute_inner_with_hook(edge.request, Some(edge.authority), |_| {})
            .await
    }

    fn capture_superseded(&self, capture: &DesktopCapture, basis: ObservationVersion) -> bool {
        self.origin.is_bound()
            && self
                .source_admission
                .as_ref()
                .is_none_or(|guard| guard.is_live() && guard.origin == self.origin)
            && self.current.has_changed().is_ok()
            && capture.is_ready()
            && capture.origin == self.origin
            && capture.scope == self.scope
            && capture.version > basis
    }

    pub(crate) async fn execute_inner_with_hook(
        &self,
        request: RelativeEdgeRequest,
        authority: Option<crate::geometry::FrozenAuthority>,
        mut on_check: impl FnMut(usize),
    ) -> Transmission {
        let Ok(_permit) = self.serial.try_acquire() else {
            return Transmission::Unsent("edge actuator busy".into());
        };
        if !self.origin.is_bound()
            || !request.origin.is_bound()
            || request.origin != self.origin
            || authority
                .as_ref()
                .is_some_and(|auth| !auth.matches_origin(self.origin))
        {
            return Transmission::Unsent(
                "edge request does not belong to this source attachment".into(),
            );
        }
        let pinned_source = match &self.source_admission {
            Some(guard) => match guard.token_for(request.origin, request.basis) {
                Some(token) => Some((guard.handle.clone(), token)),
                None => {
                    if guard.is_superseded(request.origin, request.basis) {
                        return Transmission::Superseded(
                            "source observation superseded planned edge basis".into(),
                        );
                    }
                    return Transmission::Unsent(
                        "stale or revoked source admission token".into(),
                    );
                }
            },
            None => None,
        };
        let compile = |capture: &DesktopCapture| match authority.as_ref() {
            Some(authority) => prepare_frozen(capture, &request, authority),
            None => prepare(capture, &request),
        };
        let action = {
            let capture = self.current.borrow();
            match compile(&capture) {
                Ok(action) => action,
                Err(error) => {
                    if self.capture_superseded(&capture, request.basis) {
                        return Transmission::Superseded(error);
                    }
                    return Transmission::Unsent(error);
                }
            }
        };
        let mut check_count = 0usize;
        let mut superseded = false;
        let result = self
            .endpoint
            .request_if(action.request(), &self.options, || {
                check_count += 1;
                let origin_ok = self.origin.is_bound()
                    && request.origin == self.origin
                    && authority
                        .as_ref()
                        .is_none_or(|auth| auth.matches_origin(self.origin));
                let source_live = self
                    .source_admission
                    .as_ref()
                    .is_none_or(|guard| guard.is_live() && guard.origin == self.origin);
                let source_ok = pinned_source
                    .as_ref()
                    .is_none_or(|(handle, token)| handle.is_current(*token));
                let watch_open = self.current.has_changed().is_ok();
                let ok = {
                    let capture = self.current.borrow();
                    let same_ready = watch_open
                        && capture.is_ready()
                        && capture.origin == self.origin
                        && capture.scope == self.scope;
                    let ok = origin_ok
                        && source_ok
                        && same_ready
                        && capture.version == request.basis
                        && compile(&capture).is_ok();
                    if !ok {
                        superseded = origin_ok
                            && source_live
                            && same_ready
                            && (capture.version > request.basis || !source_ok);
                    }
                    ok
                };
                on_check(check_count);
                ok
            })
            .await
            .and_then(|reply| reply.decode::<()>());
        match result {
            Ok(()) => Transmission::Handled,
            Err(Error::Remote(message)) => Transmission::Rejected(message),
            Err(Error::Precondition) if superseded => {
                Transmission::Superseded(Error::Precondition.to_string())
            }
            Err(
                error @ (Error::Precondition
                | Error::Connect(_)
                | Error::ConnectTimeout
                | Error::InvalidOptions(_)
                | Error::Admission(_)
                | Error::TimedOut {
                    possibly_sent: false,
                    ..
                }),
            ) => Transmission::Unsent(error.to_string()),
            Err(error) => Transmission::PossiblySent(error.to_string()),
        }
    }
}

#[cfg(test)]
mod admission_tests {
    use super::*;
    use serde_json::{Value, json};
    use std::time::Duration;
    use tokio::{
        io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
        net::{UnixListener, UnixStream},
        time::timeout,
    };
    use winstate_model::{Cadence, CommitPayload, CommitTiming, Loss, LossKind};
    use winstate_umbriel::{
        model::Selection,
        reactive::{StepOutcome, UmbrielReactiveDriver, UmbrielReactiveOptions},
    };

    fn win(id: &str, row: i32) -> Value {
        json!({"id":id,"workspace":"ws","scratchpad":"","active":row == 0,
            "app_id":"app","title":"title","xdg_tag":"","content_type":"none",
            "floating":false,"focused":false,"urgent":false,"xwayland":false,"pid":-1,
            "x":20,"y":40 + row * 320,"w":800,"h":300,"output":"OUT","parent":"",
            "column":0,"row":row,"tabbed":false,"tab_index":-1,"tab_hidden":false,
            "title_bar":true,"fullscreen":false,"maximized":false,"maximized_to_edges":false,
            "pinned":false,"visible":true,"minimizable":true,"minimized":false,"region":null})
    }

    fn ws() -> Value {
        json!({"id":"ws","name":"ws","named":true,"index":1,"output":"OUT",
            "active":true,"focused":true,"occupied":true,"layout":"scrolling",
            "window_count":2,"focused_window":"upper","urgent":false,"layout_override":false})
    }

    fn out() -> Value {
        json!({"name":"OUT","enabled":true,"powered":true,"focused":true,
            "active_workspace":"ws","position":{"x":0,"y":0},
            "logical_size":{"width":1920,"height":1080},
            "usable_area":{"x":0,"y":30,"width":1920,"height":1050},
            "scale":1.0,"transform":"normal"})
    }

    async fn read_req(listener: &UnixListener) -> (UnixStream, Value) {
        let (socket, _) = listener.accept().await.unwrap();
        let mut reader = BufReader::new(socket);
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        (reader.into_inner(), serde_json::from_str(&line).unwrap())
    }

    async fn send_reply(mut socket: UnixStream, value: Value) {
        socket
            .write_all(format!("{value}\n").as_bytes())
            .await
            .unwrap();
        socket.shutdown().await.unwrap();
    }

    fn make_edge_req(c: &DesktopCapture) -> RelativeEdgeRequest {
        let g = c.groups.values().next().unwrap();
        RelativeEdgeRequest {
            origin: c.origin,
            group: g.key.clone(),
            target: g.members[0].clone(),
            following: g.members[1].clone(),
            basis: c.version,
            axis: g.secondary_axis.unwrap_or(Axis::Vertical),
            fraction: -0.1,
        }
    }

    #[tokio::test]
    async fn s1_post_connect_invalidation_by_newer_cut_and_by_termination_sends_zero_bytes() {
        for terminate_instead_of_advance in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("post-connect.sock");
            let listener = UnixListener::bind(&path).unwrap();

            let peer = tokio::spawn(async move {
                let (mut sub_sock, _) = read_req(&listener).await;
                for (name, data) in [
                    ("windows", json!([win("upper", 0), win("lower", 1)])),
                    ("workspaces", json!([ws()])),
                    ("outputs", json!([out()])),
                ] {
                    sub_sock
                        .write_all(format!("{}\n", json!({"event":name,"data":data})).as_bytes())
                        .await
                        .unwrap();
                }
                sub_sock.flush().await.unwrap();

                // Serve the two qualification probes.
                for _ in 0..2 {
                    let (sock, _) = read_req(&listener).await;
                    send_reply(
                        sock,
                        json!({"err":"unknown window: zk-qualified-edge-check\0"}),
                    )
                    .await;
                }

                // Accept the one-shot execute connection: connect() succeeds,
                // post-connect admission rejects it, so ZERO bytes arrive before EOF!
                let (mut exec_sock, _) = timeout(Duration::from_secs(2), listener.accept())
                    .await
                    .expect("expected connect() before post-connect check")
                    .unwrap();
                let mut bytes = Vec::new();
                exec_sock.read_to_end(&mut bytes).await.unwrap();
                assert!(
                    bytes.is_empty(),
                    "post-connect admission rejection must transmit ZERO bytes, got {:?}",
                    String::from_utf8_lossy(&bytes)
                );
                drop(sub_sock);
            });

            let mut driver = UmbrielReactiveDriver::open(
                &path,
                UmbrielReactiveOptions {
                    selection: Selection::desktop(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            let mut observed = 0;
            while observed < 3 {
                if matches!(driver.step().await.unwrap(), StepOutcome::Observed { .. }) {
                    observed += 1;
                }
            }

            let (source, observer) = crate::winstate_stock::attach_stock(
                driver.session(),
                SourceId::new(Backend::Umbriel, "post-connect"),
                crate::source::Options::default(),
            )
            .unwrap();
            assert!(observer.current().is_ready());
            let req = make_edge_req(&observer.current());
            let actuator = source.edge_actuator().await.unwrap();

            let collector = driver.collector().clone();
            let winstate_src = driver.source_id();
            let mut saw_checks = 0usize;
            let outcome = actuator
                .execute_inner_with_hook(req, None, |check_num| {
                    saw_checks = check_num;
                    if check_num == 1 {
                        // Invalidate the source AFTER pre-connect check (1) passed
                        // and BEFORE post-connect check (2) runs!
                        if terminate_instead_of_advance {
                            collector.terminate_with_loss(Loss::new(
                                LossKind::Disconnected,
                                "driver lost during connect",
                            ));
                        } else {
                            collector
                                .publish_core_payload(
                                    winstate_src,
                                    CommitTiming {
                                        received_mono_ns: 1,
                                        wall_ns: None,
                                        read_span: None,
                                        cadence: Cadence::Events,
                                    },
                                    CommitPayload::Tick,
                                )
                                .unwrap();
                        }
                    }
                })
                .await;

            assert_eq!(saw_checks, 2, "must run both pre-connect and post-connect checks");
            if terminate_instead_of_advance {
                assert!(
                    matches!(outcome, Transmission::Unsent(_)),
                    "expected Unsent on post-connect termination, got {outcome:?}"
                );
            } else {
                assert!(
                    matches!(outcome, Transmission::Superseded(_)),
                    "expected Superseded on post-connect newer cut, got {outcome:?}"
                );
            }

            source.shutdown().await.unwrap();
            drop(driver);
            peer.await.unwrap();
        }
    }
}
