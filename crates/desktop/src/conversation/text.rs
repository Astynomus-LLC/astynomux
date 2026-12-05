use std::{
    cell::OnceCell,
    io::{self, Write},
};

use gpui::SharedString;
use serde_json::Value;

/// Preview only the first few lines/bytes. In particular a tool's arguments may
/// contain a complete file; don't pretty-print that whole file just to show a card.
struct Prefix {
    bytes: Vec<u8>,
    remaining_bytes: usize,
    remaining_lines: usize,
}

impl Prefix {
    fn new(bytes: usize, lines: usize) -> Self {
        Self {
            bytes: Vec::new(),
            remaining_bytes: bytes,
            remaining_lines: lines,
        }
    }

    fn finish(mut self, shortened: bool) -> Preview {
        // A byte boundary may bisect a scalar in a string value. The original text
        // (or the JSON serializer output) is UTF-8, so only the tail can be partial.
        if let Err(e) = std::str::from_utf8(&self.bytes) {
            self.bytes.truncate(e.valid_up_to());
        }
        let mut text = String::from_utf8(self.bytes).expect("complete UTF-8 prefix");
        if shortened {
            if text.ends_with('\n') {
                text.pop();
            }
            text.push('…');
        }
        Preview {
            short: text.into(),
            shortened,
            full: OnceCell::new(),
        }
    }
}

impl Write for Prefix {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let mut n = bytes.len().min(self.remaining_bytes);
        if self.remaining_lines == 0 {
            n = 0;
        }
        for (i, b) in bytes[..n].iter().enumerate() {
            if *b == b'\n' {
                self.remaining_lines -= 1;
                if self.remaining_lines == 0 {
                    n = i + 1;
                    break;
                }
            }
        }
        self.bytes.extend_from_slice(&bytes[..n]);
        self.remaining_bytes -= n;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(super) struct Preview {
    short: SharedString,
    pub shortened: bool,
    full: OnceCell<SharedString>,
}

impl Preview {
    pub fn message(text: &str) -> Self {
        let mut prefix = Prefix::new(8192, 48);
        let shortened = prefix.write_all(text.as_bytes()).is_err();
        prefix.finish(shortened)
    }

    pub fn json(value: &Value) -> Self {
        let mut prefix = Prefix::new(512, 6);
        // A serde_json::Value is already valid JSON. Our sink is the only source
        // of errors; reaching its bound interrupts serialization immediately.
        let shortened = serde_json::to_writer(&mut prefix, value).is_err();
        prefix.finish(shortened)
    }

    pub fn display(&self, expanded: bool, full: impl FnOnce() -> String) -> SharedString {
        if expanded && self.shortened {
            self.full.get_or_init(|| full().into()).clone()
        } else {
            self.short.clone()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncation_never_splits_a_character_or_loses_the_full_value() {
        let source = format!("{}🌲end", "a".repeat(8191));
        let block = Preview::message(&source);
        assert!(block.shortened);
        assert_eq!(block.short.as_ref(), format!("{}…", "a".repeat(8191)));
        assert_eq!(block.display(true, || source.clone()).as_ref(), source);
    }

    #[test]
    fn short_and_expanded_arguments_preserve_json() {
        let value = serde_json::json!({"file": "a\nquoted\"", "content": "界".repeat(300)});
        let block = Preview::json(&value);
        let encoded = serde_json::to_string_pretty(&value).unwrap();
        assert!(block.shortened);
        let expanded = block.display(true, || encoded);
        assert_eq!(
            serde_json::from_str::<Value>(expanded.as_ref()).unwrap(),
            value
        );
        let null = Preview::json(&Value::Null);
        assert!(!null.shortened);
        assert_eq!(null.short.as_ref(), "null");
    }
}
