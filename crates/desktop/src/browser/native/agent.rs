use std::{
    borrow::Cow,
    sync::{Arc, Mutex},
};

use anyhow::{Context as _, Result, anyhow, ensure};
use astynomux_client::browser_tools::Command;
use serde_json::{Value, json};
use tokio::sync::oneshot;
use url::{Host, Origin, Url};
use wry::{PageLoadEvent, WebView};

mod snapshot;

type Reply = oneshot::Sender<Result<Value>>;

pub(super) struct Page {
    origin: Origin,
    state: Mutex<State>,
}

// Started is the native content commit/load event, not the submission of a request.
// A Finished event alone (e.g. from a cancelled load) cannot release the fence.
enum Phase {
    Requested,
    Loading,
    Ready,
    Fragment(Url), // same-document requests need not produce any load events
}

struct State {
    phase: Phase,
    serial: u64,
    pending: Option<Reply>,
}

impl State {
    fn change(&mut self, phase: Phase) -> Phase {
        if let Some(reply) = self.pending.take() {
            let _ = reply.send(Err(anyhow!("Preview document changed; read again")));
        }
        std::mem::replace(&mut self.phase, phase)
    }

    fn loaded(&mut self, event: PageLoadEvent) {
        match event {
            PageLoadEvent::Started => {
                self.change(Phase::Loading);
            }
            PageLoadEvent::Finished if matches!(self.phase, Phase::Loading) => {
                self.change(Phase::Ready);
            }
            PageLoadEvent::Finished => {}
        }
    }

    fn ready(&mut self, live: &Url) -> bool {
        if matches!(&self.phase, Phase::Fragment(target) if target == live) {
            self.phase = Phase::Ready;
        }
        matches!(self.phase, Phase::Ready)
    }

    fn start_read(&mut self, live: &Url, reply: Reply) -> Option<u64> {
        if !self.ready(live) {
            let _ = reply.send(Err(anyhow!("Requested preview document not ready")));
            return None;
        }
        if self.pending.as_ref().is_some_and(|old| !old.is_closed()) {
            let _ = reply.send(Err(anyhow!("Preview read in progress")));
            return None;
        }
        // A timed-out or revoked reader can leave a WebKit callback outstanding.
        // Its serial must not block, or complete, the next reader's request.
        self.pending = Some(reply);
        self.serial = self.serial.wrapping_add(1);
        Some(self.serial)
    }
}

fn destination(origin: &Origin, target: &str) -> Result<Url> {
    ensure!(
        target.len() <= snapshot::URL_BYTES,
        "Navigation target too long"
    );
    ensure!(
        !target.chars().any(char::is_whitespace),
        "Whitespace in navigation target"
    );
    let absolute = if target.starts_with('/') && !target.starts_with("//") {
        Cow::Owned(format!("{}{target}", origin.ascii_serialization()))
    } else {
        ensure!(
            target.split_once("://").is_some_and(|(scheme, _)| {
                scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")
            }),
            "Use a root-relative path or an absolute HTTP(S) URL"
        );
        Cow::Borrowed(target)
    };
    let url = crate::preview_url::parse_address(&absolute)
        .ok()
        .context("Invalid navigation target")?;
    ensure!(
        super::is_web_url(&url) && url.origin() == *origin,
        "Target outside the shared origin"
    );
    ensure!(
        url.as_str().len() <= snapshot::URL_BYTES,
        "Navigation target too long"
    );
    Ok(url)
}

impl Page {
    pub(super) fn for_url(url: &Url) -> Option<Arc<Self>> {
        let local = match url.host() {
            Some(Host::Domain("localhost")) => true,
            Some(Host::Ipv4(ip)) => ip.is_loopback(),
            Some(Host::Ipv6(ip)) => ip.is_loopback(),
            _ => false,
        };
        if !local || !super::is_web_url(url) {
            return None;
        }
        Some(Arc::new(Self {
            origin: url.origin(),
            state: Mutex::new(State {
                phase: Phase::Requested,
                serial: 0,
                pending: None,
            }),
        }))
    }

    pub(super) fn load_event(&self, event: PageLoadEvent) {
        self.state.lock().unwrap().loaded(event);
    }

    fn live(&self, view: &WebView) -> Result<Url> {
        let url = Url::parse(&view.url()?).context("Preview has no active URL")?;
        ensure!(
            super::is_web_url(&url) && url.origin() == self.origin,
            "Local preview not ready"
        );
        Ok(url)
    }

    // Never hold the lock across a call into the native view. Some handlers are reentrant.
    fn request(&self, phase: Phase, action: impl FnOnce() -> wry::Result<()>) -> Result<()> {
        let previous = self.state.lock().unwrap().change(phase);
        if let Err(error) = action() {
            self.state.lock().unwrap().phase = previous;
            return Err(error.into());
        }
        Ok(())
    }

    pub(super) fn request_reload(&self, view: &WebView) -> Result<()> {
        self.request(Phase::Requested, || view.reload())
    }

