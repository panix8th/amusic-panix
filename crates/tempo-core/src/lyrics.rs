//! Lyrics: LRC parsing (synced) and plain text.
//!
//! LRC lines look like `[01:23.45] text`. A line may carry several time tags,
//! `[offset:+250]` shifts every line, metadata tags (`[ar:...]`) are ignored,
//! and enhanced LRC word stamps (`<01:23.45>`) are removed from the text.

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub ms: u64,
    pub text: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Lyrics {
    pub lines: Vec<Line>,
    /// True when every line has a time stamp (karaoke-style display).
    pub synced: bool,
    /// The source marked the track as instrumental.
    pub instrumental: bool,
}

impl Lyrics {
    pub fn is_empty(&self) -> bool {
        self.lines.iter().all(|l| l.text.trim().is_empty())
    }

    /// Plain (unsynced) lyrics, one entry per line.
    pub fn plain(text: &str) -> Lyrics {
        let lines = text.lines().map(|l| Line { ms: 0, text: l.trim().to_string() }).collect::<Vec<_>>();
        Lyrics { lines: trim_blank_edges(lines), synced: false, instrumental: false }
    }

    /// Parse LRC text. Falls back to plain lyrics if no line has a time tag.
    pub fn parse_lrc(text: &str) -> Lyrics {
        let mut offset_ms: i64 = 0;
        let mut lines = Vec::new();
        let mut any_timed = false;
        for raw in text.lines() {
            let mut rest = raw.trim();
            let mut stamps = Vec::new();
            while let Some(after) = rest.strip_prefix('[') {
                let Some(end) = after.find(']') else { break };
                let tag = &after[..end];
                if let Some(ms) = parse_stamp(tag) {
                    stamps.push(ms);
                } else if let Some(v) = tag.strip_prefix("offset:") {
                    offset_ms = v.trim().parse::<i64>().unwrap_or(0);
                }
                rest = after[end + 1..].trim_start();
            }
            if stamps.is_empty() {
                continue;
            }
            any_timed = true;
            let text = strip_word_stamps(rest);
            for ms in stamps {
                lines.push(Line { ms, text: text.clone() });
            }
        }
        if !any_timed {
            return Lyrics::plain(text);
        }
        // A positive offset shows lyrics earlier.
        for l in &mut lines {
            l.ms = (l.ms as i64 - offset_ms).max(0) as u64;
        }
        lines.sort_by_key(|l| l.ms);
        Lyrics { lines, synced: true, instrumental: false }
    }

    /// Index of the line that is current at `ms` (synced lyrics only).
    pub fn index_at(&self, ms: u64) -> Option<usize> {
        if !self.synced || self.lines.is_empty() {
            return None;
        }
        let n = self.lines.partition_point(|l| l.ms <= ms);
        n.checked_sub(1)
    }
}

fn trim_blank_edges(mut lines: Vec<Line>) -> Vec<Line> {
    while lines.last().is_some_and(|l| l.text.is_empty()) {
        lines.pop();
    }
    let lead = lines.iter().take_while(|l| l.text.is_empty()).count();
    lines.drain(..lead);
    lines
}

/// `mm:ss`, `mm:ss.x`, `mm:ss.xx`, `mm:ss.xxx` or `mm:ss:xx` to milliseconds.
fn parse_stamp(tag: &str) -> Option<u64> {
    let (min, rest) = tag.split_once(':')?;
    let min: u64 = min.trim().parse().ok()?;
    let (sec, frac) = match rest.find(['.', ':']) {
        Some(i) => (&rest[..i], &rest[i + 1..]),
        None => (rest, ""),
    };
    if sec.is_empty() || !sec.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let sec: u64 = sec.parse().ok()?;
    if sec >= 60 {
        return None;
    }
    let frac_ms = if frac.is_empty() {
        0
    } else {
        if !frac.bytes().all(|b| b.is_ascii_digit()) || frac.len() > 3 {
            return None;
        }
        let v: u64 = frac.parse().ok()?;
        match frac.len() {
            1 => v * 100,
            2 => v * 10,
            _ => v,
        }
    };
    Some(min * 60_000 + sec * 1000 + frac_ms)
}

fn strip_word_stamps(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('<') {
        let Some(len) = rest[start..].find('>') else { break };
        let inner = &rest[start + 1..start + len];
        out.push_str(&rest[..start]);
        if parse_stamp(inner).is_none() {
            out.push_str(&rest[start..=start + len]);
        }
        rest = &rest[start + len + 1..];
    }
    out.push_str(rest);
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_synced_lines() {
        let l =
            Lyrics::parse_lrc("[ar:Someone]\n[ti:Song]\n[00:01.50] First\n[00:03.20]Second line\n[01:02.345] Third\n");
        assert!(l.synced);
        assert_eq!(
            l.lines,
            vec![
                Line { ms: 1500, text: "First".into() },
                Line { ms: 3200, text: "Second line".into() },
                Line { ms: 62_345, text: "Third".into() },
            ]
        );
    }

    #[test]
    fn repeated_stamps_offset_and_blank_lines() {
        let l = Lyrics::parse_lrc("[offset:+500]\n[00:10.00][00:30.00] Chorus\n[00:20.00]\n[00:05] Verse");
        let got: Vec<(u64, &str)> = l.lines.iter().map(|x| (x.ms, x.text.as_str())).collect();
        assert_eq!(got, vec![(4500, "Verse"), (9500, "Chorus"), (19_500, ""), (29_500, "Chorus")]);
    }

    #[test]
    fn strips_enhanced_word_stamps() {
        let l = Lyrics::parse_lrc("[00:01.00] <00:01.00>Hello <00:01.50>world <b>");
        assert_eq!(l.lines[0].text, "Hello world <b>");
    }

    #[test]
    fn plain_fallback_and_index() {
        let p = Lyrics::parse_lrc("Line one\n\nLine two\n");
        assert!(!p.synced);
        assert_eq!(p.lines.len(), 3);
        assert_eq!(p.index_at(10), None);

        let s = Lyrics::parse_lrc("[00:01.00]a\n[00:02.00]b\n[00:03.00]c");
        assert_eq!(s.index_at(0), None);
        assert_eq!(s.index_at(1000), Some(0));
        assert_eq!(s.index_at(2500), Some(1));
        assert_eq!(s.index_at(99_000), Some(2));
    }

    #[test]
    fn rejects_bad_stamps() {
        assert_eq!(parse_stamp("ar:Someone"), None);
        assert_eq!(parse_stamp("00:61.00"), None);
        assert_eq!(parse_stamp("1:02:03"), Some(62_030));
        assert_eq!(parse_stamp("00:02.5"), Some(2_500));
    }
}
