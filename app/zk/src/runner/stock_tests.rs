use super::{
    Executor,
    native::{Request, Transmission},
    stock::{self, Services},
};
use crate::{commands::longcat::LongcatCommand, config::LongcatConfig};
use clap::Parser;
use futures::FutureExt;
use serde_json::Value;
use std::{
    future::Future,
    io,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::{mpsc, oneshot};
use zk_desktop::*;

#[derive(Parser)]
struct Cli {
    #[command(flatten)]
    command: LongcatCommand,
}
fn command(extra: &[&str]) -> LongcatCommand {
    Cli::parse_from(
        [
            "longcat",
            "--backend",
            "umbriel",
            "--shutdown-timeout-ms",
            "100",
        ]
        .into_iter()
        .chain(extra.iter().copied()),
    )
    .command
}

fn capture(epoch: u64, horizontal: bool, extents: &[f64]) -> DesktopCapture {
    let scope = Scope {
        source: SourceId::new(Backend::Umbriel, "scripted"),
        epoch: Epoch(epoch),
    };
    let ws = WorkspaceKey {
        scope: scope.clone(),
        native: NativeId::Text("ws".into()),
    };
    let group = GroupKey {
        workspace: ws.clone(),
        position: NativeId::Number(0),
    };
    let out = OutputKey {
        scope: scope.clone(),
        name: "OUT".into(),
    };
    let mut c = DesktopCapture::empty(
        scope.clone(),
        Capabilities {
            reported_groups: true,
            relative_edge_by_id: true,
            ..Capabilities::READ_ONLY
        },
    );
    let status = FamilyStatus {
        stamp: Some(FamilyStamp {
            epoch: Epoch(epoch),
            position: 1,
        }),
        health: Health::Current,
    };
    c.windows_status = status.clone();
    c.workspaces_status = status.clone();
    c.outputs_status = Some(status);
    c.version.0 = 1;
    c.outputs.insert(
        out.clone(),
        OutputView {
            key: out.clone(),
            enabled: Some(true),
            powered: Some(true),
            position: Some(Point { x: 0., y: 0. }),
            logical_size: Some(Size {
                width: 1000.,
                height: 1000.,
            }),
            usable_area: Some(Rect {
                origin: Point { x: 0., y: 0. },
                size: Size {
                    width: 1000.,
                    height: 1000.,
                },
            }),
            scale: Some(1.),
            transform: Some("normal".into()),
        },
    );
    c.workspaces.insert(
        ws.clone(),
        WorkspaceView {
            key: ws.clone(),
            name: None,
            output: Some("OUT".into()),
            active: true,
            focused: true,
            layout: Some("scrolling".into()),
            geometry: None,
            grouping: Evidence::Reported,
        },
    );
    let mut start = 50.;
    let mut members = Vec::new();
    for (i, extent) in extents.iter().enumerate() {
        let id = WindowKey {
            scope: scope.clone(),
            native: NativeId::Text(format!("w{i}")),
        };
        c.windows.insert(
            id.clone(),
            WindowView {
                key: id.clone(),
                workspace: Some(ws.clone()),
                group: Some(group.clone()),
                output: Some(out.clone()),
                presentation: Presentation {
                    title_bar: Some(i % 2 == 0),
                    tabbed: Some(false),
                    tab_index: Some(-1),
                    tab_hidden: Some(false),
                    fullscreen: Some(false),
                    maximized: Some(false),
                    maximized_to_edges: Some(false),
                    pinned: Some(false),
                    minimized: Some(false),
                    visible: Some(true),
                    ..Presentation::default()
                },
                placement: Placement::Tiled,
                title: None,
                app_id: None,
                pid: None,
                active: i == 0,
                geometry: Geometry {
                    target_position: Some(if horizontal {
                        Point { x: start, y: 20. }
                    } else {
                        Point { x: 20., y: start }
                    }),
                    content_size: Some(if horizontal {
                        Size {
                            width: *extent,
                            height: 800.,
                        }
                    } else {
                        Size {
                            width: 800.,
                            height: *extent,
                        }
                    }),
                    ..Geometry::default()
                },
            },
        );
        members.push(id);
        start += extent + if i % 2 == 0 { 20. } else { 35. };
    }
    c.active_window = Some(members[0].clone());
    c.groups.insert(
        group.clone(),
        GroupView {
            key: group,
            members,
            secondary_axis: Some(if horizontal {
                Axis::Horizontal
            } else {
                Axis::Vertical
            }),
            membership: Evidence::Reported,
            bounds: None,
            geometry_evidence: Evidence::Inferred,
            edge_eligibility: EdgeEligibility::Eligible,
        },
    );
    c
}

#[derive(Clone)]
struct Peer {
    publisher: Arc<Publisher>,
    current: Arc<Mutex<DesktopCapture>>,
}
impl Peer {
    fn edit(&self, continuity: Continuity, edit: impl FnOnce(&mut DesktopCapture)) {
        let mut c = self.current.lock().unwrap();
        let before = Arc::new(c.clone());
        edit(&mut c);
        c.version.0 += 1;
        self.publisher
            .publish(DesktopUpdate::new(before, Arc::new(c.clone()), continuity));
    }
    fn focus(&self, index: Option<usize>) {
        self.edit(Continuity::Continuous, |c| {
            c.active_window = index.map(|i| c.groups.values().next().unwrap().members[i].clone());
        });
    }
    /// Scripted ideal pair response, not a native convergence oracle.
    fn apply(&self, request: &Request, commit: bool) {
        let Request::Edge(edge) = request else {
            panic!("not stock edge")
        };
        self.edit(Continuity::Continuous, |c| {
            let members = c.groups[&edge.request.group].members.clone();
            let i = members
                .iter()
                .position(|id| id == &edge.request.target)
                .unwrap();
            let delta = edge.request.fraction * 1000.;
            let horizontal = edge.request.axis == Axis::Horizontal;
            let p = c
                .windows
                .get_mut(&members[i + 1])
                .unwrap()
                .geometry
                .target_position
                .as_mut()
                .unwrap();
            if horizontal {
                p.x += delta;
            } else {
                p.y += delta;
            }
            if commit {
                for (index, amount) in [(i, delta), (i + 1, -delta)] {
                    let s = c
                        .windows
                        .get_mut(&members[index])
                        .unwrap()
                        .geometry
                        .content_size
                        .as_mut()
                        .unwrap();
                    if horizontal {
                        s.width += amount;
                    } else {
                        s.height += amount;
                    }
                }
            }
        });
    }
    fn vector(&self, extents: &[f64]) {
        self.resize(extents, None);
    }
    fn resize(&self, extents: &[f64], primary: Option<(f64, f64)>) {
        self.edit(Continuity::Continuous, |c| {
            let ids = c.groups.values().next().unwrap().members.clone();
            let mut start = 50.;
            for (i, (id, extent)) in ids.iter().zip(extents).enumerate() {
                let w = c.windows.get_mut(id).unwrap();
                w.geometry.target_position.as_mut().unwrap().y = start;
                w.geometry.content_size.as_mut().unwrap().height = *extent;
                if let Some((origin, width)) = primary {
                    w.geometry.target_position.as_mut().unwrap().x = origin;
                    w.geometry.content_size.as_mut().unwrap().width = width;
                }
                start += extent + if i % 2 == 0 { 20. } else { 35. };
            }
        });
    }
    fn primary(&self, start: f64, extent: f64) {
        self.edit(Continuity::Continuous, |c| {
            let group = c.groups.values().next().unwrap();
            let axis = group.secondary_axis.unwrap();
            for id in &group.members {
                let geometry = &mut c.windows.get_mut(id).unwrap().geometry;
                let position = geometry.target_position.as_mut().unwrap();
                let size = geometry.content_size.as_mut().unwrap();
                match axis {
                    Axis::Vertical => {
                        position.x = start;
                        size.width = extent;
                    }
                    Axis::Horizontal => {
                        position.y = start;
                        size.height = extent;
                    }
                }
            }
        });
    }
}
struct Call {
    request: Request,
    reply: oneshot::Sender<Transmission>,
}
async fn call(calls: &mut mpsc::UnboundedReceiver<Call>) -> Call {
    tokio::time::timeout(Duration::from_secs(2), calls.recv())
        .await
        .expect("next command deadline")
        .expect("command owner")
}
async fn quiet(calls: &mut mpsc::UnboundedReceiver<Call>, ms: u64) {
    if let Ok(call) = tokio::time::timeout(Duration::from_millis(ms), calls.recv()).await {
        panic!("unexpected native command: {:?}", call.map(|c| c.request));
    }
}
fn handled(peer: &Peer, call: Call, commit: bool) {
    peer.apply(&call.request, commit);
    call.reply.send(Transmission::Handled).unwrap();
}

async fn scripted<F, Fut>(
    initial: DesktopCapture,
    config: LongcatConfig,
    extra: &[&str],
    refresh_delay: u64,
    script: F,
) -> (io::Result<()>, Vec<Value>, usize, usize)
where
    F: FnOnce(Peer, mpsc::UnboundedReceiver<Call>, oneshot::Sender<()>, Arc<AtomicUsize>) -> Fut,
    Fut: Future<Output = ()>,
{
    scripted_output(initial, config, extra, refresh_delay, false, script).await
}

async fn scripted_output<F, Fut>(
    initial: DesktopCapture,
    config: LongcatConfig,
    extra: &[&str],
    refresh_delay: u64,
    fail_pending_output: bool,
    script: F,
) -> (io::Result<()>, Vec<Value>, usize, usize)
where
    F: FnOnce(Peer, mpsc::UnboundedReceiver<Call>, oneshot::Sender<()>, Arc<AtomicUsize>) -> Fut,
    Fut: Future<Output = ()>,
{
    let (publisher, observer) = Publisher::new(Arc::new(initial.clone()), 64);
    let peer = Peer {
        publisher: Arc::new(publisher),
        current: Arc::new(Mutex::new(initial)),
    };
    let (tx, rx) = mpsc::unbounded_channel();
    let executor: Executor = Arc::new(move |request| {
        let tx = tx.clone();
        async move {
            let (reply, result) = oneshot::channel();
            if tx.send(Call { request, reply }).is_err() {
                return Transmission::Unsent("script ended".into());
            }
            result
                .await
                .unwrap_or(Transmission::PossiblySent("script dropped receipt".into()))
        }
        .boxed()
    });
    let probes = Arc::new(AtomicUsize::new(0));
    let probe_count = probes.clone();
    let refreshes = Arc::new(AtomicUsize::new(0));
    let refresh_count = refreshes.clone();
    let services = Services {
        verify: Box::new(move || {
            probe_count.fetch_add(1, Ordering::SeqCst);
            std::future::ready(Ok(executor.clone())).boxed()
        }),
        refresh: Box::new(move |_, _| {
            refresh_count.fetch_add(1, Ordering::SeqCst);
            async move {
                tokio::time::sleep(Duration::from_millis(refresh_delay)).await;
                Ok(())
            }
            .boxed()
        }),
    };
    let (stop, stopped) = oneshot::channel();
    let command = command(extra);
    let mut rows = Vec::new();
    let mut failed = false;
    let mut sink = |row: Value| {
        if fail_pending_output
            && !failed
            && row["type"] == "longcat-feedback"
            && row["current"]["commands"]
                .as_array()
                .is_some_and(|commands| !commands.is_empty())
        {
            failed = true;
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "scripted diagnostic failure",
            ));
        }
        rows.push(row);
        Ok(())
    };
    let _keepalive = peer.clone();
    let drive = stock::drive(
        observer,
        services,
        &command,
        &config,
        &mut sink,
        async move { stopped.await.map_err(io::Error::other) }.boxed(),
    );
    let (result, ()) = tokio::join!(drive, script(peer, rx, stop, probes.clone()));
    (
        result,
        rows,
        probes.load(Ordering::SeqCst),
        refreshes.load(Ordering::SeqCst),
    )
}