    fn navigate(&self, view: &WebView, live: &Url, target: Option<&str>) -> Result<Value> {
        // Even if a fragment change was cancelled/intercepted, it must not lock out navigation.
        ensure!(
            matches!(
                self.state.lock().unwrap().phase,
                Phase::Ready | Phase::Fragment(_)
            ),
            "Preview is loading; try again"
        );
        if let Some(target) = target {
            let url = destination(&self.origin, target)?;
            if url == *live {
                self.request_reload(view)?;
            } else {
                let phase = if url[..url::Position::AfterQuery] == live[..url::Position::AfterQuery]
                {
                    Phase::Fragment(url.clone())
                } else {
                    Phase::Requested
                };
                self.request(phase, || view.load_url(url.as_str()))?;
            }
        } else {
            self.request_reload(view)?;
        }
        Ok(json!({"accepted": true}))
    }

    pub(super) fn command(self: &Arc<Self>, view: &WebView, command: Command, reply: Reply) {
        let live = match self.live(view) {
            Ok(url) => url,
            Err(error) => {
                let _ = reply.send(Err(error));
                return;
            }
        };
        let target = match command {
            Command::Read => {
                self.read(view, live, reply);
                return;
            }
            Command::Navigate { target } => Some(target),
            Command::Reload => None,
        };
        let _ = reply.send(self.navigate(view, &live, target.as_deref()));
    }

    fn read(self: &Arc<Self>, view: &WebView, live: Url, reply: Reply) {
        let Some(serial) = self.state.lock().unwrap().start_read(&live, reply) else {
            return;
        };
        let weak = Arc::downgrade(self);
        let result = view.evaluate_script_with_callback(&snapshot::SCRIPT, move |raw| {
            if let Some(page) = weak.upgrade() {
                page.complete(serial, || snapshot::validate(&raw, &live));
            }
        });
        if let Err(error) = result {
            self.complete(serial, || Err(error.into()));
        }
    }

    fn complete(&self, serial: u64, result: impl FnOnce() -> Result<Value>) {
        let mut state = self.state.lock().unwrap();
        if state.serial == serial
            && let Some(reply) = state.pending.take()
            && !reply.is_closed()
        {
            let _ = reply.send(result());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sharing_and_navigation_do_not_resolve_aliases_or_ambiguous_addresses() {
        let live = Url::parse("http://127.0.0.1:4100/start").unwrap();
        let origin = live.origin();
        for target in ["/test?q=a#b", "http://127.0.0.1:4100/test?q=a#b"] {
            assert_eq!(
                destination(&origin, target).unwrap().as_str(),
                "http://127.0.0.1:4100/test?q=a#b"
            );
        }
        for target in [
            "//127.0.0.1:4100/x",
            "/\\other.test",
            "/x\n",
            "../x",
            "data:text/html,test",
            "http://localhost:4100/",
            "http://127.0.0.1/",
            "http://127.1:4100/",
            "http://2130706433:4100/",
            "http://@127.0.0.1:4100/",
            "https://127.0.0.1:4100/",
            "http://%31%32%37.0.0.1:4100/",
        ] {
            assert!(destination(&origin, target).is_err(), "{target:?}");
        }
        for address in [
            "http://localhost/",
            "https://[::1]:3300/",
            "http://127.1.2.3/",
        ] {
            assert!(Page::for_url(&Url::parse(address).unwrap()).is_some());
        }
        for address in [
            "http://0.0.0.0/",
            "http://[::]/",
            "http://foo.localhost/",
            "https://localhost.example/",
            "http://user@localhost/",
        ] {
            assert!(Page::for_url(&Url::parse(address).unwrap()).is_none());
        }
    }

    #[test]
    fn late_callbacks_cannot_complete_reads_of_another_document() {
        let first = Url::parse("http://localhost/a").unwrap();
        let page = Page::for_url(&first).unwrap();
        let mut state = page.state.lock().unwrap();
        state.loaded(PageLoadEvent::Finished);
        assert!(!state.ready(&first));
        state.loaded(PageLoadEvent::Started);
        state.loaded(PageLoadEvent::Finished);
        assert!(state.ready(&first));
        let (reply, mut response) = oneshot::channel();
        state.pending = Some(reply);
        let fragment = first.join("#b").unwrap();
        state.change(Phase::Fragment(fragment.clone()));
        assert!(response.try_recv().unwrap().is_err());
        assert!(!state.ready(&first));
        assert!(state.ready(&fragment));
        let (reply, mut response) = oneshot::channel();
        state.pending = Some(reply);
        state.serial = 2;
        drop(state);
        page.complete(1, || panic!("Stale snapshot was processed"));
        page.complete(2, || Ok(Value::Bool(true)));
        assert_eq!(response.try_recv().unwrap().unwrap(), Value::Bool(true));
    }

    #[test]
    fn an_abandoned_read_does_not_block_the_next_grant_on_the_same_document() {
        let url = Url::parse("http://localhost/").unwrap();
        let page = Page::for_url(&url).unwrap();
        page.load_event(PageLoadEvent::Started);
        page.load_event(PageLoadEvent::Finished);
        let start = |reply| page.state.lock().unwrap().start_read(&url, reply).unwrap();
        let (tx, old) = oneshot::channel();
        let first = start(tx);
        drop(old);
        let (tx, mut current) = oneshot::channel();
        let second = start(tx);
        page.complete(first, || Ok(json!("old grant")));
        page.complete(second, || Ok(json!("new grant")));
        assert_eq!(current.try_recv().unwrap().unwrap(), "new grant");
    }
}
