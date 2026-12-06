use super::*;
use crate::{
    surface::{Presentation, TreePatch, UiKind, UiNode},
    test_socket::{accept, bounded, endpoint},
};
use astynomux_core::{
    protocol::write_reply,
    transport::{Listener, Stream},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    task::JoinHandle,
};

const SESSION: u64 = 17;
const PANE: u64 = u64::MAX - 1;
const TREE: u64 = 301;

fn watching(client: DaemonClient) -> (watch::Receiver<TreeView>, JoinHandle<Result<()>>) {
    let (tx, rx) = watch::channel(TreeView::Connecting);
    (
        rx,
        tokio::spawn(async move { client.watch_tree(SESSION, PANE, &tx).await }),
    )
}

#[tokio::test(start_paused = true)]
async fn resumable_tree_replaces_nodes_and_stops_on_a_wrongly_addressed_update() {
    use crate::RecoveryStatus;
    let (client, mut peer) = crate::test_socket::resumable();
    let (mut rx, worker) = watching(client);
    for generation in 1..=2 {
        let (request, mut channel) = peer.next().await;
        assert!(matches!(
            request,
            Request::SubscribeTree {
                session: SESSION,
                pane: Some(PANE)
            }
        ));
        let next = if generation == 1 {
            Some(tree(TREE))
        } else {
            None
        };
        write_reply(&mut channel, &snapshot(9, next)).await.unwrap();
        at(&mut rx, generation, 9).await;
        if generation == 1 {
            drop(channel);
            let lost = rx
                .wait_for(|v| matches!(v, TreeView::Offline { .. }))
                .await
                .unwrap();
            assert_eq!(lost.snapshot().unwrap().tree.as_ref().unwrap().id, TREE);
        } else {
            assert!(ready(&rx.borrow()).tree.is_none());
            write_reply(
                &mut channel,
                &Reply::TreeUpdate {
                    session: SESSION,
                    pane: PANE - 1,
                    revision: 10,
                    change: Arc::new(TreeChange::Rows),
                },
            )
            .await
            .unwrap();
        }
    }
    worker.await.unwrap().unwrap_err();
    assert!(matches!(&*rx.borrow(),
        TreeView::Offline { status: RecoveryStatus::Stopped, last: Some(cut), .. }
            if cut.generation == 2 && cut.revision == 9 && cut.tree.is_none()));
}

async fn subscription(listener: &Listener) -> Stream {
    let (request, stream) = accept(listener).await;
    assert!(matches!(
        request,
        Request::SubscribeTree {
            session: SESSION,
            pane: Some(PANE)
        }
    ));
    stream
}

async fn send(stream: &mut Stream, reply: Reply) {
    write_reply(stream, &reply).await.unwrap();
}

fn node(id: u64, kind: UiKind, children: &[u64], text: Option<&str>) -> (u64, Arc<UiNode>) {
    let node = UiNode {
        id,
        kind,
        children: children.into(),
        settled: false,
        content: Presentation {
            text: text.map(str::to_owned),
            ..Default::default()
        },
    };
    (id, Arc::new(node))
}

fn tree(id: u64) -> UiTree {
    UiTree {
        id,
        mode: "screen".into(),
        title: None,
        role: None,
        root: 1,
        focus: Some(2),
        suspended: false,
        nodes: [
            node(1, UiKind::Document, &[2, 3], None),
            node(2, UiKind::Text, &[], Some("unchanged 界")),
            node(3, UiKind::Text, &[], Some("obsolete")),
        ]
        .into(),
    }
}

fn patch(id: u64) -> TreePatch {
    TreePatch {
        id,
        upsert: Default::default(),
        remove: Vec::new(),
        focus: None,
        suspended: false,
        hints: Vec::new(),
    }
}

fn snapshot(revision: u64, tree: Option<UiTree>) -> Reply {
    Reply::TreeSnapshot {
        session: SESSION,
        pane: PANE,
        revision,
        tree,
    }
}

fn update(revision: u64, change: TreeChange) -> Reply {
    Reply::TreeUpdate {
        session: SESSION,
        pane: PANE,
        revision,
        change: Arc::new(change),
    }
}

async fn at(rx: &mut watch::Receiver<TreeView>, generation: u64, revision: u64) {
    rx.wait_for(
        |v| matches!(v, TreeView::Ready(c) if (c.generation, c.revision) == (generation, revision)),
    )
    .await
    .unwrap();
}

async fn unavailable(rx: &mut watch::Receiver<TreeView>) {
    rx.wait_for(|v| matches!(v, TreeView::Unavailable(_)))
        .await
        .unwrap();
}

fn ready(view: &TreeView) -> &TreeCut {
    let TreeView::Ready(cut) = view else {
        panic!("expected a cut, got {view:?}")
    };
    cut
}

