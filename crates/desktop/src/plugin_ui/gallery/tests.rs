use std::{
    fs,
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    sync::{Arc, Mutex, atomic::AtomicBool},
    thread,
};

use gpui::TestAppContext;
use serde_json::{Value, json};
use ureq::{Body, http::Response};

use super::github::{Entry, Github, Kind};
use crate::plugin_ui::validation_interaction::{click, live_window, until};

// Loopback only; the installer and GPUI window are real. Public availability
// isn't an invariant of an offline test suite.
const PREFIX: &str = "https://api.github.com/";
const DEFAULT: &str = include_str!("../../../../plugins/src/window_config/default.json");

fn repository(name: &str) -> Value {
    json!({"full_name": name, "private": false, "download_url": "https://example.invalid/ignored"})
}
fn search(items: Vec<Value>, total: usize) -> Response<Body> {
    Response::new(
        Body::builder().data(
            json!({
                "incomplete_results": false, "total_count": total, "items": items
            })
            .to_string(),
        ),
    )
}
fn layout() -> String {
    DEFAULT.replace("\"top\"", "\"bottom\"")
}

#[gpui::test]
fn opening_lists_topics_and_install_switches_the_real_window_layout(cx: &mut TestAppContext) {
    let profile = tempfile::tempdir().unwrap();
    let (shell, cx) = live_window(cx, profile.path());
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = server.local_addr().unwrap();
    let get_log = Arc::new(Mutex::new(Vec::new()));
    let requests = get_log.clone();
    let publisher = thread::spawn(move || {
        for stream in server.incoming().take(4) {
            let mut stream = stream.unwrap();
            let mut headers = BufReader::new(&stream).lines().map(Result::unwrap);
            let first = headers.next().unwrap();
            assert!(first.starts_with("GET /") && first.ends_with(" HTTP/1.1"));
            let path = first.split_whitespace().nth(1).unwrap();
            let headers: Vec<_> = headers.take_while(|h| !h.is_empty()).collect();
            let body = match path {
                "/search/repositories?q=topic%3Aastynomux-layout%20is%3Apublic%20fork%3Atrue&per_page=100&page=1" => {
                    search(vec![repository("community/bottom-tabs")], 1)
                        .body_mut()
                        .read_to_string()
                        .unwrap()
                }
                "/search/repositories?q=topic%3Aastynomux-mod%20is%3Apublic%20fork%3Atrue&per_page=100&page=1" => {
                    search(vec![repository("community/checklist")], 1)
                        .body_mut()
                        .read_to_string()
                        .unwrap()
                }
                "/repos/community/bottom-tabs/contents/layouts/bottom-tabs.json" => layout(),
                "/repos/community/checklist/contents/mods/checklist.js" => {
                    "api.commands.register('one', 'Checklist', () => 1);".into()
                }
                _ => panic!("unexpected request: {first}"),
            };
            requests.lock().unwrap().push((first, headers));
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    let agent = ureq::Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .build()
        .new_agent();
    let github = Github::fixture(move |url, accept| {
        let path = url.strip_prefix(PREFIX).unwrap();
        Ok(agent
            .get(format!("http://{origin}/{path}"))
            .header("accept", accept)
            .call()?)
    });
    until(cx, "initial layout", |cx| {
        cx.update(|_, cx| {
            shell
                .read(cx)
                .plugins
                .snapshot
                .window
                .names
                .iter()
                .any(|name| name == "default")
        })
    });
    let before = cx.debug_bounds("workspace-tabs").unwrap();
    cx.update(|w, cx| {
        shell.update(cx, |this, cx| {
            this.show_settings(w, cx);
            this.plugins.manager.as_mut().unwrap().gallery.github = github;
        })
    });
    cx.run_until_parked();
    click(cx, "settings-section:Plugins");
    assert!(get_log.lock().unwrap().is_empty());
    click(cx, "open-gallery");
    until(cx, "gallery lists layout and mod", |cx| {
        cx.debug_bounds("gallery-install:1").is_some()
    });
    assert_eq!(
        get_log.lock().unwrap().len(),
        2,
        "browsing must not fetch asset contents"
    );
    click(cx, "gallery-install:0");
    until(
        cx,
        "worker installed and activated downloaded layout",
        |cx| cx.update(|_, cx| shell.read(cx).plugins.snapshot.window.active == "bottom-tabs"),
    );
    assert_eq!(
        fs::read_to_string(profile.path().join("layouts/bottom-tabs.json")).unwrap(),
        layout()
    );
    click(cx, "gallery-install:1");
    until(cx, "downloaded mod discovered but not enabled", |cx| {
        cx.update(|_, cx| {
            shell
                .read(cx)
                .plugins
                .snapshot
                .plugins
                .get("mod:checklist")
                .is_some_and(|p| !p.enabled && !p.loaded)
        })
    });
    click(cx, "close-gallery");
    cx.simulate_keystrokes("escape");
    assert!(cx.debug_bounds("workspace-tabs").unwrap().top() > before.top());
    publisher.join().unwrap();
    let requests = get_log.lock().unwrap();
    assert_eq!(
        requests.len(),
        4,
        "closing, applying and repainting make no network requests"
    );
    for (_, headers) in &requests[2..] {
        assert!(
            headers
                .iter()
                .any(|h| h.eq_ignore_ascii_case("accept: application/vnd.github.raw+json"))
        );
    }
}

#[test]
fn paginates_both_topics_keeps_nonportable_names_visible_and_downloads_only_fixed_paths() {
    let github = Github::fixture(|url, _| {
        Ok(match url.strip_prefix(PREFIX).unwrap() {
            s if s.contains("astynomux-layout") && s.ends_with("page=1") => {
                let mut repos: Vec<_> = (0..98)
                    .map(|i| repository(&format!("owner/theme-{i}")))
                    .collect();
                repos.push(repository("owner/Old_Project"));
                repos.push(json!({"full_name": "owner/hidden", "private": true}));
                search(repos, 102)
            }
            s if s.contains("astynomux-layout") && s.ends_with("page=2") => search(
                vec![repository("owner/second"), repository("owner/theme-0")],
                102,
            ),
            s if s.contains("astynomux-mod") && s.ends_with("page=1") => search(
                vec![repository("owner/second"), repository("owner/../elsewhere")],
                2,
            ),
            "repos/owner/second/contents/mods/second.js" => {
                Response::new(Body::builder().data("// mod"))
            }
            _ => panic!("unexpected request: {url}"),
        })
    });
    let index = github.search(&AtomicBool::new(false));
    assert_eq!(
        index
            .entries
            .iter()
            .filter(|e| e.repo == "owner/theme-0")
            .count(),
        1
    );
    assert!(!index.entries.iter().any(|e| e.repo == "owner/hidden"));
    let unavailable = index
        .entries
        .iter()
        .find(|e| e.repo == "owner/Old_Project")
        .unwrap();
    assert!(!unavailable.installable());
    assert!(github.stage(unavailable).is_err());
    assert!(index.warnings.iter().any(|w| w.contains("malformed")));
    assert_eq!(
        index
            .entries
            .iter()
            .filter(|e| e.repo == "owner/second")
            .count(),
        2
    );
    let item = index.entries.iter().find(|e| e.kind == Kind::Mod).unwrap();
    let (path, staging) = github.stage(item).unwrap();
    assert_eq!(path, staging.path().join("mods/second.js"));
    assert_eq!(fs::read(path).unwrap(), b"// mod");
}

#[test]
fn refuses_redirects_oversize_streams_and_path_injection_before_import() {
    let item = Entry {
        kind: Kind::Layout,
        repo: "example/theme".into(),
    };
    let redirect = Github::fixture(|_, _| {
        Ok(Response::builder()
            .status(302)
            .header("location", "https://example.invalid/not-github")
            .body(Body::builder().data("redirect"))?)
    });
    assert!(format!("{:#}", redirect.stage(&item).unwrap_err()).contains("302"));
    let oversized =
        Github::fixture(|_, _| Ok(Response::new(Body::builder().reader(std::io::repeat(0)))));
    assert!(oversized.stage(&item).is_err());
    let offline = Github::fixture(|_, _| panic!("unsafe names must never reach the transport"));
    for repo in [
        ".. /ok",
        "../ok",
        "org/../../bad",
        "org/%2fhome",
        "org/con",
        "https://other/path",
        "org\\host/name",
    ] {
        assert!(
            offline
                .stage(&Entry {
                    kind: Kind::Mod,
                    repo: repo.into()
                })
                .is_err()
        );
    }
}

#[test]
fn failure_in_one_topic_does_not_hide_other_topic_or_masquerade_as_empty_gallery() {
    let github = Github::fixture(|url, _| {
        Ok(if url.contains("astynomux-layout") {
            Response::builder()
                .status(403)
                .body(Body::builder().data("rate limited"))?
        } else {
            search(vec![repository("org/notes")], 1)
        })
    });
    let index = github.search(&AtomicBool::new(false));
    assert!(
        index
            .warnings
            .iter()
            .any(|s| s.contains("astynomux-layout") && s.contains("rate limit"))
    );
    assert_eq!(index.entries[0].repo, "org/notes");
}