#[tokio::test]
async fn diagnostic_failure_revokes_tail_but_drains_the_owned_receipt() {
    let (result, rows, _, _) = scripted_output(
        capture(1, false, &[450., 450.]),
        config(),
        &[],
        0,
        true,
        |peer, mut calls, stop, _| async move {
            let _keep_stop = stop;
            let first = call(&mut calls).await;
            peer.apply(&first.request, true);
            tokio::time::sleep(Duration::from_millis(20)).await;
            first
                .reply
                .send(Transmission::Handled)
                .expect("runner must still own receipt after sink failure");
            assert!(
                calls.recv().await.is_none(),
                "diagnostic failure must not admit a tail"
            );
        },
    )
    .await;
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::BrokenPipe);
    assert_eq!(completed(&rows)[0]["commands"][0]["outcome"], "Handled");
    assert_eq!(rows.last().unwrap()["counters"]["submissions"], 1);
}

#[tokio::test]
async fn queued_loss_then_healthy_same_epoch_never_restores_authority() {
    let (result, rows, probes, _) = scripted(
        capture(1, false, &[450., 450.]),
        config(),
        &[],
        0,
        |peer, mut calls, stop, _| async move {
            let first = call(&mut calls).await;
            peer.edit(Continuity::Discontinuous(LossReason::Disconnected), |c| {
                c.connected = false
            });
            peer.edit(Continuity::Continuous, |c| c.connected = true);
            first.reply.send(Transmission::Handled).unwrap();
            quiet(&mut calls, 70).await;
            stop.send(()).unwrap();
        },
    )
    .await;
    result.unwrap();
    assert_eq!(probes, 1);
    assert_eq!(rows.last().unwrap()["counters"]["submissions"], 1);
    assert!(rows.iter().any(|r| r["type"] == "longcat-feedback"
        && r["ready"] == false
        && r["version"].as_u64().is_some_and(|v| v > 1)));
}
fn config() -> LongcatConfig {
    LongcatConfig {
        // Existing convergence fixtures exercise the legacy unrestricted follow-focus path.
        focus_sizing: crate::config::FocusSizing::FollowFocus,
        ignore_floating: false,
        ignore_workspace_switch: false,
        resize_debounce_ms: 10,
        ..LongcatConfig::default()
    }
}

#[tokio::test]
async fn sticky_columns_preserve_achieved_sizes_in_other_columns_and_workspaces() {
    let mut c = capture(1, false, &[450., 450.]);
    let a = c.groups.keys().next().unwrap().clone();
    let mut b = a.clone();
    b.workspace.native = NativeId::Text("ws-b".into());
    let mut lateral = a.clone();
    lateral.position = NativeId::Number(1);
    let mut w = c.workspaces[&a.workspace].clone();
    w.key = b.workspace.clone();
    w.active = false;
    w.focused = false;
    c.workspaces.insert(w.key.clone(), w);
    for (key, heights, x, prefix) in [
        (&b, [525., 375.], 20., "b"),
        (&lateral, [360., 540.], 880., "l"),
    ] {
        let mut group = c.groups[&a].clone();
        group.key = key.clone();
        let mut y = 50.;
        for (i, id) in group.members.iter_mut().enumerate() {
            let mut w = c.windows[id].clone();
            w.key.native = NativeId::Text(format!("{prefix}{i}"));
            w.workspace = Some(key.workspace.clone());
            w.group = Some(key.clone());
            w.active = false;
            w.geometry.target_position = Some(Point { x, y });
            w.geometry.content_size.as_mut().unwrap().height = heights[i];
            y += heights[i] + 20.;
            id.clone_from(&w.key);
            c.windows.insert(w.key.clone(), w);
        }
        c.groups.insert(key.clone(), group);
    }
    let mut float = c.windows[&c.groups[&a].members[0]].clone();
    float.key.native = NativeId::Text("float".into());
    float.placement = Placement::Floating;
    float.active = false;
    float.group = None;
    c.windows.insert(float.key.clone(), float.clone());
    let sticky = LongcatConfig {
        resize_debounce_ms: 10,
        ..Default::default()
    };
    let (result, rows, _, _) = scripted(c, sticky, &[], 0, |peer, mut calls, stop, _| async move {
        let focus = |key: &GroupKey, row: usize| {
            peer.edit(Continuity::Continuous, |c| {
                c.active_window = Some(c.groups[key].members[row].clone());
            })
        };
        let workspace = |key: &GroupKey| {
            peer.edit(Continuity::Continuous, |c| {
                for ws in c.workspaces.values_mut() {
                    ws.focused = ws.key == key.workspace;
                    ws.active = ws.focused;
                }
            })
        };
        let sizes = |key: &GroupKey| {
            let c = peer.current.lock().unwrap();
            c.groups[key]
                .members
                .iter()
                .map(|id| c.windows[id].geometry.content_size.unwrap().height)
                .collect::<Vec<_>>()
        };
        quiet(&mut calls, 25).await; // Startup only arms A0, despite background floater.
        focus(&lateral, 1); // Direct/window-click equivalent.
        quiet(&mut calls, 25).await;
        workspace(&b);
        focus(&b, 0);
        quiet(&mut calls, 25).await;
        focus(&a, 0); // Families may arrive in opposite orders.
        workspace(&a);
        quiet(&mut calls, 25).await;
        assert_eq!(sizes(&a), [450., 450.]);
        assert_eq!(sizes(&b), [525., 375.]);
        focus(&a, 1);
        let first = call(&mut calls).await;
        assert!(matches!(&first.request, Request::Edge(edge) if edge.request.group == a));
        workspace(&b);
        focus(&b, 0);
        quiet(&mut calls, 20).await;
        peer.apply(&first.request, true); // Already submitted; commit while B is focused.
        let partial = sizes(&a);
        first.reply.send(Transmission::Handled).unwrap();
        workspace(&a);
        focus(&a, 1);
        quiet(&mut calls, 25).await;
        assert_ne!(partial, [450., 450.]);
        assert_eq!(sizes(&a), partial);
        peer.edit(Continuity::Continuous, |c| {
            c.active_window = Some(float.key)
        });
        focus(&a, 0);
        quiet(&mut calls, 25).await;
        focus(&a, 1);
        let next = call(&mut calls).await; // Reuses the measured gain from the late response.
        assert!(matches!(&next.request, Request::Edge(edge) if edge.request.group == a));
        handled(&peer, next, true);
        quiet(&mut calls, 25).await;
        assert_eq!(sizes(&a), [270., 630.]);
        assert_eq!(sizes(&b), [525., 375.]);
        assert_eq!(sizes(&lateral), [360., 540.]);
        peer.vector(&[315., 585.]);
        quiet(&mut calls, 25).await;
        assert_eq!(sizes(&a), [315., 585.]);
        stop.send(()).unwrap();
        assert!(
            calls.recv().await.is_none(),
            "sticky shutdown must not restore"
        );
    })
    .await;
    result.unwrap();
    let attempts = completed(&rows);
    assert_eq!(attempts.len(), 2);
    assert_eq!(attempts[0]["commands"][0]["outcome"], "Handled");
    assert_eq!(attempts[0]["commands"][0]["response"]["kind"], "Progress");
    assert_eq!(attempts[1]["result"]["end"], "Settled");
    let last = rows.last().unwrap();
    assert_eq!(last["counters"]["submissions"], 2);
    assert_eq!(last["counters"]["guidance"], 1);
}

