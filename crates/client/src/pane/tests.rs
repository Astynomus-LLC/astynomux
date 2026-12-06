use super::*;
use crate::test_socket::{accept, bounded, endpoint};
use astynomux_core::{
    protocol::write_reply,
    transport::{Listener, Stream},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    task::JoinHandle,
};

const SESSION: u64 = 11;
const PANE: u64 = 23;

fn watching(client: DaemonClient) -> (watch::Receiver<PaneView>, JoinHandle<Result<()>>) {
    let (tx, rx) = watch::channel(PaneView::Connecting);
    (
        rx,
        tokio::spawn(async move { client.watch_pane(SESSION, PANE, &tx).await }),
    )
}

#[tokio::test(start_paused = true)]
async fn resumable_flapping_peer_exhausts_with_the_last_full_scrollback() {
    use crate::RecoveryStatus;
    let (client, mut peer) = crate::test_socket::resumable();
    let (mut rx, worker) = watching(client);
    for generation in 1..=5u64 {
        let (request, mut channel) = peer.next().await;
        assert!(matches!(
            request,
            Request::Attach {
                session: SESSION,
                pane: Some(PANE),
                graphics: true
            }
        ));
        let marker = format!("cut-{generation}");
        // Each new cut rewinds the history range. Never append old history.
        write_reply(
            &mut channel,
            &Reply::Frame {
                frame: frame(generation, 10, 10, &[&marker]),
            },
        )
        .await
        .unwrap();
        at(&mut rx, generation).await;
        assert_history(&rx, generation, 10, &[&marker]);
        channel.write_all(b"{\"version\":").await.unwrap();
        drop(channel);
        let lost = rx
            .wait_for(|v| matches!(v, PaneView::Offline { .. }))
            .await
            .unwrap();
        let PaneView::Offline {
            last: Some(grid),
            status,
            ..
        } = &*lost
        else {
            panic!("lost scrollback after drop: {:?}", &*lost);
        };
        assert_eq!(grid.screen[0].chars, format!("screen-{generation}"));
        assert_eq!(grid.history[0].chars, marker);
        if generation < 5 {
            assert_eq!(*status, RecoveryStatus::Reconnecting(generation as u8));
        } else {
            assert_eq!(*status, RecoveryStatus::Exhausted);
        }
    }
    worker.await.unwrap().unwrap_err();
}

#[tokio::test(start_paused = true)]
async fn stable_attachment_renews_budget_and_failed_opens_keep_its_history() {
    use crate::RecoveryStatus;
    let (client, mut peer) = crate::test_socket::resumable();
    let (mut rx, worker) = watching(client);
    for revision in 1..=2 {
        let (_, mut channel) = peer.next().await;
        write_reply(
            &mut channel,
            &Reply::Frame {
                frame: frame(revision, 0, 0, &["saved"]),
            },
        )
        .await
        .unwrap();
        at(&mut rx, revision).await;
        if revision == 2 {
            time::advance(std::time::Duration::from_secs(30)).await;
        }
        drop(channel);
        let lost = rx
            .wait_for(|v| matches!(v, PaneView::Offline { .. }))
            .await
            .unwrap();
        assert!(matches!(
            &*lost,
            PaneView::Offline {
                status: RecoveryStatus::Reconnecting(1),
                ..
            }
        ));
    }
    for _ in 0..4 {
        let (request, channel) = peer.next().await;
        assert!(matches!(
            request,
            Request::Attach {
                session: SESSION,
                pane: Some(PANE),
                ..
            }
        ));
        drop(channel); // No snapshot from any attempted attachment.
    }
    worker.await.unwrap().unwrap_err();
    let view = rx.borrow();
    assert!(matches!(
        &*view,
        PaneView::Offline {
            status: RecoveryStatus::Exhausted,
            ..
        }
    ));
    let grid = view.snapshot().unwrap();
    assert_eq!((grid.generation, grid.revision), (2, 2));
    assert_eq!(grid.history[0].chars, "saved");
}

async fn attachment(listener: &Listener) -> Stream {
    let (request, stream) = accept(listener).await;
    assert!(matches!(
        request,
        Request::Attach {
            session: SESSION,
            pane: Some(PANE),
            graphics: true,
        }
    ));
    stream
}

fn row(s: &str) -> Row {
    Row {
        chars: s.into(),
        ..Row::default()
    }
}

fn frame(revision: u64, start: u64, from: u64, suffix: &[&str]) -> Frame {
    Frame {
        session: SESSION,
        pane: PANE,
        revision,
        cols: 16,
        rows: 1,
        cursor: (2, 0),
        cursor_visible: true,
        bracketed_paste: false,
        application_cursor: false,
        keyboard_flags: 0,
        placements: Vec::new(),
        images: Vec::new(),
        history_start: start,
        history_from: from,
        history: suffix.iter().map(|s| row(s)).collect(),
        screen: vec![row(&format!("screen-{revision}"))],
    }
}

