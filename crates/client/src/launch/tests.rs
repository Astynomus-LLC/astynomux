use super::*;
use std::fs::{File, OpenOptions};

use astynomux_core::{
    protocol::{Reply, Request, read_request, write_reply},
    transport::Listener,
};
use tempfile::TempDir;
use tokio::{io::BufReader, time::timeout};

const LIMIT: Duration = Duration::from_secs(8);
const CONFIG: &str = "launch config.toml";

fn unmanaged(command: Command) -> Launch {
    Launch {
        command,
        managed: false,
        rollback: None,
    }
}

fn sandbox() -> Result<TempDir> {
    let root = crate::socket_test_dir()?;
    fs::write(
        root.path().join(CONFIG),
        "data_dir = 'private'\nsocket_path = 'private/sock'\ndaemon_binary = 'missing.exe'\n",
    )?;
    Ok(root)
}

fn child_fixture(mode: &str, root: &Path) -> Result<Command> {
    let mut cmd = Command::new(env::current_exe()?);
    // The working directory and exact test name are the entire recipe, just
    // as the shipped launcher takes only an executable and literal arguments.
    cmd.args([
        "--ignored",
        "--exact",
        &format!("launch::tests::{mode}_child"),
    ])
    .current_dir(root);
    Ok(cmd)
}

async fn published(path: &Path) -> Result<()> {
    timeout(LIMIT, async {
        while !path.try_exists()? {
            sleep(Duration::from_millis(10)).await;
        }
        Ok::<_, io::Error>(())
    })
    .await
    .with_context(|| format!("waiting for {}", path.display()))??;
    Ok(())
}

// Subprocess entry points use this test executable, not a shell or a daemon
// expected to be installed beside a cargo test binary. The service itself is
// the Phase 1 server, including its real store, socket, and protocol.
async fn daemon_process(root: &Path) -> Result<()> {
    fs::write(root.join(format!("start-{}", std::process::id())), b"")?;
    published(&root.join("bind")).await?;
    let config = Config::load(Some(&root.join(CONFIG)))?;
    astynomux_core::server::run(config, async {
        published(&root.join("stop"))
            .await
            .map_err(io::Error::other)
    })
    .await?;
    fs::write(root.join("done"), b"")?;
    Ok(())
}

async fn launcher_process(root: &Path) -> Result<()> {
    let config = Config::load(Some(&root.join(CONFIG)))?;
    fs::write(root.join(format!("waiting-{}", std::process::id())), b"")?;
    published(&root.join("go")).await?;
    ensure_running(&config, Instant::now() + LIMIT, || async {
        // Count attempts, not just successful binds: the daemon itself also
        // rejects duplicates, which would otherwise hide a launcher bug.
        fs::write(root.join(format!("attempt-{}", std::process::id())), b"")?;
        child_fixture("daemon", root).map(unmanaged)
    })
    .await
}

#[tokio::test]
#[ignore = "subprocess entrypoint"]
async fn daemon_child() -> Result<()> {
    daemon_process(&env::current_dir()?).await
}

#[tokio::test]
#[ignore = "subprocess entrypoint"]
async fn launcher_child() -> Result<()> {
    launcher_process(&env::current_dir()?).await
}

