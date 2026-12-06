use super::*;
use crate::{
    conversation::Role,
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

fn watching(client: DaemonClient) -> (watch::Receiver<ConversationView>, JoinHandle<Result<()>>) {
    let (tx, rx) = watch::channel(ConversationView::Connecting);
    (
        rx,
        tokio::spawn(async move { client.watch_conversation(SESSION, PANE, &tx).await }),
    )
}

#[tokio::test(start_paused = true)]
async fn resumable_conversation_replaces_even_same_revision_and_ends_without_rebind() {
    use crate::RecoveryStatus;
    let (client, mut peer) = crate::test_socket::resumable();
    let (mut rx, worker) = watching(client);
    for (index, text) in ["first attachment", "only this item survived"]
        .into_iter()
        .enumerate()
    {
        let (request, mut channel) = peer.next().await;
        assert!(matches!(
            request,
            Request::SubscribeConversation {
                session: SESSION,
                pane: Some(PANE),
                controls: true
            }
        ));
        let generation = index as u64 + 1;
        let item = message(generation, Role::Agent, text);
        write_reply(&mut channel, &snapshot(17, vec![item.clone()]))
            .await
            .unwrap();
        at(&mut rx, generation, 17).await;
        assert_eq!(
            rx.borrow().snapshot().unwrap().items(),
            std::slice::from_ref(&item)
        );
        if index == 0 {
            drop(channel);
            let lost = rx
                .wait_for(|v| {
                    matches!(
                        v,
                        ConversationView::Offline {
                            status: RecoveryStatus::Reconnecting(1),
                            ..
                        }
                    )
                })
                .await
                .unwrap();
            assert_eq!(lost.snapshot().unwrap().items(), [item]);
        } else {
            write_reply(&mut channel, &Reply::Ended).await.unwrap();
        }
    }
    worker.await.unwrap().unwrap();
    assert!(matches!(*rx.borrow(), ConversationView::Ended));
}

async fn subscription(listener: &Listener) -> Stream {
    let (request, stream) = accept(listener).await;
    assert!(
        matches!(
            request,
            Request::SubscribeConversation {
                session: SESSION,
                pane: Some(PANE),
                controls: true,
            }
        ),
        "{request:?}"
    );
    stream
}

fn message(id: u64, role: Role, text: &str) -> Arc<ConversationItem> {
    Arc::new(ConversationItem::Message {
        id,
        role,
        text: text.into(),
    })
}

fn snapshot(revision: u64, items: Vec<Arc<ConversationItem>>) -> Reply {
    Reply::ConversationSnapshot {
        session: SESSION,
        pane: PANE,
        revision,
        items,
        controls: None,
    }
}

fn update(revision: u64, change: ConversationUpdate) -> Reply {
    Reply::ConversationUpdate {
        session: SESSION,
        pane: PANE,
        revision,
        change: Arc::new(change),
    }
}

fn append(id: u64, text: &str) -> ConversationUpdate {
    ConversationUpdate::AppendText {
        id,
        text: text.into(),
    }
}

async fn send(stream: &mut Stream, reply: Reply) {
    write_reply(stream, &reply).await.unwrap();
}

async fn at(rx: &mut watch::Receiver<ConversationView>, generation: u64, revision: u64) {
    rx.wait_for(|v| matches!(v, ConversationView::Ready(c) if (c.generation, c.revision) == (generation, revision)))
        .await.unwrap();
}

async fn unavailable(rx: &mut watch::Receiver<ConversationView>) {
    rx.wait_for(|v| matches!(v, ConversationView::Unavailable(_)))
        .await
        .unwrap();
}

#[tokio::test]
async fn skipped_paints_keep_wire_order_positions_and_exact_unicode() {
    bounded(async {
        let (_dir, listener, client) = endpoint();
        let (mut rx, worker) = watching(client);
        let mut peer = subscription(&listener).await;
        let opening = message(80, Role::User, "first");
        let thought = message(14, Role::Thought, "🎨");
        let reply = message(5, Role::Agent, "answer");
        send(
            &mut peer,
            snapshot(70, vec![opening.clone(), thought.clone(), reply.clone()]),
        )
        .await;
        at(&mut rx, 1, 70).await;
        let retained = {
            let view = rx.borrow();
            let ConversationView::Ready(cut) = &*view else {
                panic!()
            };
            assert_eq!(cut.last_changed_index(), None);
            cut.items()[1].clone()
        };
        let replacement = message(80, Role::User, "edited");
        let new = message(u64::MAX, Role::Agent, "tail");
        send(
            &mut peer,
            update(71, ConversationUpdate::Put { item: new.clone() }),
        )
        .await;
        send(&mut peer, update(72, append(14, "\n界"))).await;
        send(
            &mut peer,
            update(
                73,
                ConversationUpdate::Put {
                    item: replacement.clone(),
                },
            ),
        )
        .await;
        send(&mut peer, update(74, append(14, "e\u{301}\r\n"))).await;
        at(&mut rx, 1, 74).await;
        {
            let view = rx.borrow();
            let ConversationView::Ready(cut) = &*view else {
                panic!()
            };
            assert_eq!(
                cut.items(),
                &[
                    replacement,
                    message(14, Role::Thought, "🎨\n界e\u{301}\r\n"),
                    reply,
                    new
                ]
            );
            assert_eq!(cut.last_changed_index(), Some(1));
            assert_eq!(retained, thought);
        }
        send(&mut peer, Reply::Ended).await;
        tokio::select! {
            result = worker => result.unwrap().unwrap(),
            _ = listener.accept() => panic!("ended rebound to another conversation"),
        }
        assert!(matches!(*rx.borrow(), ConversationView::Ended));
        assert_eq!(peer.read(&mut [0; 1]).await.unwrap(), 0);
    })
    .await;
}

#[tokio::test]
async fn gap_lag_and_partial_disconnect_recover_only_from_a_new_addressed_cut() {
    bounded(async {
        let (_dir, listener, client) = endpoint();
        let (mut rx, worker) = watching(client);
        let mut peer = subscription(&listener).await;
        send(
            &mut peer,
            snapshot(44, vec![message(1, Role::User, "old conversation")]),
        )
        .await;
        at(&mut rx, 1, 44).await;
        send(&mut peer, update(46, append(1, "after gap"))).await;
        unavailable(&mut rx).await;
        assert_eq!(peer.read(&mut [0; 1]).await.unwrap(), 0);

        // A correctly numbered update cannot continue the old connection.
        let mut peer = subscription(&listener).await;
        send(&mut peer, update(45, append(1, "stale"))).await;
        assert_eq!(peer.read(&mut [0; 1]).await.unwrap(), 0);
        let mut peer = subscription(&listener).await;
        send(&mut peer, snapshot(44, vec![])).await;
        at(&mut rx, 2, 44).await;
        assert!(matches!(&*rx.borrow(), ConversationView::Ready(c) if c.items().is_empty()));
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
        send(&mut peer, snapshot(0, vec![])).await;
        at(&mut rx, 3, 0).await;
        peer.write_all(b"{\"version\":").await.unwrap();
        drop(peer);
        unavailable(&mut rx).await;
        let mut peer = subscription(&listener).await;
        let restarted = message(1, Role::Agent, "new generation");
        send(&mut peer, snapshot(44, vec![restarted.clone()])).await;
        at(&mut rx, 4, 44).await;
        assert!(matches!(&*rx.borrow(), ConversationView::Ready(c) if c.items() == [restarted]));
        peer.write_all(b"{\"type\":").await.unwrap();
        drop(rx);
        worker.await.unwrap().unwrap();
        // Closing a socket with unread bytes can reset, rather than FIN, the peer.
        match peer.read(&mut [0; 1]).await {
            Ok(0) => {}
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => {}
            other => panic!("expected a closed subscription after cancellation: {other:?}"),
        }
    })
    .await;
}

#[tokio::test]
async fn malformed_records_and_cross_address_replies_are_never_published() {
    bounded(async {
        let (_dir, listener, client) = endpoint();
        let (mut rx, worker) = watching(client);
        let mut peer = subscription(&listener).await;
        peer.write_all(b"not json\n").await.unwrap();
        unavailable(&mut rx).await;
        let mut peer = subscription(&listener).await;
        send(
            &mut peer,
            Reply::ConversationSnapshot {
                session: SESSION + 1,
                pane: PANE,
                revision: 1,
                items: vec![message(99, Role::User, "not this session")],
                controls: None,
            },
        )
        .await;
        assert_eq!(peer.read(&mut [0; 1]).await.unwrap(), 0);
        let mut peer = subscription(&listener).await;
        send(&mut peer, snapshot(0, vec![])).await;
        at(&mut rx, 1, 0).await;
        send(
            &mut peer,
            Reply::ConversationUpdate {
                session: SESSION,
                pane: PANE - 1,
                revision: 1,
                change: Arc::new(ConversationUpdate::Put {
                    item: message(42, Role::Agent, "not this pane"),
                }),
            },
        )
        .await;
        worker.await.unwrap().unwrap_err();
        assert!(matches!(*rx.borrow(), ConversationView::Unavailable(_)));
    })
    .await;
}

#[tokio::test]
async fn an_older_daemons_rejection_is_terminal_not_a_terminal_attachment() {
    bounded(async {
        let (_dir, listener, client) = endpoint();
        let (rx, worker) = watching(client);
        let mut peer = subscription(&listener).await;
        send(&mut peer, Reply::Error { code: "invalid_message".into(), message: "unknown request".into() }).await;
        tokio::select! {
            result = worker => { result.unwrap().unwrap_err(); }
            _ = listener.accept() => panic!("rejected subscription opened a fallback connection"),
        }
        assert!(matches!(&*rx.borrow(), ConversationView::Unavailable(reason) if reason.contains("invalid_message")));
    }).await;
}

#[tokio::test]
async fn controls_do_not_consume_a_content_revision_or_survive_a_reconnect() {
    use crate::conversation::TurnState;

    bounded(async {
        let (_dir, listener, client) = endpoint();
        let (mut rx, worker) = watching(client);
        let mut peer = subscription(&listener).await;
        let first = message(12, Role::User, "go");
        let running = Arc::new(ConversationControls { turn: TurnState::Running { turn_id: 42 }, ..Default::default() });
        send(&mut peer, Reply::ConversationSnapshot {
            session: SESSION, pane: PANE, revision: 11, items: vec![first.clone()], controls: Some(running),
        }).await;
        let interrupted = Arc::new(ConversationControls { turn: TurnState::Interrupted, permission_keys: Some(Vec::new()), ..Default::default() });
        send(&mut peer, Reply::ConversationControls { session: SESSION, pane: PANE, controls: interrupted.clone() }).await;
        rx.wait_for(|view| matches!(view, ConversationView::Ready(cut) if cut.revision == 11 && cut.controls.as_ref() == Some(&interrupted))).await.unwrap();
        send(&mut peer, update(12, ConversationUpdate::Put { item: message(13, Role::User, "again") })).await;
        at(&mut rx, 1, 12).await;
        assert!(matches!(&*rx.borrow(), ConversationView::Ready(c) if c.items()[0] == first && c.controls.as_ref() == Some(&interrupted)));
        drop(peer);
        unavailable(&mut rx).await;
        let mut peer = subscription(&listener).await;
        // A 1.5 peer ignores controls:true. Do not inherit the old writable cut.
        send(&mut peer, snapshot(12, vec![first])).await;
        at(&mut rx, 2, 12).await;
        assert!(matches!(&*rx.borrow(), ConversationView::Ready(c) if c.controls.is_none()));
        drop(rx);
        worker.await.unwrap().unwrap();
    }).await;
}

#[test]
fn rejects_ambiguous_items_invalid_targets_and_noncontiguous_revisions() {
    let plan = Arc::new(ConversationItem::Plan {
        id: 54,
        entries: vec![],
    });
    let zero = message(0, Role::User, "bad id");
    assert!(ConversationCut::snapshot(1, 20, vec![zero.clone()], None).is_err());
    assert!(ConversationCut::snapshot(1, 20, vec![plan.clone(), plan.clone()], None).is_err());
    let mut cut = ConversationCut::snapshot(1, 20, vec![plan.clone()], None).unwrap();
    for (revision, change) in [
        (21, ConversationUpdate::Put { item: zero }),
        (21, append(54, "not a message")),
        (21, append(86, "unknown")),
        (
            20,
            ConversationUpdate::Put {
                item: message(55, Role::User, "duplicate revision"),
            },
        ),
        (
            19,
            ConversationUpdate::Put {
                item: message(55, Role::User, "backwards"),
            },
        ),
    ] {
        assert!(cut.apply(revision, change).is_err());
        assert_eq!(cut.revision, 20);
        assert_eq!(cut.items(), std::slice::from_ref(&plan));
    }
    let mut cut =
        ConversationCut::snapshot(1, u64::MAX, vec![message(1, Role::Agent, "last")], None)
            .unwrap();
    assert!(cut.apply(0, append(1, "wrapped")).is_err());
}
