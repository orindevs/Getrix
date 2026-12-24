//! `dm-cli`: Getrix local API client, with legacy direct-engine commands.
//!
//! `get <url>` downloads (resuming automatically when a `.part` sidecar
//! exists); `resume <url>` requires resumable state. Progress renders to
//! stderr; the final summary goes to stdout. Exit codes: 0 success,
//! 1 download failed/cancelled, 2 usage error / nothing to resume.
//! Interrupting (Ctrl-C / kill) is safe: bytes are written before the
//! sidecar records them, so the next run resumes cleanly.

mod ftp_get;
mod ftp_resume;
mod local_api;
mod offline_export;
mod site_capture;

use dm_engine::{
    probe::{probe, probe_client_with_proxy_guarded, url_needs_ssrf_guard},
    start, DownloadOptions, EngineError, Progress, Running, Sidecar,
};
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

const USAGE: &str = "usage: dm-cli <command> [options]\n\
                     \n\
                     commands:\n\
                     \x20 add <url-or-magnet> [--dest DIR] [--queue ID]\n\
                     \x20 list | pause <id> | resume <id> | remove <id> [--delete-file]\n\
                     \x20 status [id] | queues | limits [--global BYTES_PER_SECOND] | version\n\
                     \x20 get <url> [--dest DIR] [--connections N] [--speed-limit KBPS] [--overwrite]\n\
                     \x20 resume <url> [--dest DIR] [--connections N] [--speed-limit KBPS]\n\
                     \x20 site-capture --confirm-network <url> <absolute-output-file> (experimental)\n\
                     \x20 ftp-get --confirm-plaintext --server-ip IP --max-bytes N <url> <absolute-output-file> (experimental)\n\
                     \x20 ftp-resume --confirm-plaintext --confirm-partial --server-ip IP --max-bytes N <url> <absolute-partial> (experimental Unix only)\n\
                     \x20 offline-export <absolute-capture-file> <absolute-existing-output-directory> (experimental)\n\
                     \x20 --version\n";

#[derive(Debug, Default)]
struct Args {
    url: Option<String>,
    dest: Option<PathBuf>,
    connections: Option<usize>,
    speed_limit_kbps: Option<u64>,
    overwrite: bool,
}

fn parse_args(argv: &[String]) -> Result<Args, String> {
    // A28: strict parsing — duplicate flags and flag-like values are
    // usage errors, `--` ends option parsing, ranges validated.
    let mut a = Args::default();
    let mut i = 0;
    let mut positional_only = false;
    while i < argv.len() {
        let arg = argv[i].as_str();
        if positional_only {
            if a.url.is_some() {
                return Err(format!("unexpected argument: {arg}"));
            }
            a.url = Some(arg.to_owned());
            i += 1;
            continue;
        }
        let take_value = |i: &mut usize, flag: &str| -> Result<String, String> {
            *i += 1;
            let value = argv
                .get(*i)
                .cloned()
                .ok_or_else(|| format!("missing value for {flag}"))?;
            if value.starts_with("--") {
                return Err(format!("missing value for {flag} (got {value})"));
            }
            Ok(value)
        };
        match arg {
            "--" => positional_only = true,
            "--dest" => {
                if a.dest.is_some() {
                    return Err("duplicate option: --dest".into());
                }
                a.dest = Some(PathBuf::from(take_value(&mut i, arg)?));
            }
            "--connections" => {
                if a.connections.is_some() {
                    return Err("duplicate option: --connections".into());
                }
                let v = take_value(&mut i, arg)?;
                let n: usize = v
                    .parse()
                    .map_err(|_| format!("invalid --connections: {v}"))?;
                if !(1..=32).contains(&n) {
                    return Err(format!("--connections must be 1..=32: {v}"));
                }
                a.connections = Some(n);
            }
            "--speed-limit" => {
                if a.speed_limit_kbps.is_some() {
                    return Err("duplicate option: --speed-limit".into());
                }
                let v = take_value(&mut i, arg)?;
                let n: u64 = v
                    .parse()
                    .map_err(|_| format!("invalid --speed-limit: {v}"))?;
                // Checked conversion to bytes/sec happens here so a
                // huge value is a usage error, never an overflow.
                if n.checked_mul(1024).is_none() || n > 1_000_000_000 {
                    return Err(format!("--speed-limit out of range (KB/s): {v}"));
                }
                a.speed_limit_kbps = Some(n);
            }
            "--overwrite" => {
                if a.overwrite {
                    return Err("duplicate option: --overwrite".into());
                }
                a.overwrite = true;
            }
            other if other.starts_with("--") => return Err(format!("unknown option: {other}")),
            other => {
                if a.url.is_some() {
                    return Err(format!("unexpected argument: {other}"));
                }
                a.url = Some(other.to_owned());
            }
        }
        i += 1;
    }
    Ok(a)
}

