//! Deterministic PTY recipient fixture, not a model or evidence of a two-runtime model run.
#[allow(dead_code)]
#[path = "daemon_e2e/harness.rs"]
mod harness;

use std::{fs, path::PathBuf};

use anyhow::{Context, Result, bail, ensure};
use astynomux_core::{
    handoff::{HandoffInput, HandoffPayload},
    protocol::{Reply, Request, SessionInfo, read_reply},
};
use harness::{Sandbox, connection, published};
use tokio::time::timeout;

const EXTRA: &str = "notes/-- offset [1].txt";
const STAGED: &[u8] = &[255, 0, 77, 99];
const WORKING: &[u8] = &[255, 0, 128, 3];

#[test]
#[ignore = "non-model PTY recipient for handoff regressions"]
fn handoff_recipient_fixture() -> Result<()> {
    let prompt = std::env::args()
        .next_back()
        .context("no starting argument")?;
    let payload: HandoffPayload =
        serde_json::from_str(prompt.lines().next_back().context("missing JSON")?)?;
    ensure!(payload.version == 1, "unknown payload version");
    let receipt = match payload.task.as_str() {
        "sum packet and offset" => {
            let skip: usize = payload
                .context_summary
                .strip_prefix("Bytes already processed: ")
                .context("missing progress")?
                .parse()?;
            let packet = fs::read("packet.bin")?;
            let offset: usize = fs::read_to_string(EXTRA)?.trim().parse()?;
            let total: usize = packet[skip..].iter().map(|&b| usize::from(b)).sum();
            fs::write("packet.bin", b"recipient edit")?;
            (total + offset).to_string()
        }
        "report launch directory" => {
            ensure!(
                payload.worktree.is_none() && payload.branch.is_none(),
                "invented Git identity"
            );
            std::env::current_dir()?
                .canonicalize()?
                .to_str()
                .context("non-Unicode cwd")?
                .to_owned()
        }
        _ => bail!("unexpected fixture task"),
    };
    ensure!(
        payload.definition_of_done == "publish receipt",
        "unexpected completion criterion"
    );
    fs::write("receipt.tmp", receipt)?;
    fs::rename("receipt.tmp", "receipt")?;
    Ok(())
}

fn sandbox() -> Result<Sandbox> {
    let case = Sandbox::new()?;
    let argv = vec![
        std::env::current_exe()?
            .into_os_string()
            .into_string()
            .expect("Unicode test binary"),
        "--exact".into(),
        "handoff_recipient_fixture".into(),
        "--ignored".into(),
        "--nocapture".into(),
    ];
    fs::write(
        case.config(),
        format!(
            "data_dir = 'data'\nsocket_path = 'private/sock'\n[harnesses]\npi = {}\n",
            serde_json::to_string(&argv)?
        ),
    )?;
    Ok(case)
}

async fn control(case: &Sandbox, req: Request) -> Result<Reply> {
    timeout(harness::DEADLINE, async {
        let mut stream = connection(&case.socket(), &req).await?;
        read_reply(&mut stream)
            .await?
            .context("daemon closed without reply")
    })
    .await?
}

async fn create(case: &Sandbox, repo: Option<PathBuf>) -> Result<SessionInfo> {
    let req = Request::Create {
        name: "sender".into(),
        repo,
        adapter: None,
        tsp: false,
        command: vec![
            std::env::current_exe()?.display().to_string(),
            "--list".into(),
        ],
        cols: 80,
        rows: 24,
    };
    match control(case, req).await? {
        Reply::Created { session } => Ok(session),
        other => bail!("create: {other:?}"),
    }
}

fn input() -> HandoffInput {
    HandoffInput {
        task: "sum packet and offset".into(),
        context_summary: "Bytes already processed: 2".into(),
        definition_of_done: "publish receipt".into(),
        files_changed: vec!["named-commit".into()],
    }
}

fn request(source: u64, name: &str, harness: &str, input: HandoffInput) -> Request {
    Request::Handoff {
        source,
        name: name.into(),
        harness: harness.into(),
        input,
    }
}

async fn error(case: &Sandbox, req: Request, expected: &str) -> Result<()> {
    match control(case, req).await? {
        Reply::Error { code, .. } if code == expected => Ok(()),
        other => bail!("expected {expected}, got {other:?}"),
    }
}

