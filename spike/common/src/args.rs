//! Minimal command line parsing (no clap: the spec asks for few crates).
//!
//! Grammar: `tool <command> [--flag] [--key value] [--key=value]`.
//! A `--key` followed by a token that does not start with `--` takes it as
//! its value, so values that themselves start with `--` (browser arguments)
//! must use the `--key=value` form.

use std::str::FromStr;

#[derive(Debug, Clone, Default)]
pub struct Args {
    pub command: Option<String>,
    pub positional: Vec<String>,
    opts: Vec<(String, Option<String>)>,
}

impl Args {
    pub fn from_env() -> Self {
        Self::parse(std::env::args().skip(1))
    }

    pub fn parse<I: IntoIterator<Item = String>>(items: I) -> Self {
        let mut out = Args::default();
        let mut iter = items.into_iter().peekable();
        while let Some(item) = iter.next() {
            if let Some(rest) = item.strip_prefix("--") {
                if let Some((k, v)) = rest.split_once('=') {
                    out.opts.push((k.to_string(), Some(v.to_string())));
                } else {
                    let value = match iter.peek() {
                        Some(next) if !next.starts_with("--") => iter.next(),
                        _ => None,
                    };
                    out.opts.push((rest.to_string(), value));
                }
            } else if out.command.is_none() && out.opts.is_empty() {
                out.command = Some(item);
            } else {
                out.positional.push(item);
            }
        }
        out
    }

    /// True if `--key` was given (with or without a value).
    pub fn flag(&self, key: &str) -> bool {
        self.opts.iter().any(|(k, _)| k == key)
    }

    /// Last value given for `--key`.
    pub fn value(&self, key: &str) -> Option<&str> {
        self.opts.iter().rev().find(|(k, _)| k == key).and_then(|(_, v)| v.as_deref())
    }

    /// All values given for a repeated `--key`.
    pub fn values(&self, key: &str) -> Vec<&str> {
        self.opts.iter().filter(|(k, _)| k == key).filter_map(|(_, v)| v.as_deref()).collect()
    }

    pub fn get<T: FromStr>(&self, key: &str, default: T) -> T {
        self.value(key).and_then(|v| v.parse().ok()).unwrap_or(default)
    }

    pub fn string(&self, key: &str, default: &str) -> String {
        self.value(key).unwrap_or(default).to_string()
    }

    pub fn cmd(&self) -> &str {
        self.command.as_deref().unwrap_or("")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> Args {
        Args::parse(s.split_whitespace().map(String::from))
    }

    #[test]
    fn parses_command_flags_and_values() {
        let a = p("play --song 123 --hidden --minutes=65 --label x");
        assert_eq!(a.cmd(), "play");
        assert_eq!(a.value("song"), Some("123"));
        assert!(a.flag("hidden"));
        assert_eq!(a.value("hidden"), None);
        assert_eq!(a.get("minutes", 0u32), 65);
        assert_eq!(a.string("label", "?"), "x");
        assert_eq!(a.string("missing", "d"), "d");
    }

    #[test]
    fn equals_form_allows_dash_values() {
        let a = Args::parse(vec!["memexp".to_string(), "--browser-args=--disable-gpu --in-process-gpu".to_string()]);
        assert_eq!(a.value("browser-args"), Some("--disable-gpu --in-process-gpu"));
    }

    #[test]
    fn repeated_values() {
        let a = p("x --arg a --arg b");
        assert_eq!(a.values("arg"), vec!["a", "b"]);
        assert_eq!(a.value("arg"), Some("b"));
    }
}