#[tokio::test]
async fn sticky_columns_discard_unspent_permission_on_topology_and_epoch_changes() {
    let sticky = LongcatConfig {
        resize_debounce_ms: 40,
        ..Default::default()
    };
    let (result, rows, _, _) = scripted(
        capture(1, false, &[450., 450.]),
        sticky,
        &[],
        0,
        |peer, mut calls, stop, _| async move {
            tokio::time::sleep(Duration::from_millis(10)).await;
            peer.focus(Some(1)); // Permit a goal, but before the first quiet deadline.
            peer.edit(Continuity::Continuous, |c| {
                c.groups.values_mut().next().unwrap().membership = Evidence::Inferred;
            });
            peer.edit(Continuity::Continuous, |c| {
                c.groups.values_mut().next().unwrap().membership = Evidence::Reported;
            });
            quiet(&mut calls, 60).await;
            peer.primary(30., 795.); // Defer a second qualifying move for geometry quietness.
            peer.focus(Some(0));
            peer.edit(Continuity::Discontinuous(LossReason::EpochChanged), |c| {
                *c = capture(2, false, &[400., 500.]);
            });
            quiet(&mut calls, 60).await;
            peer.focus(Some(1)); // The fresh epoch can arm a new, unrelated transition.
            handled(&peer, call(&mut calls).await, true);
            handled(&peer, call(&mut calls).await, true);
            quiet(&mut calls, 65).await;
            let c = peer.current.lock().unwrap();
            let sizes: Vec<_> = c
                .groups
                .values()
                .next()
                .unwrap()
                .members
                .iter()
                .map(|id| c.windows[id].geometry.content_size.unwrap().height)
                .collect();
            assert_eq!(sizes, [270., 630.]);
            stop.send(()).unwrap();
        },
    )
    .await;
    result.unwrap();
    let attempts = completed(&rows);
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0]["goal"]["inputs"]["group"]["source"]["epoch"], 2);
    assert_eq!(rows.last().unwrap()["counters"]["submissions"], 2);
}
fn completed(rows: &[Value]) -> Vec<&Value> {
    rows.iter()
        .filter(|r| r["type"] == "longcat-feedback-completed")
        .map(|r| &r["attempt"])
        .collect()
}

#[test]
fn stock_is_explicit_default_and_axis_minima_are_independent() {
    let cmd = command(&["--minimum-width", "83"]);
    assert_eq!(
        cmd.umbriel_control,
        crate::commands::longcat::UmbrielControl::Stock
    );
    let config = cmd.compose(LongcatConfig::default()).unwrap();
    assert_eq!((config.minimum_height, config.minimum_width), (60, 83));
    assert_eq!(
        config.focus_sizing,
        crate::config::FocusSizing::StickyColumns
    );
    assert!(config.ignore_floating);
    assert!(config.ignore_workspace_switch);
    assert_eq!(
        command(&["--focus-sizing", "follow-focus"])
            .compose(config.clone())
            .unwrap()
            .focus_sizing,
        crate::config::FocusSizing::FollowFocus
    );
    let flipped = command(&["--no-ignore-floating", "--no-ignore-workspace-switch"])
        .compose(config.clone())
        .unwrap();
    assert!(!flipped.ignore_floating);
    assert!(!flipped.ignore_workspace_switch);
    assert!(command(&["--minimum-width", "0"]).compose(config).is_err());
    assert_eq!(
        command(&["--umbriel-control", "conditional"]).umbriel_control,
        crate::commands::longcat::UmbrielControl::Conditional
    );
}

#[tokio::test]
async fn quiet_single_capture_drives_both_axes_and_restores_without_duplicate_events() {
    for horizontal in [false, true] {
        let (result, rows, probes, refreshes) = scripted(
            capture(1, horizontal, &[450., 450.]),
            config(),
            &[],
            0,
            |peer, mut calls, stop, _| async move {
                let first = call(&mut calls).await;
                let Request::Edge(edge) = &first.request else {
                    panic!()
                };
                assert_eq!(edge.travel, 16.);
                assert_eq!(
                    edge.request.axis,
                    if horizontal {
                        Axis::Horizontal
                    } else {
                        Axis::Vertical
                    }
                );
                handled(&peer, first, true);
                handled(&peer, call(&mut calls).await, true);
                quiet(&mut calls, 30).await;
                peer.focus(None);
                handled(&peer, call(&mut calls).await, true);
                quiet(&mut calls, 30).await;
                stop.send(()).unwrap();
            },
        )
        .await;
        result.unwrap();
        assert_eq!(probes, 1);
        assert_eq!(refreshes, 0);
        assert_eq!(
            completed(&rows)
                .iter()
                .filter(|a| a["result"]["end"] == "Settled")
                .count(),
            2
        );
        let final_row = rows.last().unwrap();
        assert_eq!(final_row["counters"]["guidance"], 0);
        for pref in final_row["preferences"].as_array().unwrap() {
            assert_eq!(pref["neutral_weight"], 450.);
            assert!(pref["active_share"].is_null());
        }
    }
}

#[tokio::test]
async fn response_before_reply_cannot_advance_and_focus_change_cancels_old_tail() {
    let (result, rows, _, _) = scripted(
        capture(1, false, &[450., 450.]),
        config(),
        &[],
        0,
        |peer, mut calls, stop, _| async move {
            let first = call(&mut calls).await;
            peer.apply(&first.request, true);
            quiet(&mut calls, 40).await;
            peer.focus(None);
            first.reply.send(Transmission::Handled).unwrap();
            let restore = call(&mut calls).await;
            let Request::Edge(edge) = &restore.request else {
                panic!()
            };
            assert!(edge.travel < 0., "old emphasis tail escaped after blur");
            handled(&peer, restore, true);
            quiet(&mut calls, 25).await;
            stop.send(()).unwrap();
        },
    )
    .await;
    result.unwrap();
    assert!(
        completed(&rows)
            .iter()
            .any(|a| a["result"]["end"]["Retired"] == "FocusChanged")
    );
    assert_eq!(
        rows.iter()
            .filter(|r| r["type"] == "longcat-edge-command")
            .count(),
        2
    );
}

#[tokio::test]
async fn loss_and_fresh_epoch_do_not_bypass_pending_receipt_or_replay_delta() {
    let (result, rows, probes, _) = scripted(
        capture(1, false, &[450., 450.]),
        config(),
        &[],
        0,
        |peer, mut calls, stop, probes| async move {
            let first = call(&mut calls).await;
            peer.edit(Continuity::Discontinuous(LossReason::Disconnected), |c| {
                c.connected = false
            });
            peer.edit(Continuity::Discontinuous(LossReason::EpochChanged), |c| {
                *c = capture(2, false, &[450., 450.])
            });
            quiet(&mut calls, 40).await;
            assert_eq!(
                probes.load(Ordering::SeqCst),
                1,
                "new authority before receipt drain"
            );
            first
                .reply
                .send(Transmission::PossiblySent(
                    "old connection reply lost".into(),
                ))
                .unwrap();
            let fresh = call(&mut calls).await;
            let Request::Edge(edge) = &fresh.request else {
                panic!()
            };
            assert_eq!(edge.request.target.scope.epoch, Epoch(2));
            assert_eq!(edge.travel, 16.);
            handled(&peer, fresh, true);
            handled(&peer, call(&mut calls).await, true);
            quiet(&mut calls, 25).await;
            stop.send(()).unwrap();
            handled(&peer, call(&mut calls).await, true);
        },
    )
    .await;
    result.unwrap();
    assert_eq!(probes, 2);
    assert!(
        completed(&rows)
            .iter()
            .any(|a| a["commands"][0]["outcome"]["PossiblySent"].is_object())
    );
}