async fn send(stream: &mut Stream, frame: Frame) {
    write_reply(stream, &Reply::Frame { frame }).await.unwrap();
}

async fn at(rx: &mut watch::Receiver<PaneView>, revision: u64) {
    rx.wait_for(|v| matches!(v, PaneView::Ready(g) if g.revision == revision))
        .await
        .unwrap();
}

fn assert_history(rx: &watch::Receiver<PaneView>, generation: u64, start: u64, expected: &[&str]) {
    let view = rx.borrow();
    let PaneView::Ready(grid) = &*view else {
        panic!("expected ready, got {:?}", &*view)
    };
    assert_eq!(grid.generation, generation);
    assert_eq!(
        (grid.history_start, grid.history_end()),
        (start, start + expected.len() as u64)
    );
    assert!(
        grid.history
            .iter()
            .map(|r| &*r.chars)
            .eq(expected.iter().copied())
    );
}

#[tokio::test]
async fn slow_paints_see_every_splice_including_overlap_eviction_and_reflow() {
    bounded(async {
        let (_dir, listener, client) = endpoint();
        let (mut slow, worker) = watching(client);
        let mut barrier = slow.clone();
        let mut peer = attachment(&listener).await;
        // The viewer doesn't look at the watch at all during this burst. Row
        // 93 is replaced (not appended); the next splice needs that new row.
        send(&mut peer, frame(2, 90, 90, &["a", "b", "c", "old tail"])).await;
        send(&mut peer, frame(19, 91, 93, &["replacement", "bridge"])).await;
        let mut live = frame(25, 92, 95, &["tail"]);
        live.cursor = (11, 0);
        live.cursor_visible = false;
        live.bracketed_paste = true;
        send(&mut peer, live).await;
        at(&mut barrier, 25).await;
        slow.changed().await.unwrap();
        assert_history(&slow, 1, 92, &["c", "replacement", "bridge", "tail"]);
        {
            let view = slow.borrow();
            let PaneView::Ready(g) = &*view else {
                unreachable!()
            };
            assert_eq!(g.screen, [row("screen-25")]);
            assert_eq!(g.cursor, (11, 0));
            assert!(!g.cursor_visible && g.bracketed_paste);
        }
        // The ring rolled past our end. Reflow then reissues physical rows
        // with new IDs and width; clearing the ring discards all cached rows.
        send(&mut peer, frame(26, 103, 103, &["ring"])).await;
        at(&mut slow, 26).await;
        assert_history(&slow, 1, 103, &["ring"]);
        let mut reflow = frame(30, 104, 104, &["rewrap", "ped"]);
        reflow.cols = 10;
        send(&mut peer, reflow).await;
        at(&mut slow, 30).await;
        assert_history(&slow, 1, 104, &["rewrap", "ped"]);
        send(&mut peer, frame(31, 106, 106, &[])).await;
        at(&mut slow, 31).await;
        assert_history(&slow, 1, 106, &[]);
        write_reply(&mut peer, &Reply::Ended).await.unwrap();
        worker.await.unwrap().unwrap();
        assert!(matches!(*slow.borrow(), PaneView::Ended));
        assert_eq!(peer.read(&mut [0; 1]).await.unwrap(), 0);
    })
    .await;
}

#[tokio::test]
async fn disconnect_and_gap_require_new_full_cuts_and_cancellation_releases_the_socket() {
    bounded(async {
        let (_dir, listener, client) = endpoint();
        let (mut rx, worker) = watching(client);
        let mut peer = attachment(&listener).await;
        send(&mut peer, frame(40, 70, 70, &["previous"])).await;
        at(&mut rx, 40).await;
        peer.write_all(b"{\"version\":").await.unwrap();
        drop(peer);
        rx.wait_for(|v| matches!(v, PaneView::Unavailable(_)))
            .await
            .unwrap();

        // Would splice cleanly onto the old grid: not a full first record.
        let mut peer = attachment(&listener).await;
        send(&mut peer, frame(41, 70, 71, &["cross-stream"])).await;
        assert_eq!(peer.read(&mut [0; 1]).await.unwrap(), 0);
        rx.wait_for(
            |v| matches!(v, PaneView::Unavailable(reason) if reason.contains("first frame")),
        )
        .await
        .unwrap();

        let mut peer = attachment(&listener).await;
        send(&mut peer, frame(1, 2, 2, &["restarted"])).await;
        at(&mut rx, 1).await;
        assert_history(&rx, 2, 2, &["restarted"]);
        send(&mut peer, frame(2, 2, 4, &[])).await;
        rx.wait_for(|v| matches!(v, PaneView::Unavailable(reason) if reason.contains("gap")))
            .await
            .unwrap();

        let mut peer = attachment(&listener).await;
        send(&mut peer, frame(1, 900, 900, &["fresh"])).await;
        at(&mut rx, 1).await;
        assert_history(&rx, 3, 900, &["fresh"]);
        drop(rx);
        worker.await.unwrap().unwrap();
        assert_eq!(peer.read(&mut [0; 1]).await.unwrap(), 0);
    })
    .await;
}

