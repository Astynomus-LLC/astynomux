use super::*;
use harness::output;
use serde_json::json;
use std::time::Duration;

// Start with actual current-format snapshots (also lets the daemon create the
// data dir and its native owner-only permissions), not a guessed serde fixture.
async fn populated(case: Sandbox) -> Result<(Sandbox, Value)> {
    let mut child = case.start(Some(&case.config())).await?;
    create(&case, "good", None, vec![]).await?;
    create(&case, "other", None, vec![]).await?;
    stop(&case, &mut child, Exit::Kill).await?;
    let initial = state(&case)?;
    Ok((case, initial))
}

#[tokio::test]
async fn corrupt_snapshots_preserved_and_rejected_as_a_whole() -> Result<()> {
    let case = sandbox()?;
    timeout(Duration::from_secs(35), async {
        let (case, mut wrong_focus) = populated(case).await?;
        wrong_focus["sessions"][1]["focused"] = json!(u64::MAX);
        let path = case.path("data/state.json");
        let mut archives = Vec::new();
        for (kind, bytes) in [
            (
                "syntax",
                b"{\"version\":{\"major\":1,\"minor\":1},\"sessions\":[".to_vec(),
            ),
            ("semantic", serde_json::to_vec(&wrong_focus)?),
        ] {
            fs::write(&path, &bytes)?;
            let (mut child, log) = case.start_logged(Some(&case.config())).await?;
            let lower = log.to_lowercase();
            assert!(
                log.contains(path.to_str().unwrap()),
                "missing corrupt path in {log:?}"
            );
            let causes: &[&str] = if kind == "syntax" {
                &["eof", "line", "end of"]
            } else {
                &["focus", "pane"]
            };
            assert!(
                causes.iter().any(|s| lower.contains(s)),
                "no diagnostic for {kind} problem: {log:?}"
            );
            let Reply::Sessions { sessions } = control(&case, Request::List).await? else {
                bail!("no session list after {kind} corruption");
            };
            assert!(sessions.is_empty(), "partially accepted corrupt snapshot");
            // Force replacement of state.json; the original must survive this save.
            create(&case, "new", None, vec![]).await?;
            assert_eq!(state(&case)?["sessions"][0]["name"], "new");
            let mut preserved = None;
            for entry in fs::read_dir(case.path("data"))? {
                let entry = entry?;
                if entry.path() != path
                    && entry.file_type()?.is_file()
                    && fs::read(entry.path()).is_ok_and(|archived| archived == bytes)
                {
                    preserved = Some(entry.file_name());
                    break;
                }
            }
            let name = preserved.context("missing original corrupt bytes")?;
            println!("{kind} corruption: {log}empty daemon; original bytes preserved in {name:?}");
            archives.push((case.path("data").join(name), bytes));
            stop(&case, &mut child, Exit::Kill).await?;
        }
        for (archive, original) in archives {
            assert_eq!(
                fs::read(archive)?,
                original,
                "overwrote an earlier quarantine"
            );
        }
        Ok(())
    })
    .await
    .context("corruption restart deadline")?
}

#[tokio::test]
async fn unknown_major_older_and_future_minor_refused_untouched() -> Result<()> {
    let (case, _) = populated(sandbox()?).await?;
    let path = case.path("data/state.json");
    for (major, minor) in [(77, 3), (1, 0), (1, 52)] {
        // A foreign payload need not conform to 1.1. Refusing the version
        // takes precedence; treating this as a corrupt 1.1 file would be loss.
        let bytes = serde_json::to_vec(&json!({
            "version": {"major": major, "minor": minor}, "foreign_sessions": "not our schema"
        }))?;
        fs::write(&path, &bytes)?;
        let refused = output(case.daemon().arg("--config").arg(case.config())).await?;
        let log = String::from_utf8_lossy(&refused.stderr);
        assert!(
            !refused.status.success(),
            "started with foreign state {major}.{minor}"
        );
        assert!(
            log.contains("state.json") && log.contains(&format!("{major}.{minor}")),
            "version diagnostic: {log}"
        );
        assert_eq!(fs::read(&path)?, bytes, "changed incompatible state");
        println!("state {major}.{minor}: refused unchanged: {}", log.trim());
    }
    Ok(())
}