fn human_bytes(n: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    let mut v = n as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{n} {}", UNITS[u])
    } else {
        format!("{v:.1} {}", UNITS[u])
    }
}

fn human_bps(bps: f64) -> String {
    let bps = if bps.is_finite() && bps > 0.0 {
        bps
    } else {
        0.0
    };
    format!("{}/s", human_bytes(bps as u64))
}

fn human_eta(secs: f64) -> String {
    let secs = if secs.is_finite() && secs > 0.0 {
        secs
    } else {
        0.0
    };
    let s = secs as u64;
    if s < 60 {
        format!("{s}s")
    } else if s < 3600 {
        format!("{}m{:02}s", s / 60, s % 60)
    } else {
        format!("{}h{:02}m", s / 3600, (s % 3600) / 60)
    }
}

fn render_progress(p: &Progress) {
    let mut err = std::io::stderr().lock();
    match p.fraction() {
        Some(frac) => {
            // A28: clamp — frac > 1 (or NaN) must not underflow.
            let frac = if frac.is_finite() {
                frac.clamp(0.0, 1.0)
            } else {
                0.0
            };
            let width = 32usize;
            let filled = ((frac * width as f64).round() as usize).min(width);
            let bar: String = "█".repeat(filled) + &"░".repeat(width - filled);
            let eta = p.eta_secs.map(human_eta).unwrap_or_else(|| "--".into());
            let _ = write!(
                err,
                "\r[{bar}] {:>5.1}%  {}  {}/s  ETA {}",
                frac * 100.0,
                human_bytes(p.downloaded),
                human_bps(p.speed_bps),
                eta
            );
        }
        None => {
            let _ = write!(
                err,
                "\r{} downloaded  {}/s",
                human_bytes(p.downloaded),
                human_bps(p.speed_bps)
            );
        }
    }
    let _ = err.flush();
}

fn build_opts(args: &Args) -> DownloadOptions {
    DownloadOptions {
        connections: args.connections.unwrap_or(4),
        speed_limit_bps: args.speed_limit_kbps.unwrap_or(0).saturating_mul(1024),
        dest_dir: args.dest.clone().unwrap_or_else(|| PathBuf::from(".")),
        overwrite: args.overwrite,
        ..DownloadOptions::default()
    }
}