#[tokio::test]
async fn even_a_valid_first_frame_cannot_mask_a_permanently_malformed_stream() {
    bounded(async {
        let (_dir, listener, client) = endpoint();
        let (mut rx, worker) = watching(client);
        for attempt in 1..=crate::connection::MAX_INVALID_STREAMS {
            let mut peer = attachment(&listener).await;
            send(&mut peer, frame(1, 0, 0, &[])).await;
            at(&mut rx, 1).await;
            let mut bad = frame(2, 0, 0, &[]);
            match attempt {
                1 => {
                    bad.pane += 1;
                    send(&mut peer, bad).await;
                }
                2 => peer.write_all(b"{not a record}\n").await.unwrap(),
                _ => {
                    bad.history_start = u64::MAX;
                    bad.history_from = u64::MAX;
                    bad.history.push(row("overflow"));
                    send(&mut peer, bad).await;
                }
            }
            rx.wait_for(|v| matches!(v, PaneView::Unavailable(_)))
                .await
                .unwrap();
        }
        let error = worker.await.unwrap().unwrap_err();
        assert!(format!("{error:#}").contains("history IDs overflow"));
    })
    .await;
}

#[tokio::test]
async fn a_lost_mutation_reply_is_an_error_not_a_replay() {
    bounded(async {
        let (_dir, listener, client) = endpoint();
        let peer = async {
            let (request, _stream) = accept(&listener).await;
            assert!(matches!(request, Request::Input { session: SESSION, pane: Some(PANE), input: crate::Input::Bytes { bytes } } if bytes == [0, 255]));
            // EOF instead of the acknowledgement, after the peer got the bytes.
        };
        let input = crate::Input::Bytes { bytes: vec![0, 255] };
        let (reply, ()) = tokio::join!(client.input(SESSION, PANE, input), peer);
        assert!(format!("{:#}", reply.unwrap_err()).contains("daemon closed"));
    }).await;
}

#[test]
fn placements_require_stream_local_pixels_and_publish_as_one_cut() {
    use crate::{GraphicImage, Placement};
    use std::sync::Arc;

    let (tx, rx) = watch::channel(PaneView::Connecting);
    let raster = |rgba| {
        Arc::new(GraphicImage {
            id: 1,
            width: 1,
            height: 1,
            rgba,
        })
    };
    let red = raster(vec![255, 0, 0, 255]);
    let p = Placement {
        image: 1,
        col: 0,
        row: 0,
        cols: 1,
        rows: 1,
        source: [0, 0, 1, 1],
        destination: [0, 0, 1, 1],
        z: 0,
    };
    let cut = |n, col| {
        let mut f = frame(n, 4, 4, &[]);
        f.placements.push(Placement { col, ..p });
        f
    };
    let mut first = cut(1, 2);
    first.images.push(red.clone());
    publish(&tx, SESSION, PANE, 1, true, first).unwrap();
    publish(&tx, SESSION, PANE, 1, false, cut(12, 5)).unwrap();
    {
        let PaneView::Ready(g) = &*rx.borrow() else {
            panic!()
        };
        assert!(Arc::ptr_eq(&g.images[&1], &red));
        assert_eq!((g.revision, g.placements[0].col), (12, 5));
    }
    let mut invalid = cut(13, 8);
    invalid.placements[0].source[0] = u32::MAX;
    assert!(publish(&tx, SESSION, PANE, 1, false, invalid).is_err());
    // A new connection may reuse numeric IDs, but never the preceding cache.
    assert!(publish(&tx, SESSION, PANE, 2, true, cut(1, 9)).is_err());
    let mut new = cut(1, 1);
    new.images.push(raster(vec![0, 0, 255, 255]));
    publish(&tx, SESSION, PANE, 2, true, new).unwrap();
    {
        let PaneView::Ready(g) = &*rx.borrow() else {
            panic!()
        };
        assert_eq!((g.generation, g.placements[0].col), (2, 1));
        assert_eq!(g.images[&1].rgba, [0, 0, 255, 255]);
    }
    publish(&tx, SESSION, PANE, 2, false, frame(2, 4, 4, &[])).unwrap();
    let PaneView::Ready(g) = &*rx.borrow() else {
        panic!()
    };
    assert!(g.images.is_empty() && g.placements.is_empty());
}
