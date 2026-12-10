//! Where and how spikes write their evidence.
//!
//! * `results/<name>.json` + `results/<name>.md`: shareable, no personal data.
//! * `results/private/...`: raw responses, artwork, UIA dumps. Git-ignored.
//!
//! The directory is `$TEMPO_SPIKE_RESULTS` or `./results`.

use std::{
    fs, io,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

use serde_json::Value;

pub fn results_dir() -> PathBuf {
    let dir = std::env::var_os("TEMPO_SPIKE_RESULTS").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("results"));
    let _ = fs::create_dir_all(&dir);
    dir
}

pub fn private_dir() -> PathBuf {
    let dir = results_dir().join("private");
    let _ = fs::create_dir_all(&dir);
    dir
}

pub fn write_json(name: &str, value: &Value) -> io::Result<PathBuf> {
    let path = results_dir().join(format!("{name}.json"));
    let text = serde_json::to_string_pretty(value).map_err(io::Error::other)?;
    fs::write(&path, text)?;
    println!("wrote {}", path.display());
    Ok(path)
}

pub fn write_md(name: &str, markdown: &str) -> io::Result<PathBuf> {
    let path = results_dir().join(format!("{name}.md"));
    fs::write(&path, markdown)?;
    println!("wrote {}", path.display());
    Ok(path)
}

pub fn write_private(rel: &str, bytes: &[u8]) -> io::Result<PathBuf> {
    let path = private_dir().join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&path, bytes)?;
    Ok(path)
}

pub fn read_json(name: &str) -> Option<Value> {
    let text = fs::read_to_string(results_dir().join(format!("{name}.json"))).ok()?;
    serde_json::from_str(&text).ok()
}

pub fn unix_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// `YYYY-MM-DDTHH:MM:SSZ` for a unix timestamp (UTC).
pub fn iso_utc(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rem / 3600, (rem / 60) % 60, rem % 60)
}

pub fn now_iso() -> String {
    iso_utc(unix_secs())
}

/// Howard Hinnant's days-from-civil inverse.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Bytes as MiB with one decimal ("Task Manager style").
pub fn mb(bytes: u64) -> String {
    format!("{:.1}", bytes as f64 / 1_048_576.0)
}

pub fn opt_mb(bytes: Option<u64>) -> String {
    bytes.map(mb).unwrap_or_else(|| "n/a".to_string())
}

pub fn mib(bytes: u64) -> f64 {
    (bytes as f64 / 1_048_576.0 * 10.0).round() / 10.0
}

/// Render a GitHub-flavoured markdown table.
pub fn md_table(headers: &[&str], rows: &[Vec<String>]) -> String {
    let mut out = String::new();
    out.push('|');
    for h in headers {
        out.push_str(&format!(" {h} |"));
    }
    out.push_str("\n|");
    for _ in headers {
        out.push_str(" --- |");
    }
    out.push('\n');
    for row in rows {
        out.push('|');
        for cell in row {
            out.push_str(&format!(" {} |", cell.replace('|', "\\|").replace('\n', " ")));
        }
        out.push('\n');
    }
    out
}

/// "yes" / "no" / "not tested" for tri-state answers.
pub fn tri(v: Option<bool>) -> &'static str {
    match v {
        Some(true) => "yes",
        Some(false) => "no",
        None => "not tested",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_dates() {
        assert_eq!(iso_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso_utc(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(iso_utc(1_797_119_999), "2026-12-12T23:59:59Z");
    }

    #[test]
    fn table() {
        let t = md_table(&["a", "b"], &[vec!["1".into(), "x|y".into()]]);
        assert_eq!(t, "| a | b |\n| --- | --- |\n| 1 | x\\|y |\n");
    }

    #[test]
    fn megabytes() {
        assert_eq!(mb(1_048_576), "1.0");
        assert_eq!(opt_mb(None), "n/a");
    }
}
