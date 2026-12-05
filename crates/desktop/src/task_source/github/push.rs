use super::super::{Checkout, checked, run};
use super::{Api, remote};
use anyhow::{Context, Result, ensure};
use astynomux_core::github_cli::clean_command;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use std::path::Path;
use tokio::process::Command;

fn isolated_git(dir: &Path) -> Command {
    let mut git = clean_command("git");
    git.current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("GIT_ALLOW_PROTOCOL", "https")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .args([
            "-c",
            "http.followRedirects=false",
            "-c",
            "http.sslVerify=true",
            "-c",
            "http.proxy=",
            "-c",
            "credential.helper=",
            "-c",
            "credential.interactive=false",
            "-c",
            "core.askPass=",
        ]);
    git
}

// RFC 4648, for HTTP Basic authentication. No secret in argv, URLs, files, or logs.
fn authorization(token: &[u8]) -> Result<String> {
    let token = token.strip_suffix(b"\n").unwrap_or(token);
    let token = token.strip_suffix(b"\r").unwrap_or(token);
    ensure!(
        !token.is_empty() && token.iter().all(u8::is_ascii_graphic),
        "gh returned invalid credentials"
    );
    let mut credential = b"x-access-token:".to_vec();
    credential.extend_from_slice(token);
    let mut header = String::from("Authorization: Basic ");
    STANDARD.encode_string(credential, &mut header);
    Ok(header)
}

pub(super) async fn publish(checkout: &Checkout, api: &Api, local: &str) -> Result<()> {
    // The worktree is agent-writable. Do not let its config (helpers, hooks,
    // includes, URL rewrites, push options, extra headers...) govern a network
    // operation, or let Git discover a different repo via inherited env vars.
    let objects = remote::object_directory(&checkout.path).await?;
    let tmp = tempfile::tempdir()?;
    let format = if local.len() == 64 { "sha256" } else { "sha1" };
    checked(isolated_git(tmp.path()).args([
        "init",
        "--bare",
        "--template=",
        &format!("--object-format={format}"),
        ".",
    ]))
    .await?;
    let token = run(api
        .command()
        .args(["auth", "token", "--hostname", "github.com"]))
    .await?;
    ensure!(
        token.status.success(),
        "No credentials for pushing to GitHub; authenticate gh for github.com and refresh"
    );
    let header = authorization(&token.stdout)?;
    let dest = format!("https://github.com/{}.git", api.repo);
    let spec = format!("{}:refs/heads/{}", remote::oid(local)?, checkout.branch);
    ensure!(
        remote::assigned(checkout).await? == local,
        "Session branch changed before publication; refresh before creating a PR"
    );
    let mut cmd = isolated_git(tmp.path());
    cmd.env("GIT_OBJECT_DIRECTORY", objects)
        .env("ASTYNOMUX_PUSH_AUTH", header)
        .args([
            "--config-env=http.https://github.com/.extraHeader=ASTYNOMUX_PUSH_AUTH",
            "push",
            "--no-verify",
            "--no-follow-tags",
            "--recurse-submodules=no",
            "--",
            &dest,
            &spec,
        ]);
    let output = run(&mut cmd)
        .await
        .context("Push outcome unknown; refresh before trying again")?;
    ensure!(
        output.status.success(),
        "GitHub push was not confirmed: {}. Refresh and check branch protection, token write access and remote changes; no force-push was attempted",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn serializes_one_basic_credential_and_rejects_header_injection() {
        assert_eq!(
            authorization(b"abc\n").unwrap(),
            "Authorization: Basic eC1hY2Nlc3MtdG9rZW46YWJj"
        );
        assert_eq!(
            authorization(b"a\r\n").unwrap(),
            "Authorization: Basic eC1hY2Nlc3MtdG9rZW46YQ=="
        );
        assert!(authorization(b"token\r\nX-Header: value").is_err());
        assert!(authorization(b"\n").is_err());
    }
}
