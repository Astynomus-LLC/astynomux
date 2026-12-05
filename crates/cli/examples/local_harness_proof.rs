//! Manual macOS proof, not part of the test suite. No downloads or accounts.
//! Run `cargo build -p astynomux-core -p astynomux-cli --bins`, then
//! `cargo run -p astynomux-cli --example local_harness_proof --
//! /absolute/path/to/llama-server /absolute/path/to/model.gguf /path/to/omp /path/to/claude`.
//! Tested equipment: upstream llama.cpp b12931 + Qwen2.5-3B-Instruct Q4_K_M.
//! The example runs its own private daemon and loopback-only model. Both native
//! harnesses make actual inference requests; only Claude Code gets a Bash tool.
//! Add `--schedule-only` for an independent, unattended UTC minute-slot run.

use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;

fn checked(command: &mut Command) -> Result<String> {
    let out = command.output()?;
    ensure!(
        out.status.success(),
        "{command:?} failed ({}): {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?.trim().to_owned())
}

struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn log_process(cmd: &mut Command, log: &Path) -> Result<Process> {
    let out = File::create(log)?;
    Ok(Process(cmd.stdout(out.try_clone()?).stderr(out).spawn()?))
}

fn until<T>(what: &str, seconds: u64, mut poll: impl FnMut() -> Result<Option<T>>) -> Result<T> {
    let deadline = Instant::now() + Duration::from_secs(seconds);
    loop {
        if let Some(value) = poll()? {
            return Ok(value);
        }
        ensure!(Instant::now() < deadline, "timeout: {what}");
        sleep(Duration::from_millis(100));
    }
}

fn model_ready(port: u16) -> bool {
    let Ok(mut s) = TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port)) else {
        return false;
    };
    let _ = s.set_read_timeout(Some(Duration::from_secs(1)));
    let mut status = [0; 12];
    s.write_all(b"GET /health HTTP/1.0\r\nHost: localhost\r\n\r\n")
        .is_ok()
        && s.read_exact(&mut status).is_ok()
        && status.ends_with(b" 200")
}

// Copy only the four installed executables + this capture shim into the
// private directory: the sandbox can then deny reads of ALL real user homes.
fn clone_binary(from: &Path, to: &Path) -> Result<()> {
    let from = from
        .canonicalize()
        .with_context(|| format!("missing executable {from:?}"))?;
    checked(Command::new("/bin/cp").arg("-c").arg(from).arg(to))?;
    Ok(())
}

fn isolated(base: &Path, profile: &str, exe: impl AsRef<OsStr>) -> Command {
    let mut c = Command::new("/usr/bin/sandbox-exec");
    c.arg("-p")
        .arg(profile)
        .arg(exe)
        .current_dir(base)
        .env_clear()
        .env("HOME", base.join("home"))
        .env("TMPDIR", base.join("tmp"))
        .env(
            "PATH",
            format!("{}/bin:/usr/bin:/bin:/usr/sbin:/sbin", base.display()),
        )
        .env("SHELL", "/bin/bash")
        .env("TERM", "xterm-256color")
        .env("LC_ALL", "C")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null());
    c
}

