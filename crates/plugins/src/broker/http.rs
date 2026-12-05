use super::IO_BYTES;
use anyhow::{Result, anyhow, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeMap, io::Read, time::Instant};
use ureq::http::{HeaderName, HeaderValue, Request};
use url::Url;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Call {
    method: String,
    url: String,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    body: Option<String>,
}

pub(super) fn request(input: Value, deadline: Instant) -> Result<Value> {
    let call: Call = serde_json::from_value(input).map_err(|_| anyhow!("invalid HTTP request"))?;
    ensure!(call.url.len() <= 8192, "URL too long");
    let url = Url::parse(&call.url).map_err(|_| anyhow!("invalid URL"))?;
    ensure!(
        matches!(url.scheme(), "http" | "https") && url.host().is_some(),
        "HTTP(S) URL required"
    );
    ensure!(
        url.username().is_empty() && url.password().is_none() && url.fragment().is_none(),
        "URL credentials and fragments not supported"
    );
    ensure!(
        matches!(
            call.method.as_str(),
            "GET" | "HEAD" | "OPTIONS" | "POST" | "PUT" | "PATCH" | "DELETE"
        ),
        "unsupported HTTP method"
    );
    if let Some(body) = &call.body {
        ensure!(
            matches!(call.method.as_str(), "POST" | "PUT" | "PATCH"),
            "method does not accept a body"
        );
        ensure!(body.len() <= IO_BYTES, "HTTP body too large");
    }
    ensure!(call.headers.len() <= 32, "too many HTTP headers");
    let mut request = Request::builder()
        .method(call.method.as_str())
        .uri(url.as_str());
    let headers = request
        .headers_mut()
        .ok_or_else(|| anyhow!("invalid request URL"))?;
    let mut bytes = 0;
    for (name, value) in call.headers {
        bytes += name.len() + value.len();
        ensure!(bytes <= 16 * 1024, "HTTP headers too large");
        let name = HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| anyhow!("invalid HTTP header name"))?;
        ensure!(
            !name.as_str().starts_with("proxy-")
                && !matches!(
                    name.as_str(),
                    "host"
                        | "content-length"
                        | "transfer-encoding"
                        | "connection"
                        | "upgrade"
                        | "te"
                        | "trailer"
                        | "expect"
                        | "cookie"
                        | "keep-alive"
                ),
            "reserved HTTP header"
        );
        let value =
            HeaderValue::from_str(&value).map_err(|_| anyhow!("invalid HTTP header value"))?;
        ensure!(
            headers.insert(name, value).is_none(),
            "duplicate HTTP header"
        );
    }
    let timeout = deadline
        .checked_duration_since(Instant::now())
        .ok_or_else(|| anyhow!("HTTP deadline expired"))?;
    // A fresh agent is intentional: no cookie jar, authorization state or
    // connections are shared across requests. Override any *_PROXY default.
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .provider(ureq::tls::TlsProvider::Rustls)
                .root_certs(ureq::tls::RootCerts::WebPki)
                .build(),
        )
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_global(Some(timeout))
        .max_response_header_size(16 * 1024)
        .build()
        .into();
    let response = match call.body {
        Some(body) => agent.run(request.body(body)?),
        None => agent.run(request.body(())?),
    }
    .map_err(|_| anyhow!("HTTP request failed or timed out"))?;
    let status = response.status().as_u16();
    let mut bytes = Vec::new();
    response
        .into_body()
        .into_reader()
        .take(IO_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| anyhow!("HTTP response failed or timed out"))?;
    ensure!(bytes.len() <= IO_BYTES, "HTTP response too large");
    let body = String::from_utf8(bytes).map_err(|_| anyhow!("HTTP response is not UTF-8 text"))?;
    Ok(json!({"status": status, "body": body}))
}