#[tokio::test]
async fn sparse_patch_handback_and_reshow_are_complete_even_for_a_skipped_paint() {
    bounded(async {
        let (_dir, listener, client) = endpoint();
        let (mut rx, worker) = watching(client);
        let mut peer = subscription(&listener).await;
        send(&mut peer, snapshot(0, None)).await;
        at(&mut rx, 1, 0).await;
        assert!(ready(&rx.borrow()).tree.is_none());
        assert!(!ready(&rx.borrow()).handed_back());
        let mut slow = rx.clone();

        send(&mut peer, update(1, TreeChange::Show { tree: tree(TREE) })).await;
        at(&mut rx, 1, 1).await;
        let unchanged = ready(&rx.borrow()).tree.as_ref().unwrap().nodes[&2].clone();
        let reveal = ViewportHint::Reveal {
            node: 4,
            position: "center".into(),
        };
        let delta = TreePatch {
            upsert: [
                node(1, UiKind::Document, &[4, 2], None),
                node(4, UiKind::Text, &[], Some("inserted 🎨")),
            ]
            .into(),
            remove: vec![3],
            suspended: true,
            hints: vec![reveal.clone()],
            ..patch(TREE)
        };
        send(&mut peer, update(2, TreeChange::Patch { patch: delta })).await;
        at(&mut rx, 1, 2).await;
        {
            let view = rx.borrow();
            let cut = ready(&view);
            let shown = cut.tree.as_ref().unwrap();
            assert_eq!(shown.nodes[&1].children, [4, 2]);
            assert!(!shown.nodes.contains_key(&3));
            assert_eq!(shown.nodes[&4].content.text.as_deref(), Some("inserted 🎨"));
            assert!(Arc::ptr_eq(&shown.nodes[&2], &unchanged));
            assert_eq!(shown.focus, None);
            assert!(shown.suspended);
            assert_eq!(cut.hints, [reveal]);
        }

        // Whole node replacement drops the old text even if the new node has
        // only a label. Focus, suspension and hints are replaced, not merged.
        let label = UiNode {
            id: 4,
            kind: UiKind::Button,
            children: vec![],
            settled: false,
            content: Presentation {
                label: Some("Next".into()),
                ..Default::default()
            },
        };
        let delta = TreePatch {
            upsert: [(4, Arc::new(label))].into(),
            focus: Some(4),
            ..patch(TREE)
        };
        send(&mut peer, update(3, TreeChange::Patch { patch: delta })).await;
        at(&mut rx, 1, 3).await;
        {
            let view = rx.borrow();
            let cut = ready(&view);
            let shown = cut.tree.as_ref().unwrap();
            assert!(cut.hints.is_empty());
            assert_eq!(shown.focus, Some(4));
            assert!(!shown.suspended);
            assert_eq!(shown.nodes[&4].content.label.as_deref(), Some("Next"));
            assert_eq!(shown.nodes[&4].content.text, None);
        }
        send(&mut peer, update(4, TreeChange::Rows)).await;
        at(&mut rx, 1, 4).await;
        // This receiver never saw Show. It can still distinguish handback
        // from a pane which never had native content.
        assert!(ready(&slow.borrow_and_update()).handed_back());

        send(
            &mut peer,
            update(
                5,
                TreeChange::Show {
                    tree: tree(TREE + 1),
                },
            ),
        )
        .await;
        at(&mut rx, 1, 5).await;
        assert_eq!(ready(&rx.borrow()).tree.as_ref(), Some(&tree(TREE + 1)));
        send(&mut peer, Reply::Ended).await;
        tokio::select! {
            result = worker => result.unwrap().unwrap(),
            _ = listener.accept() => panic!("ended rebound to a new pane generation"),
        }
        assert!(matches!(*rx.borrow(), TreeView::Ended));
        assert_eq!(peer.read(&mut [0]).await.unwrap(), 0);
    })
    .await;
}