fn child_harness(base: &Path, runtime: &str, prompt: &OsStr) -> Result<()> {
    let id = std::env::var("ASTYNOMUX_SESSION")?.parse::<u64>()?;
    // Never substitute provider traffic or manufacture an agent transition.
    // Only capture bytes actually emitted by the native print-mode programs.
    let mut c = Command::new(base.join("bin").join(runtime));
    match runtime {
        "claude" => {
            c.args(["--bare", "--strict-mcp-config", "--setting-sources", "", "--disable-slash-commands", "--model", "local-qwen", "--tools", "Bash", "--allowedTools", "Bash", "--no-session-persistence", "--system-prompt", "You are a local inventory assistant. When asked to run commands, use the Bash tool, inspect its output, and reply concisely with the facts observed. Preserve the spelling of astynomux-cli commands.", "--verbose", "--output-format", "stream-json", "-p"]);
        }
        "omp" => {
            c.args(["--model", "anthropic/claude-haiku-4-5", "--offline", "--no-session", "--no-tools", "--no-extensions", "--no-context-files", "--no-rules", "--no-title", "--no-skills", "--no-lsp", "--thinking", "off", "--max-time", "50", "--system-prompt", "You are a warehouse shift lead receiving an inventory audit handover. Restate in your own words what work is already finished and what the next worker must do; include the requested arithmetic in your answer. Do not echo the handoff JSON.", "-p"]);
        }
        _ => bail!("unknown harness {runtime}"),
    }
    let evidence = base.join(format!("session-{id}"));
    let raw = File::create(evidence.with_extension("stdout"))?;
    let status = c
        .arg("--")
        .arg(prompt)
        .stdin(Stdio::null())
        .stdout(raw)
        .stderr(File::create(evidence.with_extension("stderr"))?)
        .status()?;
    let result = (|| -> Result<String> {
        ensure!(status.success(), "{runtime} exited with {status}");
        let stdout = fs::read_to_string(evidence.with_extension("stdout"))?;
        if runtime == "omp" {
            ensure!(!stdout.trim().is_empty(), "omp produced no response");
            return Ok(stdout.trim().to_owned());
        }
        for line in stdout.lines().rev() {
            let Ok(event) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            if event["type"] == "result" {
                ensure!(event["is_error"] == false, "Claude result: {event}");
                return Ok(event["result"]
                    .as_str()
                    .context("missing assistant result")?
                    .to_owned());
            }
        }
        bail!("Claude Code emitted no result event")
    })();
    let (ext, text) = match &result {
        Ok(t) => ("answer", t.clone()),
        Err(e) => ("failed", e.to_string()),
    };
    let temporary = evidence.with_extension("pending");
    fs::write(&temporary, &text)?;
    fs::rename(temporary, evidence.with_extension(ext))?;
    println!("{text}");
    result.map(|_| ())
}

