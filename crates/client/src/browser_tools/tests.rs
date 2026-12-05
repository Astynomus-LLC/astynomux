use super::*;
use crate::test_socket;
use serde_json::json;

#[tokio::test]
async fn revoking_one_grant_unlinks_and_cancels_only_its_own_exchange() {
    test_socket::bounded(async {
        let (_dir, _listener, client) = test_socket::endpoint();
        let session = 7;
        let (grant, mut calls) = Grant::open(&client, session, &Handle::current()).unwrap();
        let (other, mut other_calls) = Grant::open(&client, session, &Handle::current()).unwrap();
        let key = grant.key().to_owned();
        let daemon = &client.socket_path;
        let path = endpoint(daemon, session, &key).unwrap();
        let (result, ()) = tokio::join!(request(daemon, session, &key, Command::Read), async {
            let call = calls.recv().await.unwrap();
            assert!(matches!(call.command, Command::Read));
            drop(grant);
            assert!(!path.try_exists().unwrap());
            assert!(call.reply.send(Ok(json!({"text": "private"}))).is_err());
        });
        assert!(result.is_err());
        assert!(request(daemon, session, &key, Command::Read).await.is_err());
        let (result, ()) = tokio::join!(
            request(daemon, session, other.key(), Command::Reload),
            async {
                let call = other_calls.recv().await.unwrap();
                assert!(matches!(call.command, Command::Reload));
                call.reply.send(Ok(json!({"accepted": true}))).unwrap();
            }
        );
        assert_eq!(result.unwrap(), json!({"accepted": true}));
    })
    .await;
}

async fn raw_reply(path: &Path, request: &Value) -> Reply {
    let mut stream = transport::connect(path).await.unwrap();
    stream
        .write_all(&encode(request, MAX_REQUEST).unwrap())
        .await
        .unwrap();
    serde_json::from_slice(&read_frame(&mut stream, MAX_REPLY).await.unwrap()).unwrap()
}

#[tokio::test]
async fn address_knowledge_and_malformed_frames_do_not_dispatch_calls() {
    test_socket::bounded(async {
        let (_dir, _listener, client) = test_socket::endpoint();
        let (grant, mut calls) = Grant::open(&client, 1, &Handle::current()).unwrap();
        let path = endpoint(&client.socket_path, 1, grant.key()).unwrap();
        let bad_key: String = grant
            .key()
            .chars()
            .map(|c| if c == '0' { '1' } else { '0' })
            .collect();
        assert!(matches!(
            raw_reply(&path, &json!({"key": bad_key, "command": "read"})).await,
            Reply::Error(msg) if msg.contains("invalid preview grant")
        ));
        assert!(matches!(
            raw_reply(&path, &json!({"key": grant.key(), "command": "evaluate"})).await,
            Reply::Error(msg) if msg.contains("malformed")
        ));
        let mut stream = transport::connect(&path).await.unwrap();
        stream.write_u32(u32::MAX).await.unwrap();
        assert!(stream.read_u8().await.is_err());

        let (result, ()) = tokio::join!(
            request(&client.socket_path, 1, grant.key(), Command::Reload),
            async {
                let call = calls.recv().await.unwrap();
                assert!(matches!(call.command, Command::Reload));
                call.reply
                    .send(Err(anyhow!("preview is not ready")))
                    .unwrap();
            }
        );
        assert_eq!(result.unwrap_err().to_string(), "preview is not ready");
    })
    .await;
}
