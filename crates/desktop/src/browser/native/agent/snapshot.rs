use std::sync::LazyLock;

use anyhow::{Context as _, Result, ensure};
use serde_json::Value;
use url::Url;

// Text limits are UTF-16 code units (DOM strings), never half a surrogate pair.
const TEXT: usize = 8192;
const TITLE: usize = 256;
const LABEL: usize = 128;
const LINKS: usize = 16;
const LINK_URL: usize = 2048;
pub(super) const URL_BYTES: usize = 8192;
const MAX_WIDTH: u64 = 65_535;

// No caller-provided script, selector, or interpolation. Run once against the top document;
// do not install anything on window, register handlers, or touch form/accessibility values.
pub(super) static SCRIPT: LazyLock<String> = LazyLock::new(|| {
    format!("{READ}({TEXT},{TITLE},{LABEL},{LINKS},{LINK_URL},{URL_BYTES},{MAX_WIDTH})")
});

const READ: &str = r#"((maxText, maxTitle, maxLabel, maxLinks, maxLinkUrl, maxUrl, maxWidth) => {
    if (window !== window.top || document.readyState !== 'complete' || !document.body ||
        location.href.length > maxUrl || window.innerWidth < 1 || window.innerWidth > maxWidth) return null;
    let truncated = false;
    function clip(s, limit) {
        if (s.length > limit) {
            truncated = true;
            const last = s.charCodeAt(limit - 1);
            s = s.slice(0, limit - (last >= 0xD800 && last <= 0xDBFF ? 1 : 0));
        }
        // In Unicode regex mode a valid surrogate pair is a single non-surrogate scalar.
        return s.replace(/[\uD800-\uDFFF]/gu, '\uFFFD');
    }
    const omit = 'input,textarea,select,datalist,iframe,frame,object,embed,template,script,style,noscript';
    let remainingNodes = 4096;
    function rendered(root, limit) {
        let out = '', full = false;
        function add(s) {
            const room = limit - out.length;
            full = s.length > room;
            out += clip(s, room);
        }
        function line() { if (out && !out.endsWith('\n')) add('\n'); }
        function visit(el, depth) {
            if (--remainingNodes < 0 || depth > 64) { truncated = true; return; }
            if (el.matches(omit)) return;
            const style = getComputedStyle(el);
            if (style.display === 'none' || style.contentVisibility === 'hidden' ||
                style.visibility !== 'visible') return;
            // innerText falls back to textContent on an unrendered element. Never use that fallback.
            const box = el.getClientRects().length > 0;
            if (!box && style.display !== 'contents') return;
            const block = el !== root && /^(block|list-item|table-row|flex|grid)$/.test(style.display);
            if (block) line();
            if (full) return;
            if (el.localName === 'br') { add('\n'); return; }
            if (box && el instanceof HTMLElement && !el.querySelector(omit)) {
                add(el.innerText);
            } else {
                // Split only where a wholesale innerText could include control text (e.g. textarea
                // defaults) or frame fallback. Text nodes have no innerText of their own.
                for (let n = el.firstChild; n; n = n.nextSibling) {
                    if (full || remainingNodes <= 0) { truncated = true; break; }
                    if (n.nodeType === 1) visit(n, depth + 1);
                    else if (n.nodeType === 3) {
                        --remainingNodes;
                        const range = document.createRange();
                        range.selectNodeContents(n);
                        if (range.getClientRects().length) {
                            add(/^(normal|nowrap)$/.test(style.whiteSpace) ? n.data.replace(/[ \t\n\r\f]+/g, ' ') : n.data);
                        }
                    } else --remainingNodes;
                }
            }
            if (block && !full) line();
        }
        visit(root, 0);
        return out;
    }
    const text = rendered(document.body, maxText);
    const title = clip(document.title, maxTitle);
    const links = [];
    const candidates = document.links;
    for (let i = 0; i < candidates.length; ++i) {
        if (i >= 512 || remainingNodes <= 0) { truncated = true; break; }
        const a = candidates[i];
        if (!(a instanceof HTMLAnchorElement) || a.closest(omit) || !a.getClientRects().length) continue;
        // Include off-screen rendered links, but not hidden, transparent, or zero-area boxes.
        if (a.checkVisibility && !a.checkVisibility({ checkOpacity: true, checkVisibilityCSS: true })) continue;
        const rect = a.getBoundingClientRect();
        if (!(rect.width > 0 && rect.height > 0) || getComputedStyle(a).visibility !== 'visible') continue;
        if (!a.checkVisibility) {
            let invisible = false;
            for (let p = a; p; p = p.parentElement) {
                if (getComputedStyle(p).opacity === '0') { invisible = true; break; }
            }
            if (invisible) continue;
        }
        let url;
        try { url = new URL(a.href); } catch (_) { continue; }
        if ((url.protocol !== 'http:' && url.protocol !== 'https:') || url.origin !== location.origin ||
            url.username || url.password) continue;
        if (url.href.length > maxLinkUrl) { truncated = true; continue; }
        const label = rendered(a, maxLabel).trim();
        if (!label) continue;
        if (links.length === maxLinks) { truncated = true; break; }
        links.push({label, url: url.href});
    }
    return {url: location.href, title, text, truncated, links, viewport_width: window.innerWidth};
})"#;