#[tokio::test]
async fn silent_command_queries_once_waits_for_refresh_and_holds_limited_goal() {
    let (result, rows, _, refreshes) = scripted(
        capture(1, false, &[450., 450.]),
        config(),
        &[],
        100,
        |_, mut calls, stop, _| async move {
            call(&mut calls)
                .await
                .reply
                .send(Transmission::Handled)
                .unwrap();
            quiet(&mut calls, 220).await;
            stop.send(()).unwrap();
        },
    )
    .await;
    result.unwrap();
    assert_eq!(refreshes, 1);
    let attempts = completed(&rows);
    assert_eq!(attempts.len(), 1);
    assert!(attempts[0]["result"]["end"]["Limited"].is_object());
    assert_eq!(attempts[0]["commands"].as_array().unwrap().len(), 1);
    let refresh_done = rows
        .iter()
        .position(|r| r["type"] == "longcat-windows-refresh")
        .unwrap();
    let limited = rows
        .iter()
        .position(|r| r["type"] == "longcat-feedback-completed")
        .unwrap();
    assert!(
        refresh_done < limited,
        "classified absence before owned refresh finished"
    );
}

#[tokio::test]
async fn continuous_motion_yields_then_teaches_share_and_blur_uses_current_preferences() {
    let mut cfg = config();
    cfg.resize_debounce_ms = 30;
    let (result, rows, _, _) = scripted(
        capture(1, false, &[450., 450.]),
        cfg,
        &[],
        0,
        |peer, mut calls, stop, _| async move {
            handled(&peer, call(&mut calls).await, true);
            handled(&peer, call(&mut calls).await, true);
            quiet(&mut calls, 45).await;
            for a in [610., 590., 570., 550., 540.] {
                peer.vector(&[a, 900. - a]);
                quiet(&mut calls, 15).await;
            }
            quiet(&mut calls, 60).await;
            peer.focus(None);
            handled(&peer, call(&mut calls).await, true);
            handled(&peer, call(&mut calls).await, true);
            quiet(&mut calls, 45).await;
            peer.focus(Some(0));
            handled(&peer, call(&mut calls).await, true);
            quiet(&mut calls, 45).await;
            {
                let c = peer.current.lock().unwrap();
                assert_eq!(
                    c.windows
                        .values()
                        .next()
                        .unwrap()
                        .geometry
                        .content_size
                        .unwrap()
                        .height,
                    540.
                );
            }
            stop.send(()).unwrap();
            handled(&peer, call(&mut calls).await, true);
        },
    )
    .await;
    result.unwrap();
    let pref = &rows.last().unwrap()["preferences"][0];
    assert_eq!(pref["neutral_weight"], 450.);
    assert!((pref["active_share"].as_f64().unwrap() - 0.6).abs() < 1e-9);
    assert_eq!(rows.last().unwrap()["counters"]["guidance"], 1);
}

#[tokio::test]
async fn two_axis_drag_retains_settled_reference_until_both_axes_are_quiet() {
    let mut cfg = config();
    cfg.resize_debounce_ms = 30;
    let (result, rows, _, _) = scripted(
        capture(1, false, &[1064., 1064.]),
        cfg,
        &[],
        0,
        |peer, mut calls, stop, _| async move {
            // Live stack: equal 1064px contents settle to 1490/638 emphasis.
            handled(&peer, call(&mut calls).await, true);
            handled(&peer, call(&mut calls).await, true);
            quiet(&mut calls, 45).await;
            for (i, a) in [1400., 1300., 1200.].into_iter().enumerate() {
                peer.resize(
                    &[a, 2128. - a],
                    Some((1926. - i as f64 * 20., 1904. + i as f64 * 30.)),
                );
                quiet(&mut calls, 15).await;
            }
            // Secondary motion stops, but width/x movement continues past its
            // quiet deadline. This must neither write nor accept guidance yet.
            for i in 0..5 {
                peer.primary(1800. - i as f64 * 10., 2000. + i as f64 * 20.);
                quiet(&mut calls, 15).await;
            }
            quiet(&mut calls, 55).await;
            peer.focus(None);
            handled(&peer, call(&mut calls).await, true);
            handled(&peer, call(&mut calls).await, true);
            quiet(&mut calls, 45).await;
            peer.focus(Some(0));
            handled(&peer, call(&mut calls).await, true);
            quiet(&mut calls, 45).await;
            assert_eq!(
                peer.current
                    .lock()
                    .unwrap()
                    .windows
                    .values()
                    .next()
                    .unwrap()
                    .geometry
                    .content_size
                    .unwrap()
                    .height,
                1200.
            );
            stop.send(()).unwrap();
            handled(&peer, call(&mut calls).await, true);
        },
    )
    .await;
    result.unwrap();
    let final_row = rows.last().unwrap();
    assert_eq!(final_row["counters"]["acquisitions"], 1);
    assert_eq!(final_row["counters"]["guidance"], 1);
    let pref = &final_row["preferences"][0];
    assert_eq!(pref["neutral_weight"], 1064.);
    assert!((pref["active_share"].as_f64().unwrap() - 1200. / 2128.).abs() < 1e-9);
    let accepted = rows
        .iter()
        .find(|r| r["counters"]["guidance"] == 1)
        .unwrap();
    assert_eq!(
        accepted["version"], 11,
        "guidance before final primary movement"
    );
}

#[tokio::test]
async fn primary_only_drag_defers_focus_execution_without_teaching_share() {
    for horizontal in [false, true] {
        let mut cfg = config();
        cfg.resize_debounce_ms = 30;
        let (result, rows, _, _) = scripted(
            capture(1, horizontal, &[450., 450.]),
            cfg,
            &[],
            0,
            |peer, mut calls, stop, _| async move {
                handled(&peer, call(&mut calls).await, true);
                handled(&peer, call(&mut calls).await, true);
                quiet(&mut calls, 45).await;
                for i in 0..8 {
                    peer.primary(20. + i as f64, 810. + i as f64 * 10.);
                    if i == 0 {
                        peer.focus(Some(1));
                    }
                    quiet(&mut calls, 15).await;
                }
                let fresh = call(&mut calls).await;
                let Request::Edge(edge) = &fresh.request else {
                    panic!()
                };
                assert_eq!(edge.travel, -16., "reused the old empirical scale");
                handled(&peer, fresh, true);
                handled(&peer, call(&mut calls).await, true);
                quiet(&mut calls, 45).await;
                stop.send(()).unwrap();
                handled(&peer, call(&mut calls).await, true);
            },
        )
        .await;
        result.unwrap();
        assert_eq!(rows.last().unwrap()["counters"]["acquisitions"], 1);
        assert_eq!(rows.last().unwrap()["counters"]["guidance"], 0);
        for p in rows.last().unwrap()["preferences"].as_array().unwrap() {
            assert_eq!(p["neutral_weight"], 450.);
            assert!(p["active_share"].is_null());
        }
    }
}

#[tokio::test]
async fn primary_change_during_pending_command_drains_before_learning_new_geometry() {
    let mut cfg = config();
    cfg.resize_debounce_ms = 25;
    let (result, rows, _, _) = scripted(
        capture(1, false, &[450., 450.]),
        cfg,
        &[],
        0,
        |peer, mut calls, stop, _| async move {
            let first = call(&mut calls).await;
            peer.resize(&[420., 480.], Some((100., 1100.)));
            quiet(&mut calls, 60).await;
            first.reply.send(Transmission::Handled).unwrap();
            quiet(&mut calls, 60).await;
            stop.send(()).unwrap();
            while let Some(call) = calls.recv().await {
                handled(&peer, call, true);
            }
        },
    )
    .await;
    result.unwrap();
    assert_eq!(completed(&rows)[0]["commands"].as_array().unwrap().len(), 1);
    assert!(
        rows.iter()
            .flat_map(|r| r["guidance"].as_array().into_iter().flatten())
            .any(|g| g["reason"] == "UnattributedOverlap")
    );
    assert!(
        (rows.last().unwrap()["preferences"][0]["active_share"]
            .as_f64()
            .unwrap()
            - 420. / 900.)
            .abs()
            < 1e-9
    );
}

#[test]
fn presentation_or_output_change_resets_reference_instead_of_learning_context_resize() {
    for presentation in [false, true] {
        let mut control = super::feedback::Control::new(&config(), 1500).unwrap();
        let mut c = capture(1, false, &[630., 270.]);
        control.install(&c, 0).unwrap();
        control.install(&c, 10).unwrap();
        assert!(control.feedback.current().is_none());
        c.version.0 += 1;
        if presentation {
            c.windows
                .values_mut()
                .next()
                .unwrap()
                .presentation
                .title_bar = Some(false);
        } else {
            c.outputs.values_mut().next().unwrap().scale = Some(2.);
        }
        for (i, w) in c.windows.values_mut().enumerate() {
            w.geometry.content_size.as_mut().unwrap().height = [540., 360.][i];
            w.geometry.target_position.as_mut().unwrap().y = [50., 610.][i];
        }
        control.install(&c, 11).unwrap();
        control.install(&c, 21).unwrap();
        assert_eq!(control.feedback.counters().acquisitions, 2);
        assert_eq!(control.feedback.counters().guidance, 0);
        assert!(control.feedback.preferences()[0].active_share.is_none());
        assert_eq!(
            control.feedback.current().unwrap().goal.targets[0].extent,
            630
        );
    }
}