fn run_download(
    url: &str,
    opts: DownloadOptions,
) -> Result<dm_engine::DownloadOutcome, EngineError> {
    let mut running: Running = start(url, opts)?;
    let mut last_render = std::time::Instant::now();
    loop {
        if let Some(p) = running.handle.latest_progress() {
            if last_render.elapsed() >= Duration::from_millis(100) {
                render_progress(&p);
                last_render = std::time::Instant::now();
            }
        }
        match running.try_wait() {
            Some(result) => {
                eprintln!();
                return result;
            }
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    }
}

fn report_error(e: &EngineError) {
    let dm = e.to_dm_error();
    eprintln!("error [{}]: {}", dm.code, dm.message);
    if let Some(hint) = &dm.hint {
        eprintln!("hint: {hint}");
    }
    if matches!(e, EngineError::Cancelled) {
        eprintln!("state saved; rerun to resume");
    }
}

fn cmd_get(args: Args) -> ExitCode {
    let url = args.url.clone().unwrap_or_default();
    let opts = build_opts(&args);
    match run_download(&url, opts) {
        Ok(out) => {
            println!(
                "saved to {} ({} bytes, {})",
                out.path.display(),
                out.total_bytes,
                if out.ranged {
                    "ranged"
                } else {
                    "single-stream"
                }
            );
            ExitCode::from(0)
        }
        Err(e) => {
            report_error(&e);
            ExitCode::from(1)
        }
    }
}

fn cmd_resume(args: Args) -> ExitCode {
    let url = args.url.clone().unwrap_or_default();
    let dest_dir = args.dest.clone().unwrap_or_else(|| PathBuf::from("."));
    // A28: if the URL-derived name already has resumable state, skip
    // the network probe entirely.
    {
        let name = dm_engine::util::sanitize_filename(&dm_engine::util::filename_from_url(&url));
        let mut part_os = dest_dir.join(&name).into_os_string();
        part_os.push(".part");
        if Sidecar::load(&PathBuf::from(part_os)).is_some() {
            let opts = build_opts(&args);
            return match run_download(&url, opts) {
                Ok(out) => {
                    println!(
                        "resumed and saved to {} ({} bytes)",
                        out.path.display(),
                        out.total_bytes
                    );
                    ExitCode::from(0)
                }
                Err(e) => {
                    report_error(&e);
                    ExitCode::from(1)
                }
            };
        }
    }
    // Derive the same file name the engine will use, then look for state.
    let client = match probe_client_with_proxy_guarded(None, url_needs_ssrf_guard(&url)) {
        Ok(c) => c,
        Err(e) => {
            report_error(&e);
            return ExitCode::from(1);
        }
    };
    let probed = match probe(&url, &client) {
        Ok(p) => p,
        Err(e) => {
            report_error(&e);
            return ExitCode::from(1);
        }
    };
    let raw_name = probed
        .filename_hint
        .clone()
        .unwrap_or_else(|| dm_engine::util::filename_from_url(&probed.final_url));
    let filename = dm_engine::util::sanitize_filename(&raw_name);
    let mut part_os = dest_dir.join(&filename).into_os_string();
    part_os.push(".part");
    let part = PathBuf::from(part_os);
    if Sidecar::load(&part).is_none() {
        eprintln!(
            "error: nothing to resume for {url} in {}",
            dest_dir.display()
        );
        eprintln!("hint: start the download with `dm-cli get <url>` first");
        return ExitCode::from(2);
    }
    let opts = build_opts(&args);
    match run_download(&url, opts) {
        Ok(out) => {
            println!(
                "resumed and saved to {} ({} bytes)",
                out.path.display(),
                out.total_bytes
            );
            ExitCode::from(0)
        }
        Err(e) => {
            report_error(&e);
            ExitCode::from(1)
        }
    }
}

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    match argv.first().map(String::as_str) {
        Some("--version") | Some("-V") => {
            println!("dm-cli {} (Getrix)", dm_core::VERSION);
            ExitCode::from(0)
        }
        Some("site-capture") => site_capture::run(&argv[1..]),
        Some("ftp-get") => ftp_get::run(&argv[1..]),
        Some("ftp-resume") => ftp_resume::run(&argv[1..]),
        Some("offline-export") => offline_export::run(&argv[1..]),
        Some("add" | "list" | "pause" | "remove" | "status" | "queues" | "limits" | "version") => {
            local_api::run(&argv)
        }
        Some("resume")
            if !argv.get(1).is_some_and(|v| {
                let lower = v.to_ascii_lowercase();
                lower.starts_with("http://")
                    || lower.starts_with("https://")
                    || lower.starts_with("magnet:")
                    || lower.starts_with("ftp://")
            }) =>
        {
            local_api::run(&argv)
        }
        Some("get") | Some("resume") => {
            let cmd = argv[0].as_str();
            let args = match parse_args(&argv[1..]) {
                Ok(a) => a,
                Err(msg) => {
                    eprintln!("dm-cli: {msg}");
                    eprint!("{USAGE}");
                    return ExitCode::from(2);
                }
            };
            if args.url.is_none() {
                eprintln!("dm-cli: missing <url>");
                eprint!("{USAGE}");
                return ExitCode::from(2);
            }
            // A28: get/resume <url> is http/https only; magnet/ftp
            // must not fall through to the engine or the id path.
            {
                let lower = args.url.as_deref().unwrap_or_default().to_ascii_lowercase();
                if !(lower.starts_with("http://") || lower.starts_with("https://")) {
                    eprintln!("dm-cli: {cmd} takes an http/https URL (use `add` for magnet links)");
                    return ExitCode::from(2);
                }
            }
            if cmd == "get" {
                cmd_get(args)
            } else {
                cmd_resume(args)
            }
        }
        _ => {
            eprint!("{USAGE}");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn speed_limit_overflow_is_usage_error() {
        assert!(parse_args(&argv(&[
            "https://example.com/f",
            "--speed-limit",
            "18446744073709551615"
        ]))
        .is_err());
        assert!(parse_args(&argv(&["https://example.com/f", "--speed-limit", "1024"])).is_ok());
    }

    #[test]
    fn duplicate_flags_and_flag_values_rejected() {
        assert!(parse_args(&argv(&[
            "https://example.com/f",
            "--dest",
            "/tmp/a",
            "--dest",
            "/tmp/b"
        ]))
        .is_err());
        assert!(parse_args(&argv(&["https://example.com/f", "--dest", "--overwrite"])).is_err());
        assert!(parse_args(&argv(&["https://example.com/f", "--connections", "0"])).is_err());
        assert!(parse_args(&argv(&["https://example.com/f", "--connections", "999"])).is_err());
        // `--` separator: a URL that looks like a flag is positional.
        let args = parse_args(&argv(&["--", "--weird"])).unwrap();
        assert_eq!(args.url.as_deref(), Some("--weird"));
    }

    #[test]
    fn progress_over_100_percent_does_not_panic() {
        // render_progress writes to stderr; just prove no panic.
        let p = Progress {
            downloaded: 150,
            total: Some(100),
            speed_bps: -1.0,
            eta_secs: Some(f64::NAN),
        };
        render_progress(&p);
    }
}
