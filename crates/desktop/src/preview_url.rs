use std::{
    borrow::Cow,
    cell::Cell,
    net::{Ipv4Addr, Ipv6Addr},
};

use anyhow::{Context, Result, ensure};
use astynomux_client::{Grid, Row};
use url::{Host, Url};

fn after_http_scheme(input: &str) -> Option<&str> {
    let (scheme, rest) = input.split_once("://")?;
    (scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")).then_some(rest)
}

fn authority(rest: &str) -> &str {
    rest.split(['/', '?', '#']).next().unwrap_or_default()
}

// Check the spelling, not DNS or WHATWG's permissive numeric-host normalization.
// Bind addresses (0.0.0.0, [::]) aren't destinations; don't guess a replacement.
fn literal_loopback(authority: &str) -> bool {
    if let Some(rest) = authority.strip_prefix('[') {
        return rest
            .split_once(']')
            .is_some_and(|(host, _)| host.parse::<Ipv6Addr>().is_ok_and(|ip| ip.is_loopback()));
    }
    let host = authority.split(':').next().unwrap_or_default();
    host.eq_ignore_ascii_case("localhost")
        || host.parse::<Ipv4Addr>().is_ok_and(|ip| ip.is_loopback())
}

pub(super) fn parse_address(input: &str) -> Result<Url> {
    let input = input.trim_matches(' ');
    ensure!(
        !input.chars().any(|c| c.is_control() || c.is_whitespace()) && !input.contains('\\'),
        "An address cannot contain whitespace, controls or backslashes"
    );
    let rest = after_http_scheme(input);
    let authority = authority(rest.unwrap_or(input));
    ensure!(!authority.is_empty(), "An address needs a host");
    ensure!(
        !authority.contains('@'),
        "Credentials are not allowed in an address"
    );
    ensure!(
        !authority.contains('%') && !authority.ends_with(':'),
        "Use a literal host and a valid port"
    );
    let absolute = if rest.is_some() {
        Cow::Borrowed(input)
    } else {
        ensure!(
            literal_loopback(authority),
            "Use http://, https:// or a loopback address"
        );
        Cow::Owned(format!("http://{input}"))
    };

    let violation = Cell::new(None);
    let record = |v| violation.set(Some(v));
    let url = Url::options()
        .syntax_violation_callback(Some(&record))
        .parse(&absolute)
        .context("Invalid HTTP(S) address")?;
    if let Some(reason) = violation.get() {
        anyhow::bail!("Invalid HTTP(S) address: {reason}");
    }
    if matches!(url.host(), Some(Host::Ipv4(_))) {
        ensure!(
            authority
                .split(':')
                .next()
                .unwrap_or_default()
                .parse::<Ipv4Addr>()
                .is_ok(),
            "Use dotted-decimal IPv4 notation"
        );
    }
    Ok(url)
}

fn announcement(line: &str) -> Option<Url> {
    let line = line.trim_matches(' ');
    let local = line
        .strip_prefix('➜')
        .or_else(|| line.strip_prefix('-'))
        .map_or(line, |s| s.trim_start_matches(' '));
    let target = local
        .strip_prefix("Local: ")
        .or_else(|| line.strip_prefix("Listening on "))
        .or_else(|| line.strip_prefix("Server listening on "))?
        .trim_start_matches(' ');
    let rest = after_http_scheme(target)?;
    if !literal_loopback(authority(rest)) {
        return None;
    }
    // Parse the whole remainder. Don't drop a suffix, follow OSC 8 metadata,
    // or extract the URL token from a command, sentence or quoted string.
    parse_address(target).ok()
}

const HISTORY_ROWS: usize = 128;
const MAX_LINE_BYTES: usize = 4096;

fn plain_cells(row: &Row) -> bool {
    // Protocol style bits: wide spacer, hidden text and leading wide spacer.
    // Do not interpret non-visible cells or silently omit combining marks.
    row.marks.is_empty()
        && !row
            .styles
            .iter()
            .any(|r| r.style.flags & (64 | 256 | 1024) != 0)
}

pub(super) fn announced_url(grid: &Grid) -> Option<Url> {
    let history = grid.history.len();
    let row = |i: usize| -> &Row {
        if i < history {
            &grid.history[i]
        } else {
            &grid.screen[i - history]
        }
    };
    let first = history.saturating_sub(HISTORY_ROWS);
    let first_is_partial = if first == 0 {
        grid.history_start != 0 // predecessor may have been evicted
    } else {
        row(first - 1).wrapped
    };
    let mut end = history + grid.screen.len();
    let mut scratch = String::new();
    'lines: while end > first {
        let last = end - 1;
        let mut start = last;
        while start > first && row(start - 1).wrapped {
            start -= 1;
        }
        end = start;
        if row(last).wrapped || (start == first && first_is_partial) {
            continue;
        }
        if start == last {
            let row = row(start);
            if row.chars.len() <= MAX_LINE_BYTES
                && let Some(url) = announcement(&row.chars)
                && plain_cells(row)
            {
                return Some(url);
            }
            continue;
        }
        scratch.clear();
        for i in start..=last {
            let row = row(i);
            if row.chars.len() > MAX_LINE_BYTES - scratch.len() || !plain_cells(row) {
                continue 'lines;
            }
            scratch.push_str(&row.chars);
            if row.wrapped {
                // Sparse rows omit trailing spaces. Restore them at seams so
                // `localhost:51  ` + `73` cannot become a different port.
                let pad = usize::from(grid.cols) - row.chars.chars().count();
                if pad > MAX_LINE_BYTES - scratch.len() {
                    continue 'lines;
                }
                scratch.extend(std::iter::repeat_n(' ', pad));
            }
        }
        if let Some(url) = announcement(&scratch) {
            return Some(url);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(chars: &str) -> Row {
        Row {
            chars: chars.to_owned(),
            ..Row::default()
        }
    }

    fn grid(cols: u16, screen: Vec<Row>) -> Grid {
        Grid {
            generation: 1,
            cols,
            rows: screen.len() as u16,
            revision: 1,
            history_start: 0,
            history: Default::default(),
            screen,
            cursor: (0, 0),
            cursor_visible: true,
            bracketed_paste: false,
            keyboard_flags: 0,
            placements: vec![],
            images: Default::default(),
        }
    }

    #[test]
    fn typed_addresses_keep_paths_queries_and_fragments() {
        for (input, expected) in [
            (
                " HTTPS://example.com:8443/a?b=c#d ",
                "https://example.com:8443/a?b=c#d",
            ),
            ("localhost:5173/a%20b", "http://localhost:5173/a%20b"),
            (
                "127.42.0.1/?go=https://example.org",
                "http://127.42.0.1/?go=https://example.org",
            ),
            ("[::1]:8080/path", "http://[::1]:8080/path"),
            ("http://192.0.2.1", "http://192.0.2.1/"),
        ] {
            assert_eq!(parse_address(input).unwrap().as_str(), expected);
        }
    }

    #[test]
    fn typed_addresses_do_not_guess_or_fix_up_ambiguous_input() {
        for input in [
            "",
            "example.com:80",
            "some search",
            "//localhost:3000",
            "0.0.0.0:80",
            "[::]:80",
            "localhost.evil:80",
            "javascript:alert(1)",
            "file:///etc/passwd",
            "ftp://localhost",
            "https:example.com",
            "http:///localhost",
            "http://localhost:",
            "http://localhost:65536",
            "https://user:pw@localhost",
            "http://@localhost",
            "localhost:80@evil.com",
            "http://%6cocalhost",
            "http://127.1",
            "http://0177.0.0.1",
            "http://2130706433",
            "http://localhost\\@evil.com",
            "http://local\thost",
            "http://localhost/\n",
            "http://localhost/a b",
            "http://localhost/%oops",
            "http://localhost/\u{7f}",
        ] {
            assert!(parse_address(input).is_err(), "{input:?}");
        }
    }

    #[test]
    fn newest_recognized_announcement_wins_across_screen_and_history() {
        let mut grid = grid(
            80,
            vec![
                row("  - Local:        https://[::1]:3001/app?q=a#b"),
                row("$ "),
            ],
        );
        grid.history.extend([
            row("Listening on http://127.0.0.1:3000/"),
            row("  ➜  Local:   http://localhost:5173/"),
        ]);
        assert_eq!(
            announced_url(&grid).unwrap().as_str(),
            "https://[::1]:3001/app?q=a#b"
        );
        grid.screen[0] = row("- Network: http://192.168.1.10:3001/");
        assert_eq!(
            announced_url(&grid).unwrap().as_str(),
            "http://localhost:5173/"
        );
        grid.history.pop_back();
        assert_eq!(
            announced_url(&grid).unwrap().as_str(),
            "http://127.0.0.1:3000/"
        );
    }

    #[test]
    fn unrelated_or_ambiguous_terminal_content_is_not_a_destination() {
        for text in [
            "http://localhost:8000",
            "see Local: http://localhost:8000/",
            "$ curl http://localhost:8000",
            "echo 'Listening on http://localhost:8000'",
            "➜ curl http://localhost:5173/",
            "Listening on 127.0.0.1:3000",
            "Local: http://localhost.example.com",
            "Local: http://localhost@remote.example/",
            "Listening on http://0.0.0.0:3000/",
            "Listening on http://[::]:3000/",
            "Local: http://localhost:3000/ and more text",
            "Local: file://localhost/tmp",
            "Local: http://127.1:8080/",
        ] {
            assert!(
                announced_url(&grid(80, vec![row(text)])).is_none(),
                "{text}"
            );
        }
        let linked = serde_json::from_str(r#"{"chars":"Local: click here","links":[{"start":7,"end":17,"id":"1","uri":"http://localhost:3000/"}]}"#).unwrap();
        let hidden = serde_json::from_str(r#"{"chars":"Local: http://localhost:3000/","styles":[{"start":0,"end":6,"flags":256}]}"#).unwrap();
        assert!(announced_url(&grid(80, vec![linked, hidden])).is_none());
    }

    #[test]
    fn soft_wraps_join_across_history_without_inventing_or_truncating_a_target() {
        let mut grid = grid(16, vec![row("calhost:5173/ok")]);
        grid.history.push_back(Row {
            wrapped: true,
            ..row("Local: http://lo")
        });
        assert_eq!(
            announced_url(&grid).unwrap().as_str(),
            "http://localhost:5173/ok"
        );
        grid.screen[0].wrapped = true; // no next row yet
        assert!(announced_url(&grid).is_none());
        grid.screen[0].wrapped = false;
        grid.history[0].chars.pop(); // one omitted space at the wrap seam
        grid.screen[0] = row("ocalhost:5173/ok");
        assert!(announced_url(&grid).is_none());
    }

    #[test]
    fn incomplete_logical_lines_are_never_parsed_at_the_lookback_boundary() {
        let mut grid = grid(80, vec![row("ready")]);
        grid.history.push_back(row("Local: http://localhost:1234"));
        grid.history
            .extend((0..HISTORY_ROWS).map(|_| Row::default()));
        assert!(announced_url(&grid).is_none());
        grid.history[1] = row("Local: http://localhost:4321");
        assert_eq!(
            announced_url(&grid).unwrap().as_str(),
            "http://localhost:4321/"
        );
        grid.history[0] = Row {
            wrapped: true,
            ..row("echo")
        };
        assert!(announced_url(&grid).is_none());
        grid.history.pop_front();
        grid.history_start = 1; // even the predecessor's wrap flag is gone
        assert!(announced_url(&grid).is_none());
    }

    #[test]
    fn oversize_target_is_skipped_intact_in_favor_of_earlier_announcement() {
        let older = row("Local: http://localhost:8080/old");
        let mut long = row("Local: http://localhost:8080/");
        long.chars
            .extend(std::iter::repeat_n('x', MAX_LINE_BYTES - long.chars.len()));
        long.wrapped = true;
        let grid = grid(MAX_LINE_BYTES as u16, vec![older, long, row("more")]);
        assert_eq!(
            announced_url(&grid).unwrap().as_str(),
            "http://localhost:8080/old"
        );
    }
}