#[tokio::test]
async fn gap_wrong_tree_lag_and_partial_eof_require_fresh_addressed_snapshots() {
    bounded(async {
        let (_dir, listener, client) = endpoint();
        let (mut rx, worker) = watching(client);
        let mut peer = subscription(&listener).await;
        send(&mut peer, snapshot(40, Some(tree(TREE)))).await;
        at(&mut rx, 1, 40).await;
        send(&mut peer, update(42, TreeChange::Rows)).await;
        unavailable(&mut rx).await;
        assert_eq!(peer.read(&mut [0]).await.unwrap(), 0);

        let mut peer = subscription(&listener).await;
        send(&mut peer, snapshot(40, None)).await;
        at(&mut rx, 2, 40).await;
        assert!(ready(&rx.borrow()).handed_back());
        send(
            &mut peer,
            update(
                41,
                TreeChange::Show {
                    tree: tree(TREE + 1),
                },
            ),
        )
        .await;
        at(&mut rx, 2, 41).await;
        send(
            &mut peer,
            update(42, TreeChange::Patch { patch: patch(TREE) }),
        )
        .await;
        unavailable(&mut rx).await;
        assert_eq!(peer.read(&mut [0]).await.unwrap(), 0);

        let mut peer = subscription(&listener).await;
        send(&mut peer, snapshot(0, None)).await;
        at(&mut rx, 3, 0).await;
        assert!(!ready(&rx.borrow()).handed_back());
        send(
            &mut peer,
            Reply::Error {
                code: "event_lagged".into(),
                message: "overrun".into(),
            },
        )
        .await;
        unavailable(&mut rx).await;

        let mut peer = subscription(&listener).await;
        send(&mut peer, snapshot(40, Some(tree(TREE)))).await;
        at(&mut rx, 4, 40).await;
        peer.write_all(b"{").await.unwrap();
        drop(peer);
        unavailable(&mut rx).await;
        let mut peer = subscription(&listener).await;
        send(&mut peer, snapshot(40, Some(tree(TREE + 2)))).await;
        at(&mut rx, 5, 40).await;
        assert_eq!(ready(&rx.borrow()).tree.as_ref().unwrap().id, TREE + 2);
        peer.write_all(b"{").await.unwrap();
        drop(rx);
        worker.await.unwrap().unwrap();
        match peer.read(&mut [0]).await {
            Ok(0) => {}
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => {}
            other => panic!("subscription did not close on cancellation: {other:?}"),
        }
    })
    .await;
}

#[tokio::test]
async fn cross_address_replies_and_deltas_before_the_cut_are_never_accepted() {
    bounded(async {
        let (_dir, listener, client) = endpoint();
        let (mut rx, worker) = watching(client);
        let mut peer = subscription(&listener).await;
        send(
            &mut peer,
            Reply::TreeSnapshot {
                session: SESSION + 1,
                pane: PANE,
                revision: 20,
                tree: Some(tree(TREE)),
            },
        )
        .await;
        unavailable(&mut rx).await;
        assert_eq!(peer.read(&mut [0]).await.unwrap(), 0);

        let mut peer = subscription(&listener).await;
        send(&mut peer, update(21, TreeChange::Show { tree: tree(TREE) })).await;
        assert_eq!(peer.read(&mut [0]).await.unwrap(), 0);
        let mut peer = subscription(&listener).await;
        send(&mut peer, snapshot(20, Some(tree(TREE)))).await;
        at(&mut rx, 1, 20).await;
        send(
            &mut peer,
            Reply::TreeUpdate {
                session: SESSION,
                pane: PANE - 1,
                revision: 21,
                change: Arc::new(TreeChange::Rows),
            },
        )
        .await;
        worker.await.unwrap().unwrap_err();
        assert!(matches!(*rx.borrow(), TreeView::Unavailable(_)));
    })
    .await;
}

#[tokio::test]
async fn rejected_tree_subscription_does_not_retry_or_open_a_row_attachment() {
    bounded(async {
        let (_dir, listener, client) = endpoint();
        let (rx, worker) = watching(client);
        let mut peer = subscription(&listener).await;
        send(&mut peer, Reply::Error { code: "invalid_message".into(), message: "unknown request".into() }).await;
        tokio::select! {
            result = worker => { result.unwrap().unwrap_err(); }
            _ = listener.accept() => panic!("rejected tree subscription opened another socket"),
        }
        assert!(matches!(&*rx.borrow(), TreeView::Unavailable(reason) if reason.contains("invalid_message")));
    })
    .await;
}

#[test]
fn rejected_deltas_never_change_nodes_hints_or_revision() {
    let scroll = ViewportHint::Scroll {
        node: 2,
        direction: "down".into(),
    };
    let mut cut = TreeCut {
        generation: 1,
        revision: 10,
        tree: Some(tree(TREE)),
        hints: vec![scroll.clone()],
    };
    for (revision, change) in [
        (9, TreeChange::Rows),
        (
            10,
            TreeChange::Show {
                tree: tree(TREE + 1),
            },
        ),
        (12, TreeChange::Rows),
        (
            11,
            TreeChange::Patch {
                patch: TreePatch {
                    remove: vec![2],
                    ..patch(TREE + 1)
                },
            },
        ),
    ] {
        assert!(cut.apply(revision, change).is_err());
        assert_eq!(cut.revision, 10);
        assert_eq!(cut.tree.as_ref(), Some(&tree(TREE)));
        assert_eq!(cut.hints.as_slice(), std::slice::from_ref(&scroll));
    }
    cut.apply(11, TreeChange::Rows).unwrap();
    assert!(cut.hints.is_empty());
    assert!(
        cut.apply(12, TreeChange::Patch { patch: patch(TREE) })
            .is_err()
    );
    assert!(cut.handed_back());
    assert_eq!(cut.revision, 11);
    cut.revision = u64::MAX;
    assert!(cut.apply(0, TreeChange::Show { tree: tree(TREE) }).is_err());
    assert_eq!(cut.revision, u64::MAX);
    assert!(cut.tree.is_none());
}
