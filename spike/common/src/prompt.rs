//! Interactive prompts. Some Phase 0 checks need a human (is the EQ audible,
//! did the deep link open the album). Set `TEMPO_SPIKE_NONINTERACTIVE=1` to
//! skip them; skipped answers are recorded as `null`, never guessed.

use std::io::{BufRead, Write};

pub fn interactive() -> bool {
    std::env::var_os("TEMPO_SPIKE_NONINTERACTIVE").is_none()
}

/// Print a question and read one line. `None` when non-interactive or on EOF.
pub fn ask(question: &str) -> Option<String> {
    if !interactive() {
        println!("[non-interactive] skipped: {question}");
        return None;
    }
    print!("\n>>> {question} ");
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    match std::io::stdin().lock().read_line(&mut line) {
        Ok(0) | Err(_) => None,
        Ok(_) => Some(line.trim().to_string()),
    }
}

/// Ask a yes/no question. `s` (skip), empty input or non-interactive => `None`.
pub fn yes_no(question: &str) -> Option<bool> {
    loop {
        let answer = ask(&format!("{question} [y/n/s=skip]"))?;
        match answer.to_ascii_lowercase().as_str() {
            "y" | "yes" | "j" | "ja" => return Some(true),
            "n" | "no" | "nein" => return Some(false),
            "s" | "skip" | "" => return None,
            _ => println!("please answer y, n or s"),
        }
    }
}

/// Wait for Enter (no-op when non-interactive).
pub fn pause(message: &str) {
    let _ = ask(&format!("{message} (press Enter)"));
}
