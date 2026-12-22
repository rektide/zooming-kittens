---
[package]
name = "winstate-resident-probe"
edition = "2024"
publish = false

[dependencies]
serde = { version = "1", features = ["derive"] }
serde_json = "1"
postcard = { version = "1", default-features = false, features = ["alloc"] }
umbriel-protocol = { path = "../../../umbriel-rs/crates/umbriel-protocol" }
winstate-model = { path = "../../../winstate/model" }
winstate-reactive = { path = "../../../winstate/reactive" }
winstate-umbriel = { path = "../../../winstate/backend/umbriel", features = ["model"] }
---
//! Serial work per Windows frame, *not* multi-process latency. Readers all want
//! the same active ID, app ID and PID. One already encoded census, warm Unix
//! socket pairs, known frame lengths, no competing tasks or process switches.
//! cargo -Zscript run --offline --release --manifest-path design/oracle/resident-probe0.gpt63a.rs
use serde::{Deserialize, Serialize};
use std::{
    hint::black_box,
    io::{Read, Write},
    os::unix::net::UnixStream,
    time::{Duration, Instant},
};
use winstate_model::{CommitPayload, Epoch, InstanceIdentity, SeatId, SourceId};
use winstate_reactive::{FollowReader, HeadPoll, LayoutWrites, ReactiveCollector};
use winstate_umbriel::model::UmbrielDecoder;

const SOURCE: SourceId = SourceId(1);
const N: usize = 240;

// Match the 20-per-workspace fixture in Winstate's bevy-m3-probe1.g4n.rs,
// alternating the focused window rather than churning a title.
fn frame(count: usize, active: usize) -> Vec<u8> {
    let rows = (0..count)
        .map(|i| {
            serde_json::json!({
                "id":format!("w{i}"), "app_id":"app", "pid":i+10, "active":i==active,
                "workspace":format!("s{}",i/20), "title":format!("title-{i}-0"),
                "column":(i%20)/2,"row":i%2,"x":100*((i%20)/2),"y":100*(i%2),"w":100,"h":100,
                "floating":false,"fullscreen":false,"minimized":false,"maximized":false,
                "pinned":false,"tabbed":false,"tab_hidden":false,"parent":"","scratchpad":""
            })
        })
        .collect::<Vec<_>>();
    serde_json::to_vec(&rows).unwrap()
}

#[derive(Deserialize, Serialize)]
struct Row<'a> {
    id: &'a str,
    app_id: &'a str,
    pid: i32,
    active: bool,
}

// Same fields as the synthetic Windows fixture: isolate translation without
// projecting anything away. No claim of full real Umbriel schema coverage.
#[derive(Deserialize, Serialize)]
struct FullRow<'a> {
    id: &'a str,
    app_id: &'a str,
    pid: i32,
    active: bool,
    workspace: &'a str,
    title: &'a str,
    column: i32,
    row: i32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    floating: bool,
    fullscreen: bool,
    minimized: bool,
    maximized: bool,
    pinned: bool,
    tabbed: bool,
    tab_hidden: bool,
    parent: &'a str,
    scratchpad: &'a str,
}

#[derive(Debug, PartialEq, Deserialize, Serialize)]
struct Focus<'a> {
    seq: u64,
    id: &'a str,
    app_id: &'a str,
    pid: i32,
}

fn focus<'a>(seq: u64, rows: &[Row<'a>]) -> Focus<'a> {
    let r = rows.iter().find(|r| r.active).unwrap();
    Focus {
        seq,
        id: r.id,
        app_id: r.app_id,
        pid: r.pid,
    }
}

struct Pipe(UnixStream, UnixStream, Vec<u8>);

impl Pipe {
    fn new() -> Self {
        let (tx, rx) = UnixStream::pair().unwrap();
        tx.set_write_timeout(Some(Duration::from_secs(1))).unwrap();
        Self(tx, rx, Vec::new())
    }

    fn transfer(&mut self, data: &[u8]) -> &[u8] {
        self.0.write_all(data).unwrap();
        self.2.resize(data.len(), 0);
        self.1.read_exact(&mut self.2).unwrap();
        &self.2
    }
}

struct Session(ReactiveCollector, UmbrielDecoder, FollowReader, SeatId);

impl Session {
    fn new(count: usize) -> Self {
        let c = ReactiveCollector::new(Default::default());
        c.publish_core_payload(
            SOURCE,
            Default::default(),
            CommitPayload::RegisterSource {
                identity: InstanceIdentity::new("umbriel"),
                continuous: true,
            },
        )
        .unwrap();
        let mut d = UmbrielDecoder::new();
        let ws = (0..count / 20)
            .map(|i| {
                serde_json::json!({
                    "id":format!("s{i}"), "layout":"scrolling", "name":"", "named":false,
                    "index":i+1, "output":"o"
                })
            })
            .collect::<Vec<_>>();
        let input = d
            .decode_workspaces(c.next_seq(), SOURCE, Epoch::INITIAL, Default::default(), &serde_json::to_vec(&ws).unwrap())
            .unwrap();
        c.publish(input.map_layout(|l| LayoutWrites {
            scrolling: l.scrolling,
            umbriel: l.umbriel,
        }))
        .unwrap();
        let mut f = c.follow();
        f.try_recv().unwrap().unwrap();
        Self(c, d, f, SeatId::from("default"))
    }