#[tokio::test]
async fn cumulative_late_commits_keep_budget_and_latest_motion_key_without_learning() {
    let (result, rows, _, _) = scripted(
        capture(1, false, &[400., 300., 200.]),
        config(),
        &[],
        0,
        |peer, mut calls, stop, _| async move {
            for _ in 0..3 {
                handled(&peer, call(&mut calls).await, false);
            }
            quiet(&mut calls, 20).await;
            peer.edit(Continuity::Continuous, |c| {
                for (w, h) in c.windows.values_mut().zip([416., 284., 200.]) {
                    w.geometry.content_size.as_mut().unwrap().height = h;
                }
            });
            quiet(&mut calls, 20).await;
            peer.edit(Continuity::Continuous, |c| {
                for (w, h) in c.windows.values_mut().zip([630., 162., 108.]) {
                    w.geometry.content_size.as_mut().unwrap().height = h;
                }
            });
            quiet(&mut calls, 30).await;
            stop.send(()).unwrap();
            // Shutdown is allowed to drain with an honestly uncertain/unsent tail.
            while let Some(call) = calls.recv().await {
                handled(&peer, call, true);
            }
        },
    )
    .await;
    result.unwrap();
    assert_eq!(rows.last().unwrap()["counters"]["guidance"], 0);
    let first = completed(&rows)[0];
    assert_eq!(first["result"]["end"], "Settled");
    assert_eq!(first["goal"]["inputs"]["content_budget"], 900.);
    let prefs = rows.last().unwrap()["preferences"].as_array().unwrap();
    assert_eq!(
        prefs
            .iter()
            .map(|p| p["neutral_weight"].as_f64().unwrap())
            .collect::<Vec<_>>(),
        [400., 300., 200.]
    );
}

#[tokio::test]
async fn clamped_recipient_tail_compensation_is_limited_without_teaching_siblings() {
    for constrained in [[400., 284., 216.], [392., 300., 208.]] {
        for reply_first in [false, true] {
            let (result, rows, _, _) = scripted(
                capture(1, false, &[400., 300., 200.]),
                config(),
                &[],
                0,
                move |peer, mut calls, stop, _| async move {
                    let first = call(&mut calls).await;
                    let mut reply = Some(first.reply);
                    if reply_first {
                        reply.take().unwrap().send(Transmission::Handled).unwrap();
                    }
                    // Real native recipient maximum: its boundary does not move,
                    // but the requested donor loses the 16px and the residual last
                    // row gets it. This must not teach a fresh sibling ratio and
                    // acquire another 16px attempt against the same native clamp.
                    peer.vector(&constrained);
                    if let Some(reply) = reply {
                        reply.send(Transmission::Handled).unwrap();
                    }
                    quiet(&mut calls, 120).await;
                    stop.send(()).unwrap();
                    while let Some(call) = calls.recv().await {
                        handled(&peer, call, true);
                    }
                },
            )
            .await;
            result.unwrap();
            assert_eq!(rows.last().unwrap()["counters"]["guidance"], 0);
            assert_eq!(rows.last().unwrap()["counters"]["submissions"], 1);
            let end = &completed(&rows)[0]["result"]["end"];
            assert!(end["Limited"]["Executor"].is_object(), "{end}");
            for (p, expected) in rows.last().unwrap()["preferences"]
                .as_array()
                .unwrap()
                .iter()
                .zip([400., 300., 200.])
            {
                assert_eq!(p["neutral_weight"], expected);
                assert!(p["active_share"].is_null());
                assert!(p["manual_floor"].is_null());
            }
        }
    }
}

#[tokio::test]
async fn coupled_native_response_is_limited_not_guidance_or_reacquisition_loop() {
    let (result, rows, _, _) = scripted(
        capture(1, false, &[400., 300., 200.]),
        config(),
        &[],
        0,
        |peer, mut calls, stop, _| async move {
            let first = call(&mut calls).await;
            peer.vector(&[416., 292., 192.]); // requested boundary +16, another +8
            first.reply.send(Transmission::Handled).unwrap();
            quiet(&mut calls, 120).await;
            stop.send(()).unwrap();
            while let Some(call) = calls.recv().await {
                handled(&peer, call, true);
            }
        },
    )
    .await;
    result.unwrap();
    assert_eq!(completed(&rows).len(), 1);
    assert!(
        completed(&rows)[0]["result"]["end"]["Limited"]["Executor"]["reason"]
            .as_str()
            .unwrap()
            .contains("coupled native")
    );
    assert_eq!(rows.last().unwrap()["counters"]["guidance"], 0);
    assert_eq!(rows.last().unwrap()["counters"]["submissions"], 1);
}

#[tokio::test]
async fn shutdown_with_unanswered_edge_is_bounded_and_never_replays() {
    let started = tokio::time::Instant::now();
    let (result, rows, _, _) = scripted(
        capture(1, false, &[450., 450.]),
        config(),
        &[],
        0,
        |_, mut calls, stop, _| async move {
            let pending = call(&mut calls).await;
            stop.send(()).unwrap();
            tokio::time::sleep(Duration::from_millis(160)).await;
            drop(pending);
            assert!(calls.recv().await.is_none());
        },
    )
    .await;
    result.unwrap();
    assert!(started.elapsed() < Duration::from_secs(1));
    let completed = completed(&rows);
    assert_eq!(completed.len(), 1);
    assert!(completed[0]["commands"][0]["outcome"]["PossiblySent"].is_object());
    assert_eq!(rows.last().unwrap()["counters"]["submissions"], 1);
}

#[tokio::test]
async fn topology_change_stops_old_tail_and_acquires_new_order_after_receipt() {
    let (result, rows, _, _) = scripted(
        capture(1, false, &[400., 300., 200.]),
        config(),
        &[],
        0,
        |peer, mut calls, stop, _| async move {
            let first = call(&mut calls).await;
            peer.apply(&first.request, true);
            peer.edit(Continuity::Continuous, |c| {
                let group = c.groups.values_mut().next().unwrap();
                group.members.reverse();
                let mut start = 50.;
                for id in &group.members {
                    let w = c.windows.get_mut(id).unwrap();
                    w.geometry.target_position.as_mut().unwrap().y = start;
                    start += w.geometry.content_size.unwrap().height + 20.;
                }
            });
            quiet(&mut calls, 25).await;
            first.reply.send(Transmission::Handled).unwrap();
            let next = call(&mut calls).await;
            let Request::Edge(edge) = &next.request else {
                panic!()
            };
            assert_eq!(
                edge.request.following.native,
                NativeId::Text("w0".into()),
                "old ordered tail escaped"
            );
            assert_eq!(
                edge.travel.abs(),
                16.,
                "old geometry scale crossed topology change"
            );
            handled(&peer, next, true);
            stop.send(()).unwrap();
            while let Some(call) = calls.recv().await {
                handled(&peer, call, true);
            }
        },
    )
    .await;
    result.unwrap();
    let attempts = completed(&rows);
    assert_eq!(attempts[0]["commands"].as_array().unwrap().len(), 1);
    assert_eq!(attempts[0]["result"]["end"]["Retired"], "TopologyChanged");
    assert_eq!(rows.last().unwrap()["counters"]["guidance"], 0);
}

#[tokio::test]
async fn output_context_change_reacquires_but_unrelated_output_does_not_reset_quietness() {
    let (result, rows, _, _) = scripted(
        capture(1, false, &[450., 450.]),
        config(),
        &[],
        0,
        |peer, mut calls, stop, _| async move {
            let first = call(&mut calls).await;
            peer.apply(&first.request, true);
            peer.edit(Continuity::Continuous, |c| {
                c.outputs
                    .values_mut()
                    .next()
                    .unwrap()
                    .usable_area
                    .as_mut()
                    .unwrap()
                    .size
                    .height = 1200.;
            });
            first.reply.send(Transmission::Handled).unwrap();
            let next = call(&mut calls).await;
            let Request::Edge(edge) = &next.request else {
                panic!()
            };
            assert_eq!(edge.travel, 16.);
            assert!((edge.request.fraction - 16. / 1200.).abs() < 1e-9);
            // Scripted transfer scale follows this changed context for the first
            // response, then the real empirical gain is used for the remaining move.
            handled(&peer, next, true);
            handled(&peer, call(&mut calls).await, true);
            quiet(&mut calls, 25).await;
            peer.edit(Continuity::Continuous, |c| {
                let mut output = c.outputs.values().next().unwrap().clone();
                output.key.name = "UNRELATED".into();
                output.scale = Some(2.);
                c.outputs.insert(output.key.clone(), output);
            });
            quiet(&mut calls, 25).await;
            stop.send(()).unwrap();
            while let Some(call) = calls.recv().await {
                handled(&peer, call, true);
            }
        },
    )
    .await;
    result.unwrap();
    assert_eq!(rows.last().unwrap()["counters"]["guidance"], 0);
    assert!(
        completed(&rows)
            .iter()
            .any(|a| a["result"]["end"]["Retired"] == "ContextChanged")
    );
}