fn bounded(value: &Value, units: usize) -> bool {
    value
        .as_str()
        .is_some_and(|s| s.len() <= units || s.encode_utf16().take(units + 1).count() <= units)
}

// Wry serializes the result to JSON. Treat the entire result as page-controlled: reject
// unknown fields too, so a hostile toJSON/prototype cannot smuggle arbitrary data in extras.
pub(super) fn validate(raw: &str, live: &Url) -> Result<Value> {
    ensure!(
        raw.len() <= 192 * 1024,
        "Preview snapshot exceeds size limit"
    );
    let value: Value = serde_json::from_str(raw)
        .ok()
        .context("Preview snapshot unavailable")?;
    let fields = value
        .as_object()
        .context("Requested preview document not ready")?;
    let url = value["url"].as_str().context("Missing preview URL")?;
    ensure!(
        url.len() <= URL_BYTES && url == live.as_str(),
        "Preview URL changed; read again"
    );
    ensure!(
        fields.len() == 6
            && bounded(&value["title"], TITLE)
            && bounded(&value["text"], TEXT)
            && value["truncated"].is_boolean()
            && value["viewport_width"]
                .as_u64()
                .is_some_and(|w| (1..=MAX_WIDTH).contains(&w)),
        "Invalid preview snapshot"
    );
    let links = value["links"].as_array().context("Missing preview links")?;
    ensure!(links.len() <= LINKS, "Too many preview links");
    let origin = live.origin();
    for link in links {
        ensure!(
            link.as_object().is_some_and(|o| o.len() == 2)
                && bounded(&link["label"], LABEL)
                && link["label"].as_str().is_some_and(|s| !s.trim().is_empty()),
            "Invalid preview link label"
        );
        let href = link["url"].as_str().context("Missing preview link URL")?;
        ensure!(
            href.len() <= LINK_URL
                && Url::parse(href).is_ok_and(|u| {
                    u.as_str() == href && super::super::is_web_url(&u) && u.origin() == origin
                }),
            "Invalid preview link URL"
        );
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn page_cannot_expand_the_snapshot_or_substitute_a_different_document_or_link() {
        let live = Url::parse("http://localhost/result").unwrap();
        let mut data = json!({"url": live.as_str(), "title": "", "text": "\u{20000}".repeat(TEXT / 2),
            "links": [{"label": "Details", "url": "http://localhost/details"}], "truncated": true, "viewport_width": 390});
        let valid = |v: &Value| validate(&v.to_string(), &live).is_ok();
        assert!(valid(&data));
        data["text"] = json!("\u{20000}".repeat(TEXT / 2 + 1));
        assert!(!valid(&data));
        data["text"] = json!("ok");
        data["url"] = json!("http://localhost/old");
        assert!(!valid(&data));
        data["url"] = json!(live.as_str());
        data["links"][0]["url"] = json!("http://localhost.example/private");
        assert!(!valid(&data));
        data["links"][0]["url"] = json!("http://localhost/details");
        data["links"][0]["html"] = json!("unexpected");
        assert!(!valid(&data));
    }
}