    fn install<T>(&mut self, data: &[u8], answer: impl FnOnce(Focus<'_>) -> T) -> T {
        let Self(c, d, f, seat) = self;
        let input = d.decode_windows(c.next_seq(), SOURCE, Epoch::INITIAL, Default::default(), data).unwrap();
        c.publish(input.map_layout(|l| LayoutWrites {
            scrolling: l.scrolling,
            umbriel: l.umbriel,
        }))
        .unwrap();
        let HeadPoll::Next(receipt) = f.poll_head() else { panic!("missing receipt") };
        let view = receipt.after.view(SOURCE);
        let id = view.seat(seat).unwrap().focused_window.value().unwrap().as_ref().unwrap();
        let row = view.window(id).unwrap().labels.value().unwrap();
        answer(Focus {
            seq: receipt.seq.0,
            id: id.as_str(),
            app_id: row.app_id.as_deref().unwrap(),
            pid: row.pid.unwrap(),
        })
    }
}

#[derive(Debug, Clone, Copy)]
enum Route {
    Direct,
    Relay,
    BinaryCensus,
    LeanJsonFocus,
    M3JsonFocus,
    M3BinaryFocus,
}

fn main() {
    use Route::*;
    for count in [20, 200] {
        let frames = [frame(count, 0), frame(count, 1)];
        for n in [1, 4, 8] {
            let mut upstream = Pipe::new();
            let mut readers: Vec<_> = (0..n).map(|_| Pipe::new()).collect();
            let mut json_session = Session::new(count);
            let mut binary_session = Session::new(count);
            let routes = [Direct, Relay, BinaryCensus, LeanJsonFocus, M3JsonFocus, M3BinaryFocus];
            let mut samples = routes.map(|_| Vec::with_capacity(N));
            let mut sizes = [0; 6];
            for i in 0..N + 40 {
                let data = &frames[i % 2];
                let seq = i as u64 + 3; // register, workspace baseline, first Windows
                let expected = Focus {
                    seq,
                    id: if i % 2 == 0 { "w0" } else { "w1" },
                    app_id: "app",
                    pid: 10 + (i % 2) as i32,
                };
                for j in 0..routes.len() {
                    let idx = (j + i) % routes.len();
                    let route = routes[idx];
                    let start = Instant::now();
                    let input = if matches!(route, Direct) { data.as_slice() } else { upstream.transfer(data) };
                    let encoded;
                    let wire = match route {
                        Direct | Relay => input,
                        BinaryCensus => {
                            let rows: Vec<FullRow> = umbriel_protocol::codec::decode(input).unwrap();
                            encoded = postcard::to_allocvec(&rows).unwrap();
                            &encoded
                        }
                        LeanJsonFocus => {
                            let rows: Vec<Row> = umbriel_protocol::codec::decode(input).unwrap();
                            encoded = serde_json::to_vec(&focus(seq, &rows)).unwrap();
                            &encoded
                        }
                        M3JsonFocus => {
                            encoded = json_session.install(input, |ans| serde_json::to_vec(&ans).unwrap());
                            &encoded
                        }
                        M3BinaryFocus => {
                            encoded = binary_session.install(input, |ans| postcard::to_allocvec(&ans).unwrap());
                            &encoded
                        }
                    };
                    for reader in &mut readers {
                        let bytes = reader.transfer(wire);
                        let got = match route {
                            Direct | Relay => focus(seq, &umbriel_protocol::codec::decode::<Vec<Row>>(bytes).unwrap()),
                            BinaryCensus => {
                                let rows = postcard::from_bytes::<Vec<FullRow>>(bytes).unwrap();
                                let r = rows.iter().find(|r| r.active).unwrap();
                                Focus {
                                    seq,
                                    id: r.id,
                                    app_id: r.app_id,
                                    pid: r.pid,
                                }
                            }
                            LeanJsonFocus | M3JsonFocus => serde_json::from_slice(bytes).unwrap(),
                            M3BinaryFocus => postcard::from_bytes(bytes).unwrap(),
                        };
                        assert_eq!(black_box(got), expected);
                    }
                    if i >= 40 {
                        samples[idx].push(start.elapsed().as_nanos());
                        sizes[idx] = wire.len();
                    }
                }
            }
            for (i, route) in routes.iter().enumerate() {
                samples[i].sort_unstable();
                let us = |k: usize| samples[i][k] as f64 / 1000.0;
                println!(
                    "{count:3} {n} {route:<16?} {:5} B/client {:7.1} us p50 {:7.1} us p95",
                    sizes[i],
                    us(N / 2),
                    us(95 * N / 100)
                );
            }
        }
    }
}