#[tokio::test]
async fn cross_process_cold_start_and_reattach() -> Result<()> {
    let temp = sandbox()?;
    let root = temp.path();
    let launcher = || -> Result<_> {
        Ok(
            tokio::process::Command::from(child_fixture("launcher", root)?)
                .kill_on_drop(true)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()?,
        )
    };
    let first = launcher()?;
    let second = launcher()?;
    for child in [&first, &second] {
        published(&root.join(format!("waiting-{}", child.id().unwrap()))).await?;
    }
    fs::write(root.join("go"), b"")?;
    fs::write(root.join("bind"), b"")?;
    // A detached descendant must not keep either launcher's output pipes
    // open: EOF must arrive while the daemon is still serving.
    let (first, second) = timeout(LIMIT, async {
        tokio::join!(first.wait_with_output(), second.wait_with_output())
    })
    .await
    .context("launcher exit or output EOF while detached daemon remained live")?;
    for output in [first?, second?] {
        ensure!(output.status.success(), "contender: {:?}", output);
    }
    let reopened = ensure_daemon(Some(&root.join(CONFIG)), LIMIT).await?;
    assert!(reopened.list().await?.is_empty());
    // An explicit override, then a manually owned socket with a stale launch
    // record: neither may be stopped, even if the release is exactly ours.
    let cfg = root.join(CONFIG);
    let explicit = inspect_local_core(Some(&cfg)).await?;
    assert_eq!(explicit.management, CoreManagement::Unmanaged);
    fs::write(&cfg, "data_dir = 'private'\nsocket_path = 'private/sock'\n")?;
    Authority::mint(&Config::load(Some(&cfg))?)?;
    let manual = inspect_local_core(Some(&cfg)).await?;
    assert_eq!(
        manual.release.as_deref(),
        Some(astynomux_core::RELEASE_VERSION)
    );
    assert_eq!(manual.management, CoreManagement::Unmanaged);
    for mode in [RestartMode::Graceful, RestartMode::Force] {
        assert!(
            restart_local_core(Some(&cfg), &manual, astynomux_core::RELEASE_VERSION, mode)
                .await
                .is_err()
        );
    }
    assert!(reopened.list().await?.is_empty());
    fs::write(root.join("stop"), b"")?;
    published(&root.join("done")).await?;
    for prefix in ["attempt-", "start-"] {
        assert_eq!(
            fs::read_dir(root)?
                .filter_map(Result::ok)
                .filter(|e| e.file_name().to_string_lossy().starts_with(prefix))
                .count(),
            1,
            "{prefix}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn timed_out_start_is_not_killed_or_duplicated() -> Result<()> {
    let temp = sandbox()?;
    let root = temp.path();
    let config = Config::load(Some(&root.join(CONFIG)))?;
    let error = ensure_running(
        &config,
        Instant::now() + Duration::from_millis(300),
        || async { child_fixture("daemon", root).map(unmanaged) },
    )
    .await
    .unwrap_err();
    assert!(format!("{error:#}").contains("timed out"), "{error:#}");
    fs::write(root.join("bind"), b"")?;
    ensure_running(&config, Instant::now() + LIMIT, || async {
        bail!("unexpected second spawn")
    })
    .await?;
    fs::write(root.join("stop"), b"")?;
    published(&root.join("done")).await
}

#[tokio::test]
async fn child_exit_is_reported_before_the_deadline() -> Result<()> {
    let temp = sandbox()?;
    let path = temp.path().join(CONFIG);
    let config = Config::load(Some(&path))?;
    // libtest rejects --config: a real process that exits without binding.
    let error = ensure_running(&config, Instant::now() + LIMIT, || async {
        Ok(unmanaged({
            let mut c = Command::new(env::current_exe()?);
            c.arg("--config").arg(&path);
            c
        }))
    })
    .await
    .unwrap_err();
    assert!(format!("{error:#}").contains("exited with"), "{error:#}");
    Ok(())
}

#[test]
fn resolution_uses_the_toml_directory_then_sibling_then_path() -> Result<()> {
    let temp = sandbox()?;
    let root = temp.path();
    let path_bin = root.join("tools");
    fs::create_dir(&path_bin)?;
    let install = |path: &Path| -> Result<()> {
        File::create(path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
        }
        Ok(())
    };
    let suffix = std::env::consts::EXE_SUFFIX;
    let app = root.join(format!("astynomux{suffix}"));
    let installed = format!("astynomux-core{suffix}");
    let sibling = root.join(&installed);
    let fallback = path_bin.join(&installed);
    let cfg = Config::load(Some(&root.join(CONFIG)))?;
    install(&fallback)?;
    assert_eq!(
        discover(&cfg, &app, Some(path_bin.as_os_str()))?,
        Some(Binary {
            path: fallback.clone(),
            source: Source::Path
        })
    );
    install(&sibling)?;
    // A present but corrupt sibling is not a reason to silently use PATH.
    let bad = discover(&cfg, &app, Some(path_bin.as_os_str())).unwrap_err();
    assert!(format!("{bad:#}").contains(&sibling.display().to_string()));
    let config = root.join(CONFIG);
    let text = format!("daemon_binary = 'tools/{installed}'\ndata_dir = 'private'\n");
    fs::write(&config, &text)?;
    let (_, relative) = Config::load_for_launch(Some(&config))?;
    let configured = resolve(&cfg, relative)?.unwrap();
    assert!(!configured.managed());
    let cmd = configured.launch(&cfg).command;
    assert_eq!(Path::new(cmd.get_program()), fallback);
    assert!(
        cmd.get_args()
            .eq([OsStr::new("--config"), config.as_os_str()])
    );
    fs::write(
        &config,
        format!("daemon_binary = '{}'\n", fallback.display()),
    )?;
    let (_, absolute) = Config::load_for_launch(Some(&config))?;
    assert_eq!(absolute.as_deref(), Some(fallback.as_path()));
    assert_eq!(resolve(&cfg, absolute)?.unwrap().source, Source::Configured);
    let invalid = root.join("missing.exe");
    let err = resolve(&cfg, Some(invalid.clone())).unwrap_err();
    assert!(format!("{err:#}").contains(&*invalid.display().to_string()));
    Ok(())
}

#[tokio::test]
async fn existing_store_owner_is_given_time_to_publish_its_socket() -> Result<()> {
    let temp = sandbox()?;
    let config = Config::load(Some(&temp.path().join(CONFIG)))?;
    drop(transport::try_launch_lease(&config.socket_path)?);
    let lease = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(config.data_dir.join("state.lock"))?;
    lease.try_lock()?;
    // Start polling before publishing the endpoint: without the lease check
    // the first poll would immediately invoke the failing spawn callback.
    let pending = ensure_running(&config, Instant::now() + LIMIT, || async {
        bail!("spawn during restore")
    });
    tokio::pin!(pending);
    tokio::select! {
        biased;
        result = &mut pending => bail!("did not wait for owner's socket: {result:?}"),
        _ = tokio::task::yield_now() => {}
    }
    let listener = Listener::bind(&config.socket_path)?;
    let serve = async {
        let mut peer = BufReader::new(listener.accept().await?);
        assert!(matches!(
            read_request(&mut peer).await?,
            Some(Request::List)
        ));
        write_reply(peer.get_mut(), &Reply::Sessions { sessions: vec![] }).await?;
        Ok::<_, anyhow::Error>(())
    };
    tokio::try_join!(pending, serve)?;
    Ok(())
}

#[tokio::test]
async fn unresponsive_or_incompatible_peer_is_never_replaced() -> Result<()> {
    let temp = sandbox()?;
    let config = Config::load(Some(&temp.path().join(CONFIG)))?;
    let listener = Listener::bind(&config.socket_path)?;
    let deadline = Instant::now() + Duration::from_millis(200);
    let (result, accepted) = tokio::join!(
        ensure_running(&config, deadline, || async {
            panic!("spawned on an occupied socket")
        }),
        timeout(LIMIT, listener.accept()),
    );
    // Keep the accepted peer open but silent until the caller times out.
    drop(accepted??);
    let error = result.unwrap_err();
    assert!(format!("{error:#}").contains("timed out"), "{error:#}");
    let serve = async {
        let mut peer = BufReader::new(listener.accept().await?);
        assert!(matches!(
            read_request(&mut peer).await?,
            Some(Request::List)
        ));
        write_reply(peer.get_mut(), &Reply::Ok).await?;
        Ok::<_, anyhow::Error>(())
    };
    let (reply, result) = tokio::join!(
        serve,
        ensure_running(&config, Instant::now() + LIMIT, || async {
            panic!("spawned on an incompatible peer")
        })
    );
    reply?;
    assert!(result.is_err());
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn unsafe_directory_and_foreign_endpoint_are_left_alone() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let temp = sandbox()?;
    let config = Config::load(Some(&temp.path().join(CONFIG)))?;
    let check = || {
        ensure_running(&config, Instant::now() + LIMIT, || async {
            panic!("unexpected spawn")
        })
    };
    fs::create_dir(&config.data_dir)?;
    fs::set_permissions(&config.data_dir, fs::Permissions::from_mode(0o755))?;
    assert!(check().await.is_err());
    fs::set_permissions(&config.data_dir, fs::Permissions::from_mode(0o700))?;
    fs::write(&config.socket_path, b"keep")?;
    assert!(check().await.is_err());
    assert_eq!(fs::read(&config.socket_path)?, b"keep");
    fs::remove_file(&config.socket_path)?;
    drop(std::os::unix::net::UnixListener::bind(&config.socket_path)?);
    assert!(check().await.is_err());
    assert!(config.socket_path.try_exists()?);
    Ok(())
}