#[tokio::test]
async fn dirty_handoff_preserves_staging_and_the_fixture_uses_working_files_and_context()
-> Result<()> {
    let case = sandbox()?;
    let repo = case.path("source repo");
    fs::create_dir(&repo)?;
    case.git(&repo, &["init", "-q"]).await?;
    fs::write(repo.join("packet.bin"), [0, 0])?;
    fs::write(repo.join("obsolete"), "old")?;
    fs::write(repo.join(".gitignore"), "secret\n")?;
    case.git(&repo, &["add", "."]).await?;
    let commit = [
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=f@example.invalid",
        "commit",
        "-qm",
        "base",
    ];
    case.git(&repo, &commit).await?;
    let _daemon = case.start(Some(&case.config())).await?;
    let sender = create(&case, Some(repo)).await?;
    let source = sender.worktree.as_deref().context("missing source tree")?;
    for name in ["named-commit", "unnamed-commit"] {
        fs::write(source.join(name), "committed")?;
    }
    case.git(source, &["add", "."]).await?;
    case.git(source, &commit).await?;
    fs::write(source.join("packet.bin"), STAGED)?;
    case.git(source, &["add", "packet.bin"]).await?;
    fs::write(source.join("packet.bin"), WORKING)?;
    fs::remove_file(source.join("obsolete"))?;
    fs::write(source.join("secret"), "ignored")?;
    fs::create_dir(source.join("notes"))?;
    fs::write(source.join(EXTRA), "7")?;
    #[cfg(unix)]
    std::os::unix::fs::symlink(EXTRA, source.join("link\nleaf"))?;

    let req = request(sender.id, "recipient", "pi", input());
    let Reply::HandedOff { session, payload } = control(&case, req).await? else {
        bail!("expected handoff success");
    };
    let dest = session.worktree.context("missing recipient worktree")?;
    assert_ne!(dest, source);
    assert_eq!(payload.branch.as_deref(), Some("sender"));
    assert_eq!(payload.worktree.as_deref(), Some(source));
    let mut expected: Vec<PathBuf> = [
        "named-commit",
        "unnamed-commit",
        EXTRA,
        "obsolete",
        "packet.bin",
    ]
    .map(PathBuf::from)
    .into();
    #[cfg(unix)]
    expected.push("link\nleaf".into());
    expected.sort();
    assert_eq!(payload.files_changed, expected);
    assert_eq!(published(&dest.join("receipt")).await?, "138");
    assert_eq!(
        case.git(&dest, &["branch", "--show-current"]).await?.trim(),
        "recipient"
    );
    assert_eq!(
        case.git(&dest, &["rev-parse", "HEAD"]).await?,
        case.git(source, &["rev-parse", "HEAD"]).await?
    );
    for tree in [dest.as_path(), source] {
        let staged = harness::output(
            case.command("git")
                .current_dir(tree)
                .args(["show", ":packet.bin"]),
        )
        .await?;
        assert!(staged.status.success());
        assert_eq!(staged.stdout, STAGED);
    }
    assert_eq!(fs::read(dest.join("packet.bin"))?, b"recipient edit");
    assert_eq!(fs::read(source.join("packet.bin"))?, WORKING);
    assert!(!dest.join("obsolete").exists());
    assert!(!dest.join("secret").exists());
    assert!(!source.join("receipt").exists());
    #[cfg(unix)]
    assert_eq!(
        fs::read_link(dest.join("link\nleaf"))?,
        std::path::Path::new(EXTRA)
    );
    Ok(())
}

#[tokio::test]
async fn missing_source_and_invalid_requests_do_not_create_state_and_non_git_identity_is_null()
-> Result<()> {
    let case = sandbox()?;
    let _daemon = case.start(Some(&case.config())).await?;
    error(&case, request(999, "absent", "pi", input()), "not_found").await?;
    let source = create(&case, None).await?;
    error(
        &case,
        request(source.id, "../bad", "pi", input()),
        "invalid_request",
    )
    .await?;
    error(
        &case,
        request(source.id, "recipient", "unknown", input()),
        "invalid_request",
    )
    .await?;
    let mut bad = input();
    bad.files_changed.push("../outside".into());
    error(
        &case,
        request(source.id, "recipient", "pi", bad),
        "invalid_request",
    )
    .await?;
    error(
        &case,
        request(source.id, "sender", "pi", input()),
        "conflict",
    )
    .await?;
    let Reply::Sessions { sessions } = control(&case, Request::List).await? else {
        bail!("expected session list");
    };
    assert_eq!(sessions.len(), 1);
    let Reply::Session { session: details } =
        control(&case, Request::Inspect { session: source.id }).await?
    else {
        bail!("expected details");
    };
    let cwd = &details.panes[0].metadata.cwd;
    assert_eq!(cwd.canonicalize()?, case.path("").canonicalize()?);
    let mut launch = input();
    launch.task = "report launch directory".into();
    launch.files_changed.clear();
    let Reply::HandedOff { session, payload } =
        control(&case, request(source.id, "recipient", "pi", launch)).await?
    else {
        bail!("expected non-Git handoff");
    };
    assert!(session.worktree.is_none() && payload.branch.is_none() && payload.worktree.is_none());
    assert_eq!(
        PathBuf::from(published(&cwd.join("receipt")).await?),
        cwd.canonicalize()?
    );
    Ok(())
}
