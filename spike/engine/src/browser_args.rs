//! WebView2 browser-argument experiments for the engine (pure logic, so it
//! is unit-tested on any platform).
//!
//! Phase 0 tries each switch on its own and keeps only those that lower the
//! engine's memory without breaking DRM playback (spec).

// Only the Windows build runs the experiments; tests run everywhere.
#![cfg_attr(not(windows), allow(dead_code))]

pub struct Experiment {
    pub name: &'static str,
    pub args: &'static str,
    pub note: &'static str,
    /// Can break things that a single short run with a warm profile does not
    /// reveal. Never combined automatically.
    pub risky: bool,
}

pub const EXPERIMENTS: &[Experiment] = &[
    Experiment {
        name: "disable-gpu",
        args: "--disable-gpu",
        note: "the engine renders nothing; a GPU process may still start for software compositing",
        risky: false,
    },
    Experiment {
        name: "disable-gpu-swrast",
        args: "--disable-gpu --disable-software-rasterizer",
        note: "also disables the software GPU fallback",
        risky: false,
    },
    Experiment {
        name: "in-process-gpu",
        args: "--in-process-gpu",
        note: "runs the GPU thread inside the browser process (one process fewer)",
        risky: false,
    },
    Experiment {
        name: "audio-in-process",
        args: "--disable-features=AudioServiceOutOfProcess",
        note: "audio service inside the browser process; an audio crash then takes the browser down",
        risky: false,
    },
    Experiment {
        name: "no-spare-renderer",
        args: "--disable-features=SpareRendererForSitePerProcess",
        note: "no pre-started spare renderer",
        risky: false,
    },
    Experiment {
        name: "renderer-limit-1",
        args: "--renderer-process-limit=1",
        note: "the engine has exactly one page",
        risky: false,
    },
    Experiment {
        name: "low-end-device",
        args: "--enable-low-end-device-mode",
        note: "Chromium's low-memory mode (smaller caches, less GPU memory)",
        risky: false,
    },
    Experiment {
        name: "no-site-isolation-trials",
        args: "--disable-site-isolation-trials",
        note: "only matters if MusicKit creates cross-site frames",
        risky: false,
    },
    Experiment {
        name: "no-background-networking",
        args: "--disable-background-networking",
        note: "fewer background requests",
        risky: false,
    },
    Experiment {
        name: "no-component-update",
        args: "--disable-component-update",
        note: "the Widevine CDM is delivered by the component updater; a profile that already has it hides breakage",
        risky: true,
    },
    Experiment {
        name: "no-hw-media-keys",
        args: "--disable-features=HardwareMediaKeyHandling",
        note: "also removes WebView2's own media session (see the smtc scenario)",
        risky: false,
    },
    Experiment {
        name: "no-ms-extras",
        args: "--disable-features=msSmartScreenProtection,msWebOOUI,msPdfOOUI",
        note: "Edge-specific features the engine does not need (names unverified; harmless if unknown)",
        risky: false,
    },
    Experiment {
        name: "jitless",
        args: "--js-flags=--jitless",
        note: "V8 without JIT: less code memory, slower JS, no WebAssembly",
        risky: false,
    },
];

/// Merge several argument strings into one. Chromium keeps only the last
/// value of a repeated switch, so `--disable-features` and
/// `--enable-features` lists are combined into one switch each and other
/// switches are de-duplicated. (`--js-flags` values are not merged; only one
/// experiment uses it.)
pub fn merge(parts: &[&str]) -> String {
    let mut plain: Vec<String> = Vec::new();
    let mut disable: Vec<String> = Vec::new();
    let mut enable: Vec<String> = Vec::new();
    let push_list = |list: &mut Vec<String>, items: &str| {
        for item in items.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            if !list.iter().any(|x| x == item) {
                list.push(item.to_string());
            }
        }
    };
    for part in parts {
        for token in part.split_whitespace() {
            if let Some(items) = token.strip_prefix("--disable-features=") {
                push_list(&mut disable, items);
            } else if let Some(items) = token.strip_prefix("--enable-features=") {
                push_list(&mut enable, items);
            } else if !plain.iter().any(|p| p == token) {
                plain.push(token.to_string());
            }
        }
    }
    if !disable.is_empty() {
        plain.push(format!("--disable-features={}", disable.join(",")));
    }
    if !enable.is_empty() {
        plain.push(format!("--enable-features={}", enable.join(",")));
    }
    plain.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_feature_lists_into_one_switch() {
        let merged = merge(&[
            "--disable-gpu",
            "--disable-features=A,B",
            "--disable-gpu --disable-features=B,C",
            "--enable-features=X",
        ]);
        assert_eq!(merged, "--disable-gpu --disable-features=A,B,C --enable-features=X");
    }

    #[test]
    fn empty_parts_give_empty_string() {
        assert_eq!(merge(&["", "  "]), "");
    }

    #[test]
    fn experiment_names_are_unique() {
        for (i, a) in EXPERIMENTS.iter().enumerate() {
            assert!(EXPERIMENTS[i + 1..].iter().all(|b| b.name != a.name), "{}", a.name);
            assert!(!a.args.is_empty());
        }
    }
}
