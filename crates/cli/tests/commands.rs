use std::process::Command;

/// Use a native executable, not the offline VT fixture. Both binaries must
/// preserve argv and the child's nonzero status, not just notice PTY EOF.
fn sample(command: &mut Command) -> &mut Command {
    #[cfg(unix)]
    command.args([
        "sh",
        "-c",
        "printf '\\033[32m%s\\033[0m' \"$1\"; exit 23",
        "sh",
        "A B",
    ]);
    #[cfg(windows)]
    command.args(["cmd.exe", "/D", "/C", "echo A B& exit /B 23"]);
    command
}

#[test]
fn debug_preserves_the_child_result_and_shows_the_decoded_grid() {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_astynomux-debug"));
    cmd.args(["--size", "12x4", "--"]);
    let result = sample(&mut cmd).output().unwrap();
    assert_eq!(
        result.status.code(),
        Some(23),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let dump = String::from_utf8(result.stdout).unwrap();
    assert!(dump.contains("0: \"A B\""), "{dump}");
    #[cfg(unix)]
    {
        assert!(dump.contains("cursor=(3,0)"), "{dump}");
        assert!(dump.contains("cols 0..3: fg=Named(Green)"), "{dump}");
    }
}

#[test]
fn daemon_returns_the_child_status_without_forwarding_raw_terminal_output() {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_astynomuxd"));
    cmd.arg("--");
    let result = sample(&mut cmd).output().unwrap();
    assert_eq!(
        result.status.code(),
        Some(23),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(result.stdout.is_empty());
}