fn answer(base: &Path, id: u64) -> Result<String> {
    let stem = base.join(format!("session-{id}"));
    until(
        &format!("session {id}; see {stem:?}.stdout and .stderr"),
        100,
        || {
            if let Ok(e) = fs::read_to_string(stem.with_extension("failed")) {
                bail!("session {id}: {e}");
            }
            match fs::read_to_string(stem.with_extension("answer")) {
                Ok(a) => Ok(Some(a)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(e.into()),
            }
        },
    )
}

fn demo(runner: &Path, model: &Path, omp: &Path, claude: &Path, schedule_only: bool) -> Result<()> {
    ensure!(
        cfg!(target_os = "macos"),
        "this manual equipment needs macOS Seatbelt"
    );
    let runner = runner.canonicalize()?;
    let model = model.canonicalize()?;
    let me = std::env::current_exe()?;
    let binaries = me
        .parent()
        .and_then(Path::parent)
        .context("expected target/<profile>/examples")?;
    let temp = tempfile::Builder::new()
        .prefix("mux-proof-")
        .tempdir_in("/private/tmp")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o700))?;
    }
    // Keep the private, synthetic evidence even on a failed run; this path is
    // printed BEFORE any children start so an operator can inspect/remove it.
    let base = temp.keep();
    println!("Private proof directory: {}", base.display());
    for subdir in ["home", "bin", "tmp", "repo"] {
        fs::create_dir(base.join(subdir))?;
    }
    for (from, name) in [
        (me.as_path(), "capture"),
        (omp, "omp"),
        (claude, "claude"),
        (&binaries.join("astynomux-cli"), "astynomux-cli"),
        (&binaries.join("astynomux-core"), "astynomux-core"),
    ] {
        clone_binary(from, &base.join("bin").join(name))?;
    }
    let port = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))?
        .local_addr()?
        .port();
    let mut secret = [0u8; 16];
    getrandom::fill(&mut secret).map_err(|e| anyhow::anyhow!("randomness: {e}"))?;
    let key: String = secret.iter().map(|b| format!("{b:02x}")).collect();
    // Server takes only local model files and can accept only loopback traffic.
    let server_profile = format!(
        "(version 1)(allow default)(deny network*)(allow network-bind network-inbound (local ip \"localhost:{port}\"))"
    );
    let mut server = isolated(&base, &server_profile, &runner);
    server
        .env("LLAMA_API_KEY", &key)
        .args([
            "--offline",
            "--host",
            "127.0.0.1",
            "--port",
            &port.to_string(),
            "--no-webui",
            "--cors-origins",
            "localhost",
            "--alias",
            "local-qwen",
            "--ctx-size",
            "32768",
            "--parallel",
            "2",
            "--jinja",
            "--temp",
            "0",
            "--seed",
            "4242",
            "--model",
        ])
        .arg(model);
    let mut server = log_process(&mut server, &base.join("model.log"))?;
    until("model load (see model.log)", 60, || {
        ensure!(
            server.0.try_wait()?.is_none(),
            "model server exited; see model.log"
        );
        Ok(model_ready(port).then_some(()))
    })?;
    // Harnesses, tool subprocesses AND the daemon inherit this policy. IP egress
    // is denied except to this specific model; no credential-bearing home files.
    let profile = format!(
        "(version 1)(allow default)(deny file-read* file-write* (subpath \"/Users\"))(deny network-outbound (remote ip \"*:*\"))(allow network-outbound (remote ip \"localhost:{port}\"))"
    );
    let bin = base.join("bin");
    let config = base.join("mux.toml");
    let capture = bin.join("capture");
    fs::write(
        &config,
        format!(
            "data_dir='data'\nsocket_path='socket'\n[harnesses]\npi=['{}','capture','{}','omp']\nclaude=['{}','capture','{}','claude']\n",
            capture.display(),
            base.display(),
            capture.display(),
            base.display()
        ),
    )?;
    const SCHEDULE_TASK: &str = "Count the units in six full cartons holding eight units each. Reply in one sentence giving the inventory total as a decimal number.";
    if schedule_only {
        writeln!(
            fs::OpenOptions::new().append(true).open(&config)?,
            "[[schedules]]\nversion=1\nname='inventory'\ncron='* * * * *'\nharness='pi'\ntask='{SCHEDULE_TASK}'\nrepo='repo'"
        )?;
    }
    let repo = base.join("repo");
    let git = |args: &[&str]| {
        checked(
            isolated(&base, &profile, "/usr/bin/git")
                .current_dir(&repo)
                .args(args),
        )
    };
    git(&["init", "-q"])?;
    fs::write(repo.join("stock.txt"), "on_hand=53\nreserved=17\n")?;
    // Supply the helper with an executable measurement recipe, not the
    // counts or their answer. The two inputs can only come from its mailbox.
    fs::write(
        repo.join("tally"),
        "astynomux-cli start-task && astynomux-cli receive self > first.json && astynomux-cli receive self 1 > second.json && /usr/bin/jq -ers 'map(.message.text | fromjson) | add | add' first.json second.json | xargs astynomux-cli report\n",
    )?;
    fs::write(
        repo.join("deliver-batches"),
        "\
set -eu
read -r worker < helper.id
astynomux-cli message self \"$worker\" \"$1\"
astynomux-cli message self self 'private to foreman'
astynomux-cli message self \"$worker\" \"$2\"
",
    )?;
    git(&["add", "stock.txt", "tally", "deliver-batches"])?;
    git(&[
        "-c",
        "user.name=Proof",
        "-c",
        "user.email=proof@localhost",
        "commit",
        "-qm",
        "Initial ledger",
    ])?;
    let mut daemon = isolated(&base, &profile, bin.join("astynomux-core"));
    daemon
        .arg("--config")
        .arg(&config)
        .env("ANTHROPIC_BASE_URL", format!("http://127.0.0.1:{port}"))
        .env("ANTHROPIC_API_KEY", key)
        .env("PI_CODING_AGENT_DIR", base.join("home/.omp/agent"))
        .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
        .env("DISABLE_TELEMETRY", "1")
        .env("DISABLE_ERROR_REPORTING", "1")
        .env("DISABLE_AUTOUPDATER", "1")
        .env("DO_NOT_TRACK", "1")
        .env("CLAUDE_CODE_MAX_OUTPUT_TOKENS", "1024")
        .env("CLAUDE_CODE_DISABLE_BACKGROUND_TASKS", "1");
    let mut daemon = log_process(&mut daemon, &base.join("daemon.log"))?;
    until("private daemon startup", 10, || {
        ensure!(
            daemon.0.try_wait()?.is_none(),
            "daemon exited; see daemon.log"
        );
        Ok(base.join("socket").exists().then_some(()))
    })?;
    let cli = |args: &[&str]| {
        checked(
            isolated(&base, &profile, bin.join("astynomux-cli"))
                .arg("--config")
                .arg(&config)
                .args(args),
        )
    };
    if schedule_only {
        // No CLI connection (not even list/watch) until the independent
        // capture process writes the real scheduled model answer.
        let id = until("unattended scheduled answer", 85, || {
            for entry in fs::read_dir(&base)? {
                let path = entry?.path();
                if matches!(
                    path.extension().and_then(OsStr::to_str),
                    Some("answer" | "failed")
                ) && let Some(id) = path
                    .file_stem()
                    .and_then(OsStr::to_str)
                    .and_then(|s| s.strip_prefix("session-"))
                {
                    return Ok(Some(id.parse::<u64>()?));
                }
            }
            Ok(None)
        })?;
        let text = answer(&base, id)?;
        let info: Value = serde_json::from_str(&cli(&["inspect", &id.to_string()])?)?;
        let slot: u64 = info["name"]
            .as_str()
            .and_then(|s| s.strip_prefix("inventory-"))
            .context("scheduled session name")?
            .parse()?;
        let created = info["created_at_ms"]
            .as_u64()
            .context("creation timestamp")?;
        let pane = &info["panes"][0];
        println!(
            "Declared schedule: {}\nUnattended session {id}, UTC slot {slot}, created_at_ms {created}, worktree {}: {text}",
            cli(&["schedules"])?,
            info["worktree"]
        );
        ensure!(
            slot % 60 == 0 && (slot * 1000..slot * 1000 + 5_000).contains(&created),
            "launch not within 5s of its UTC minute"
        );
        ensure!(
            pane["adapter"] == "pi"
                && pane["command"]
                    .as_array()
                    .and_then(|a| a.last())
                    .and_then(Value::as_str)
                    == Some(SCHEDULE_TASK),
            "wrong scheduled launch recipe"
        );
        ensure!(
            text.split(|c: char| !c.is_alphanumeric())
                .any(|s| s == "48"),
            "wrong scheduled result"
        );
        return Ok(());
    }
    let create = |name: &str, prompt: &str| -> Result<u64> {
        Ok(cli(&[
            "create",
            name,
            "--repo",
            repo.to_str().unwrap(),
            "--adapter",
            "claude",
            "--",
            capture.to_str().unwrap(),
            "capture",
            base.to_str().unwrap(),
            "claude",
            prompt,
        ])?
        .parse()?)
    };
    let source = create(
        "audit",
        "Audit the available stock. Use your Bash tool once to run this exact command in the current directory: source stock.txt && echo $((on_hand - reserved)) | tee available.txt . The dot ends the sentence and is not part of the command. Reply in one sentence with the observed count and what was recorded.",
    )?;
    let source_text = answer(&base, source)?;
    let details: Value = serde_json::from_str(&cli(&["inspect", &source.to_string()])?)?;
    let source_tree = Path::new(details["worktree"].as_str().context("source worktree")?);
    ensure!(
        fs::read_to_string(source_tree.join("available.txt"))?.trim() == "36",
        "source did not record the correct balance"
    );
    println!("Claude source {source}: {source_text}");
    let task = "Plan packing the audited available inventory into cartons holding four units apiece. How many full cartons are needed? State both your inherited task and what work the previous worker already did.";
    let handoff: Value = serde_json::from_str(&cli(&[
        "handoff",
        &source.to_string(),
        "packing",
        "pi",
        task,
        &source_text,
        "Describe the completed audit and the remaining packing task; derive the number of full cartons from the audited balance.",
        "available.txt",
    ])?)?;
    let receiver = handoff["session"]["id"]
        .as_u64()
        .context("new session id")?;
    let recv_tree = Path::new(
        handoff["session"]["worktree"]
            .as_str()
            .context("receiving worktree")?,
    );
    ensure!(
        recv_tree != source_tree
            && fs::read_to_string(recv_tree.join("available.txt"))?.trim() == "36",
        "handoff did not transfer the dirty work"
    );
    let receiver_text = answer(&base, receiver)?;
    println!("Handoff: {handoff}\nomp receiver {receiver}: {receiver_text}");
    let word = |text: &str, n: &str| {
        text.split(|c: char| !c.is_alphanumeric())
            .any(|s| s.eq_ignore_ascii_case(n))
    };
    let lower = receiver_text.to_lowercase();
    ensure!(
        (word(&receiver_text, "9") || word(&receiver_text, "nine"))
            && (word(&receiver_text, "36") || lower.contains("thirty-six"))
            && lower.contains("carton"),
        "receiver did not connect the audited balance with the packing task; inspect its actual reply above"
    );

    let prompt = r#"You are the coordinator. Use your Bash tool once to execute this exact command in your current directory:

astynomux-cli helper self counter claude 'Use Bash to run sh tally' > helper.id && sh deliver-batches '[12,7]' '[24]' && xargs astynomux-cli wait-report self < helper.id | tee received.json

Read the resulting delivery and tell me the actual total reported by your helper."#;
    let coordinator = create("foreman", prompt)?;
    let reply = answer(&base, coordinator)?;
    let details: Value = serde_json::from_str(&cli(&["inspect", &coordinator.to_string()])?)?;
    let receipt = Path::new(
        details["worktree"]
            .as_str()
            .context("coordinator worktree")?,
    )
    .join("received.json");
    let delivery: Value = serde_json::from_slice(
        &fs::read(receipt).context("coordinator did not save the actual wait-report delivery")?,
    )?;
    let mail = &delivery["message"];
    let helper = mail["from"].as_u64().context("report sender")?;
    println!(
        "Helper {helper} report delivery: {delivery}\nClaude coordinator {coordinator}: {reply}"
    );
    ensure!(
        delivery["type"] == "delivery"
            && mail["to"] == coordinator
            && mail["kind"] == "report"
            && mail["event"]["previous"] == "working"
            && mail["event"]["state"] == "done",
        "expected addressed helper Done"
    );
    let worker: Value = serde_json::from_str(&cli(&["inspect", &helper.to_string()])?)?;
    ensure!(
        worker["panes"][0]["agent"] == mail["event"],
        "inspect and addressed Done differ"
    );
    let report = mail["report"].as_str().context("helper report")?;
    ensure!(
        word(report, "43") && word(&reply, "43"),
        "helper and coordinator did not communicate the correct sum"
    );
    for (from, to, after, text) in [
        (coordinator, helper, 0, "[12,7]"),
        (coordinator, helper, 1, "[24]"),
        (coordinator, coordinator, 0, "private to foreman"),
    ] {
        let saved: Value =
            serde_json::from_str(&cli(&["receive", &to.to_string(), &after.to_string()])?)?;
        let msg = &saved["message"];
        ensure!(
            msg["from"] == from
                && msg["to"] == to
                && msg["sequence"] == after + 1
                && msg["text"] == text,
            "misaddressed or out-of-order delivery: {saved}"
        );
        println!("Addressed mailbox: {saved}");
    }
    Ok(())
}

fn main() -> Result<()> {
    let mut args: Vec<_> = std::env::args_os().skip(1).collect();
    if let [mode, base, runtime, prompt] = args.as_slice()
        && mode == "capture"
    {
        return child_harness(
            Path::new(base),
            runtime.to_str().context("runtime")?,
            prompt,
        );
    }
    let schedule_only = args.last().is_some_and(|a| a == "--schedule-only");
    if schedule_only {
        args.pop();
    }
    let [server, model, omp, claude] = args.as_slice() else {
        bail!("expected: llama-server GGUF omp claude");
    };
    demo(
        &PathBuf::from(server),
        &PathBuf::from(model),
        &PathBuf::from(omp),
        &PathBuf::from(claude),
        schedule_only,
    )
}