#[tokio::test]
async fn seventy_focus_changes_have_no_historical_lifetime_veto_or_neutral_drift() {
    let mut cfg = config();
    cfg.resize_debounce_ms = 0;
    let (result, rows, _, _) = scripted(
        capture(1, false, &[450., 450.]),
        cfg,
        &[],
        0,
        |peer, mut calls, stop, _| async move {
            handled(&peer, call(&mut calls).await, true);
            handled(&peer, call(&mut calls).await, true);
            quiet(&mut calls, 2).await;
            for i in 0..70 {
                peer.focus(Some((i + 1) % 2));
                handled(&peer, call(&mut calls).await, true);
                quiet(&mut calls, 2).await;
            }
            stop.send(()).unwrap();
            handled(&peer, call(&mut calls).await, true);
        },
    )
    .await;
    result.unwrap();
    assert!(
        rows.last().unwrap()["counters"]["settled"]
            .as_u64()
            .unwrap()
            > 64
    );
    for p in rows.last().unwrap()["preferences"].as_array().unwrap() {
        assert_eq!(p["neutral_weight"], 450.);
        assert!(p["active_share"].is_null());
    }
}

#[tokio::test]
async fn overlapping_independent_motion_is_unattributed_guidance_after_receipt_drain() {
    for (initial, manual) in [
        (vec![450., 450.], vec![420., 480.]),
        (vec![400., 300., 200.], vec![370., 330., 200.]),
    ] {
        for reply_first in [false, true] {
            let mut cfg = config();
            cfg.resize_debounce_ms = 25;
            let manual = manual.clone();
            let share = manual[0] / manual.iter().sum::<f64>();
            let (result, rows, _, _) = scripted(
                capture(1, false, &initial),
                cfg,
                &[],
                0,
                move |peer, mut calls, stop, _| async move {
                    let first = call(&mut calls).await;
                    let mut reply = Some(first.reply);
                    if reply_first {
                        reply.take().unwrap().send(Transmission::Handled).unwrap();
                    }
                    // The requested edge was positive. Reversal is independent/ambiguous,
                    // not a coupled native clamp to be held indefinitely.
                    peer.vector(&manual);
                    quiet(&mut calls, 40).await;
                    if let Some(reply) = reply {
                        reply.send(Transmission::Handled).unwrap();
                    }
                    quiet(&mut calls, 50).await;
                    stop.send(()).unwrap();
                    while let Some(call) = calls.recv().await {
                        handled(&peer, call, true);
                    }
                },
            )
            .await;
            result.unwrap();
            assert!(
                rows.iter()
                    .flat_map(|r| r["guidance"].as_array().into_iter().flatten())
                    .any(|g| g["reason"] == "UnattributedOverlap")
            );
            assert!(
                (rows.last().unwrap()["preferences"][0]["active_share"]
                    .as_f64()
                    .unwrap()
                    - share)
                    .abs()
                    < 1e-9
            );
        }
    }
}

#[test]
fn reacquiring_fresh_families_does_not_mark_the_new_epoch_lost_again() {
    let mut control = super::feedback::Control::new(&config(), 1500).unwrap();
    let initial = capture(1, false, &[450., 450.]);
    control.install(&initial, 0).unwrap();
    control.install(&initial, 10).unwrap();
    control.lose(&initial.scope, "transport loss", 11).unwrap();
    let mut next = capture(2, false, &[450., 450.]);
    next.windows_status.health = Health::Stale(LossReason::EpochChanged);
    next.workspaces_status.health = Health::Stale(LossReason::EpochChanged);
    let mut before = Arc::new(next.clone());
    control.install(&before, 12).unwrap();
    for family in [0, 1] {
        if family == 0 {
            next.windows_status.health = Health::Current;
        } else {
            next.workspaces_status.health = Health::Current;
        }
        next.version.0 += 1;
        let after = Arc::new(next.clone());
        control
            .update(
                &DesktopUpdate::new(
                    before,
                    after.clone(),
                    Continuity::Discontinuous(LossReason::EpochChanged),
                ),
                13 + family,
            )
            .unwrap();
        before = after;
    }
    assert!(control.usable(&next));
    assert_eq!(control.feedback.input().unwrap().source.epoch, 2);
}

#[test]
fn unprojectable_group_retires_its_expired_acquisition_timer_instead_of_spinning() {
    for missing_geometry in [false, true] {
        let mut control = super::feedback::Control::new(&config(), 1500).unwrap();
        let mut c = capture(1, false, &[450., 450.]);
        control.install(&c, 0).unwrap();
        assert_eq!(control.next_deadline(false), Some(10));
        c.version.0 += 1;
        if missing_geometry {
            c.windows.values_mut().next().unwrap().geometry.content_size = None;
        } else {
            c.groups.values_mut().next().unwrap().members.pop();
        }
        control.install(&c, 20).unwrap();
        assert_eq!(control.next_deadline(false), None);
    }
}

#[tokio::test]
async fn incompatible_client_commit_during_own_response_is_not_taught_as_user_share() {
    let (result, rows, _, _) = scripted(
        capture(1, false, &[450., 450.]),
        config(),
        &[],
        0,
        |peer, mut calls, stop, _| async move {
            let first = call(&mut calls).await;
            peer.apply(&first.request, false);
            quiet(&mut calls, 5).await;
            peer.edit(Continuity::Continuous, |c| {
                // Target starts remain at the owned 466/434 allocation. The client
                // instead commits outside that bounded cumulative prediction.
                for (w, h) in c.windows.values_mut().zip([500., 400.]) {
                    w.geometry.content_size.as_mut().unwrap().height = h;
                }
            });
            first.reply.send(Transmission::Handled).unwrap();
            quiet(&mut calls, 80).await;
            stop.send(()).unwrap();
            while let Some(call) = calls.recv().await {
                handled(&peer, call, true);
            }
        },
    )
    .await;
    result.unwrap();
    assert_eq!(rows.last().unwrap()["counters"]["guidance"], 0);
    assert_eq!(rows.last().unwrap()["counters"]["submissions"], 1);
    assert!(rows.last().unwrap()["preferences"][0]["active_share"].is_null());
    assert!(completed(&rows)[0]["result"]["end"]["Limited"].is_object());
}

fn intent_and_receipt_keys(rows: &[Value]) -> (Vec<Value>, Vec<Value>) {
    let intents = rows
        .iter()
        .filter(|r| r["type"] == "longcat-edge-intent")
        .map(|r| r["key"].clone())
        .collect();
    let receipts = rows
        .iter()
        .filter(|r| r["type"] == "longcat-edge-command")
        .map(|r| r["key"].clone())
        .collect();
    (intents, receipts)
}

#[tokio::test]
async fn superseded_zero_byte_refusal_on_intervening_commit_replans_and_settles_without_refresh() {
    for receipt_first in [false, true] {
        let (result, rows, _, refreshes) = scripted(
            capture(1, false, &[450., 450.]),
            config(),
            &[],
            0,
            move |peer, mut calls, stop, _| async move {
                // Edge 1 moves target position (+16px -> 466/434) while client commit stays pending.
                let first = call(&mut calls).await;
                handled(&peer, first, false);

                // Edge 2 is planned while client commit for Edge 1 is still pending.
                let second = call(&mut calls).await;
                let Request::Edge(second_edge) = &second.request else {
                    panic!("expected stock edge");
                };
                let stale_basis = second_edge.request.basis;

                let deliver_commit = || {
                    peer.edit(Continuity::Continuous, |c| {
                        let ids = c.groups.values().next().unwrap().members.clone();
                        for (id, height) in ids.iter().zip([466., 434.]) {
                            c.windows
                                .get_mut(id)
                                .unwrap()
                                .geometry
                                .content_size
                                .as_mut()
                                .unwrap()
                                .height = height;
                        }
                    });
                };

                if receipt_first {
                    // Receipt arrives before the superseding observation reaches observer:
                    // runner must wait for fresh observation without spinning or refreshing.
                    second
                        .reply
                        .send(Transmission::Superseded(
                            "source observation superseded planned edge basis".into(),
                        ))
                        .unwrap();
                    quiet(&mut calls, 50).await;
                    deliver_commit();
                } else {
                    // Intervening client commit arrives before receipt (even past POSITION_WAIT_MS):
                    // runner must not refresh while pending and must cancel geometry expectation.
                    deliver_commit();
                    quiet(&mut calls, 50).await;
                    second
                        .reply
                        .send(Transmission::Superseded(
                            "stale or unavailable stock edge basis".into(),
                        ))
                        .unwrap();
                }

                // Runner must replan from the fresh post-commit observation, never stale basis.
                let third = call(&mut calls).await;
                let Request::Edge(third_edge) = &third.request else {
                    panic!("expected stock edge");
                };
                assert!(
                    third_edge.request.basis > stale_basis,
                    "replanned edge must use fresh basis > {:?}, got {:?}",
                    stale_basis,
                    third_edge.request.basis
                );
                handled(&peer, third, true);
                quiet(&mut calls, 30).await;
                stop.send(()).unwrap();
                while let Some(call) = calls.recv().await {
                    handled(&peer, call, true);
                }
            },
        )
        .await;
        result.unwrap();
        assert_eq!(refreshes, 0, "unsent superseded edge must never refresh");
        assert!(
            !rows
                .iter()
                .any(|r| r["type"] == "longcat-windows-refresh-start"),
            "no refresh-start event expected for superseded edge"
        );
        let attempts = completed(&rows);
        assert_eq!(attempts[0]["result"]["end"], "Settled");
        let cmds = attempts[0]["commands"].as_array().unwrap();
        assert_eq!(cmds.len(), 3);
        assert_eq!(cmds[0]["outcome"], "Handled");
        assert_eq!(cmds[1]["outcome"], "Superseded");
        assert!(cmds[1]["response"].is_null());
        assert_eq!(cmds[2]["outcome"], "Handled");
        let (intents, receipts) = intent_and_receipt_keys(&rows);
        assert_eq!(receipts, intents);
    }
}

#[tokio::test]
async fn repeated_superseded_refusals_exhaust_submission_budget_cleanly() {
    let (result, rows, _, refreshes) = scripted(
        capture(1, false, &[450., 450.]),
        config(),
        &[],
        0,
        |peer, mut calls, stop, _| async move {
            // 2 members => submission_limit = 8 * (2 - 1) + 2 = 10.
            for _ in 0..10 {
                let next = call(&mut calls).await;
                peer.edit(Continuity::Continuous, |_| {});
                next.reply
                    .send(Transmission::Superseded("continuous churn".into()))
                    .unwrap();
            }
            quiet(&mut calls, 60).await;
            stop.send(()).unwrap();
        },
    )
    .await;
    result.unwrap();
    assert_eq!(refreshes, 0);
    let attempts = completed(&rows);
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0]["result"]["end"]["Limited"], "SubmissionBudget");
    assert_eq!(attempts[0]["commands"].as_array().unwrap().len(), 10);
    let (intents, receipts) = intent_and_receipt_keys(&rows);
    assert_eq!(receipts, intents);
}

#[tokio::test]
async fn focus_topology_and_possibly_sent_still_stop_superseded_window() {
    // 1. Focus change during superseded window retires the old attempt.
    let (result, rows, _, refreshes) = scripted(
        capture(1, false, &[450., 450.]),
        config(),
        &[],
        0,
        |peer, mut calls, stop, _| async move {
            let first = call(&mut calls).await;
            peer.focus(Some(1));
            first
                .reply
                .send(Transmission::Superseded("focus changed before send".into()))
                .unwrap();
            let second = call(&mut calls).await;
            let Request::Edge(edge) = &second.request else {
                panic!("expected stock edge");
            };
            assert!(
                edge.travel < 0.0,
                "new focus must drive opposite direction, not continue old attempt"
            );
            handled(&peer, second, true);
            handled(&peer, call(&mut calls).await, true);
            quiet(&mut calls, 30).await;
            stop.send(()).unwrap();
            while let Some(call) = calls.recv().await {
                handled(&peer, call, true);
            }
        },
    )
    .await;
    result.unwrap();
    assert_eq!(refreshes, 0);
    assert_eq!(
        completed(&rows)[0]["result"]["end"]["Retired"],
        "FocusChanged"
    );
    let (intents, receipts) = intent_and_receipt_keys(&rows);
    assert_eq!(receipts, intents);

    // 2. Topology change during superseded window retires the old attempt.
    let (result, rows, _, refreshes) = scripted(
        capture(1, false, &[400., 300., 200.]),
        config(),
        &[],
        0,
        |peer, mut calls, stop, _| async move {
            let first = call(&mut calls).await;
            peer.edit(Continuity::Continuous, |c| {
                let group = c.groups.values_mut().next().unwrap();
                group.members.reverse();
                let mut start = 50.;
                for id in &group.members {
                    let w = c.windows.get_mut(id).unwrap();
                    w.geometry.target_position.as_mut().unwrap().y = start;
                    start += w.geometry.content_size.unwrap().height + 20.;
                }
            });
            first
                .reply
                .send(Transmission::Superseded(
                    "topology changed before send".into(),
                ))
                .unwrap();
            let second = call(&mut calls).await;
            let Request::Edge(edge) = &second.request else {
                panic!("expected stock edge");
            };
            assert_eq!(edge.request.following.native, NativeId::Text("w0".into()));
            handled(&peer, second, true);
            stop.send(()).unwrap();
            while let Some(call) = calls.recv().await {
                handled(&peer, call, true);
            }
        },
    )
    .await;
    result.unwrap();
    assert_eq!(refreshes, 0);
    assert_eq!(
        completed(&rows)[0]["result"]["end"]["Retired"],
        "TopologyChanged"
    );
    let (intents, receipts) = intent_and_receipt_keys(&rows);
    assert_eq!(receipts, intents);

    // 3. PossiblySent in the same window limits without replaying.
    let (result, rows, _, _) = scripted(
        capture(1, false, &[450., 450.]),
        config(),
        &[],
        0,
        |peer, mut calls, stop, _| async move {
            let first = call(&mut calls).await;
            peer.edit(Continuity::Continuous, |_| {});
            first
                .reply
                .send(Transmission::PossiblySent("reply lost after write".into()))
                .unwrap();
            quiet(&mut calls, 60).await;
            stop.send(()).unwrap();
        },
    )
    .await;
    result.unwrap();
    let attempts = completed(&rows);
    assert_eq!(attempts.len(), 1);
    assert!(attempts[0]["result"]["end"]["Limited"]["PossiblySent"].is_object());
    assert_eq!(attempts[0]["commands"].as_array().unwrap().len(), 1);
    let (intents, receipts) = intent_and_receipt_keys(&rows);
    assert_eq!(receipts, intents);
}

#[tokio::test]
async fn follow_focus_float_guard_holds_sizing_and_shutdown_while_draining_receipts_and_accepting_guidance()
 {
    let make_scene = || {
        let mut c = capture(1, false, &[450., 450.]);
        let a = c.groups.keys().next().unwrap().clone();
        let mut float = c.windows[&c.groups[&a].members[0]].clone();
        float.key.native = NativeId::Text("float".into());
        float.placement = Placement::Floating;
        float.active = false;
        float.group = None;
        c.windows.insert(float.key.clone(), float.clone());
        (c, a, float.key)
    };

    // Part 1: FollowFocus + ignore_floating = true (with ignore_workspace_switch = false
    // to isolate float-guard shutdown semantics).
    let (c, a, float_key) = make_scene();
    let guarded = LongcatConfig {
        focus_sizing: crate::config::FocusSizing::FollowFocus,
        ignore_workspace_switch: false,
        resize_debounce_ms: 10,
        ..LongcatConfig::default()
    };
    assert!(guarded.ignore_floating);
    assert!(!guarded.ignore_workspace_switch);

    let (result, rows, _, _) = scripted(
        c,
        guarded,
        &[],
        0,
        move |peer, mut calls, stop, _| async move {
            let sizes = || {
                let c = peer.current.lock().unwrap();
                c.groups[&a]
                    .members
                    .iter()
                    .map(|id| c.windows[id].geometry.content_size.unwrap().height)
                    .collect::<Vec<_>>()
            };

            // Background unfocused float does not block tiled emphasis on startup;
            // mid-attempt float focus revokes the unsent tail while draining the in-flight receipt.
            let first = call(&mut calls).await;
            let Request::Edge(edge) = &first.request else {
                panic!("expected stock edge");
            };
            assert_eq!(edge.travel, 16.);
            peer.edit(Continuity::Continuous, |c| {
                c.active_window = Some(float_key.clone());
            });
            quiet(&mut calls, 25).await;
            handled(&peer, first, true);
            quiet(&mut calls, 40).await;
            assert_eq!(sizes(), [466., 434.]);

            // Manual resize during float hold still teaches preferences quietly.
            peer.vector(&[360., 540.]);
            quiet(&mut calls, 40).await;
            assert_eq!(sizes(), [360., 540.]);

            // Returning to tiled focus resumes cleanly: w0 honors the learned 40% share ([360, 540]),
            // and moving to w1 drives w1 to 70% ([270, 630]).
            peer.focus(Some(0));
            quiet(&mut calls, 30).await;
            assert_eq!(sizes(), [360., 540.]);

            peer.focus(Some(1));
            handled(&peer, call(&mut calls).await, true);
            handled(&peer, call(&mut calls).await, true);
            quiet(&mut calls, 30).await;
            assert_eq!(sizes(), [270., 630.]);

            // Same-ID tile -> float holds without emitting any restore or resize command.
            peer.edit(Continuity::Continuous, |c| {
                let w1_key = c.groups[&a].members[1].clone();
                c.windows.get_mut(&w1_key).unwrap().placement = Placement::Floating;
            });
            quiet(&mut calls, 35).await;
            assert_eq!(sizes(), [270., 630.]);
            peer.edit(Continuity::Continuous, |c| {
                let w1_key = c.groups[&a].members[1].clone();
                c.windows.get_mut(&w1_key).unwrap().placement = Placement::Tiled;
            });
            quiet(&mut calls, 35).await;
            assert_eq!(sizes(), [270., 630.]);

            // Held shutdown with floating window focused sends zero restores.
            peer.edit(Continuity::Continuous, |c| {
                c.active_window = Some(float_key);
            });
            quiet(&mut calls, 25).await;
            stop.send(()).unwrap();
            assert!(
                calls.recv().await.is_none(),
                "held shutdown with float focused must send zero restores"
            );
        },
    )
    .await;
    result.unwrap();
    assert!(
        rows.iter()
            .any(|r| r["type"] == "longcat-feedback" && r["hold_reason"] == "floating-focused"),
        "expected floating-focused hold_reason in diagnostics"
    );
    assert!(
        completed(&rows)
            .iter()
            .any(|a| a["result"]["end"]["Retired"] == "SizingPermissionChanged"),
        "expected mid-attempt float to retire attempt via SizingPermissionChanged"
    );
    assert!(
        rows.last().unwrap()["counters"]["guidance"]
            .as_u64()
            .unwrap()
            >= 1,
        "expected manual resize during float hold to teach guidance"
    );

    // Part 2: Opt-out (`ignore_floating = false, ignore_workspace_switch = false`) still restores neutral on float focus.
    let (c, a, float_key) = make_scene();
    let unguarded = LongcatConfig {
        focus_sizing: crate::config::FocusSizing::FollowFocus,
        ignore_floating: false,
        ignore_workspace_switch: false,
        resize_debounce_ms: 10,
        ..LongcatConfig::default()
    };
    let (result, _, _, _) = scripted(
        c,
        unguarded,
        &[],
        0,
        move |peer, mut calls, stop, _| async move {
            let sizes = || {
                let c = peer.current.lock().unwrap();
                c.groups[&a]
                    .members
                    .iter()
                    .map(|id| c.windows[id].geometry.content_size.unwrap().height)
                    .collect::<Vec<_>>()
            };
            handled(&peer, call(&mut calls).await, true);
            handled(&peer, call(&mut calls).await, true);
            quiet(&mut calls, 30).await;
            assert_eq!(sizes(), [630., 270.]);

            peer.edit(Continuity::Continuous, |c| {
                c.active_window = Some(float_key);
            });
            handled(&peer, call(&mut calls).await, true);
            quiet(&mut calls, 30).await;
            assert_eq!(sizes(), [450., 450.]);

            stop.send(()).unwrap();
            assert!(calls.recv().await.is_none());
        },
    )
    .await;
    result.unwrap();
}

#[tokio::test]
async fn follow_focus_ignore_workspace_switch_preserves_other_workspaces_while_sizing_active_workspace()
 {
    let mut c = capture(1, false, &[450., 450.]);
    let a = c.groups.keys().next().unwrap().clone();
    let mut lateral = a.clone();
    lateral.position = NativeId::Number(1);
    let mut b = a.clone();
    b.workspace.native = NativeId::Text("ws-b".into());
    let mut empty_ws = a.workspace.clone();
    empty_ws.native = NativeId::Text("ws-empty".into());

    for ws_key in [&b.workspace, &empty_ws] {
        let mut ws = c.workspaces[&a.workspace].clone();
        ws.key = ws_key.clone();
        ws.active = false;
        ws.focused = false;
        c.workspaces.insert(ws.key.clone(), ws);
    }

    for (key, heights, x, prefix) in [
        (&lateral, [450., 450.], 880., "l"),
        (&b, [525., 375.], 20., "b"),
    ] {
        let mut group = c.groups[&a].clone();
        group.key = key.clone();
        let mut y = 50.;
        for (i, id) in group.members.iter_mut().enumerate() {
            let mut w = c.windows[id].clone();
            w.key.native = NativeId::Text(format!("{prefix}{i}"));
            w.workspace = Some(key.workspace.clone());
            w.group = Some(key.clone());
            w.active = false;
            w.geometry.target_position = Some(Point { x, y });
            w.geometry.content_size.as_mut().unwrap().height = heights[i];
            y += heights[i] + if i % 2 == 0 { 20. } else { 35. };
            id.clone_from(&w.key);
            c.windows.insert(w.key.clone(), w);
        }
        c.groups.insert(key.clone(), group);
    }

    let ws_guarded = LongcatConfig {
        focus_sizing: crate::config::FocusSizing::FollowFocus,
        resize_debounce_ms: 10,
        ..LongcatConfig::default()
    };
    assert!(ws_guarded.ignore_floating);
    assert!(ws_guarded.ignore_workspace_switch);

    let a_key = a.clone();
    let l_key = lateral.clone();
    let b_key = b.clone();
    let empty_key = empty_ws.clone();
    let (result, rows, _, _) = scripted(
        c,
        ws_guarded,
        &[],
        0,
        move |peer, mut calls, stop, _| async move {
            let focus = |key: &GroupKey, row: usize| {
                peer.edit(Continuity::Continuous, |c| {
                    c.active_window = Some(c.groups[key].members[row].clone());
                });
            };
            let set_ws = |ws_key: &WorkspaceKey| {
                peer.edit(Continuity::Continuous, |c| {
                    for ws in c.workspaces.values_mut() {
                        ws.focused = ws.key == *ws_key;
                        ws.active = ws.focused;
                    }
                });
            };
            let sizes = |key: &GroupKey| {
                let c = peer.current.lock().unwrap();
                c.groups[key]
                    .members
                    .iter()
                    .map(|id| c.windows[id].geometry.content_size.unwrap().height)
                    .collect::<Vec<_>>()
            };

            // Startup on ws-a(A0) emphasizes A only; L and ws-b stay untouched.
            handled(&peer, call(&mut calls).await, true);
            handled(&peer, call(&mut calls).await, true);
            quiet(&mut calls, 30).await;
            assert_eq!(sizes(&a_key), [630., 270.]);
            assert_eq!(sizes(&l_key), [450., 450.]);
            assert_eq!(sizes(&b_key), [525., 375.]);

            // Lateral move A0 -> L0 on ws-a neutralizes A and emphasizes L while leaving ws-b untouched.
            focus(&l_key, 0);
            let restore_a = call(&mut calls).await;
            assert!(matches!(&restore_a.request, Request::Edge(e) if e.request.group == a_key));
            handled(&peer, restore_a, true);
            let probe_l = call(&mut calls).await;
            assert!(matches!(&probe_l.request, Request::Edge(e) if e.request.group == l_key));
            handled(&peer, probe_l, true);
            let finish_l = call(&mut calls).await;
            assert!(matches!(&finish_l.request, Request::Edge(e) if e.request.group == l_key));
            handled(&peer, finish_l, true);
            quiet(&mut calls, 30).await;
            assert_eq!(sizes(&a_key), [450., 450.]);
            assert_eq!(sizes(&l_key), [630., 270.]);
            assert_eq!(sizes(&b_key), [525., 375.]);

            // Switch ws-a -> ws-b (Order 1: workspaces-first mismatch then settled): emits ZERO commands!
            set_ws(&b_key.workspace);
            quiet(&mut calls, 25).await;
            focus(&b_key, 0);
            quiet(&mut calls, 30).await;
            assert_eq!(sizes(&l_key), [630., 270.]);
            assert_eq!(sizes(&b_key), [525., 375.]);

            // Move within ws-b (B0 -> B1): sizes ws-b only while ws-a stays untouched!
            focus(&b_key, 1);
            let probe_b = call(&mut calls).await;
            assert!(matches!(&probe_b.request, Request::Edge(e) if e.request.group == b_key));
            handled(&peer, probe_b, true);
            let finish_b = call(&mut calls).await;
            assert!(matches!(&finish_b.request, Request::Edge(e) if e.request.group == b_key));
            handled(&peer, finish_b, true);
            quiet(&mut calls, 30).await;
            assert_eq!(sizes(&a_key), [450., 450.]);
            assert_eq!(sizes(&l_key), [630., 270.]);
            assert_eq!(sizes(&b_key), [270., 630.]);

            // Switch ws-b -> ws-a (Order 2: windows-first mismatch then settled): emits ZERO commands!
            focus(&l_key, 0);
            quiet(&mut calls, 25).await;
            set_ws(&a_key.workspace);
            quiet(&mut calls, 30).await;

            // Empty workspace round-trip ws-a(L0) -> ws-empty(None) -> ws-a(L0): emits ZERO commands!
            peer.edit(Continuity::Continuous, |c| {
                for ws in c.workspaces.values_mut() {
                    ws.focused = ws.key == empty_key;
                    ws.active = ws.focused;
                }
                c.active_window = None;
            });
            quiet(&mut calls, 25).await;
            peer.edit(Continuity::Continuous, |c| {
                for ws in c.workspaces.values_mut() {
                    ws.focused = ws.key == a_key.workspace;
                    ws.active = ws.focused;
                }
                c.active_window = Some(c.groups[&l_key].members[0].clone());
            });
            quiet(&mut calls, 30).await;

            // Final sizes remain intact and shutdown holds (zero restores).
            assert_eq!(sizes(&a_key), [450., 450.]);
            assert_eq!(sizes(&l_key), [630., 270.]);
            assert_eq!(sizes(&b_key), [270., 630.]);
            stop.send(()).unwrap();
            assert!(
                calls.recv().await.is_none(),
                "ignore_workspace_switch shutdown must hold with zero restores"
            );
        },
    )
    .await;
    result.unwrap();
    for expected in [
        "workspace-family-mismatch",
        "workspace-switch",
        "no-active-window",
    ] {
        assert!(
            rows.iter()
                .any(|r| r["type"] == "longcat-feedback" && r["hold_reason"] == expected),
            "expected hold_reason={expected:?} in diagnostics"
        );
    }
}
