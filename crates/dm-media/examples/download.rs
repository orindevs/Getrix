//! Spike D progress streamer:
//! `cargo run -p dm-media --example download -- <url> <output-path>`
//! Spawns yt-dlp with a JSON `--progress-template`, reads stdout lines,
//! and parses each with `dm_media::parse_progress_line` (docs/06 section 6).

use std::env;
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};

const TEMPLATE: &str = r#"{"downloaded_bytes":%(progress.downloaded_bytes)j,"total_bytes":%(progress.total_bytes)j,"speed":%(progress.speed)j,"eta_seconds":%(progress.eta)j,"fragment_index":%(progress.fragment_index)j,"fragment_count":%(progress.fragment_count)j}"#;

fn main() {
    let mut args = env::args().skip(1);
    let (Some(url), Some(output)) = (args.next(), args.next()) else {
        eprintln!("usage: download <url> <output-path>");
        std::process::exit(2);
    };
    let ytdlp = env::var("YT_DLP").unwrap_or_else(|_| "yt-dlp".into());
    let mut child = Command::new(&ytdlp)
        .args([
            "--newline",
            "--progress-template",
            TEMPLATE,
            "-o",
            &output,
            &url,
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn yt-dlp");
    let stdout = child.stdout.take().expect("stdout");
    let mut parsed = 0usize;
    let mut total = 0usize;
    let mut last = None;
    for line in BufReader::new(stdout).lines() {
        let line = line.expect("read line");
        total += 1;
        if let Some(p) = dm_media::parse_progress_line(&line) {
            parsed += 1;
            last = Some(p);
        }
    }
    let status = child.wait().expect("wait yt-dlp");
    println!("exit: {status}");
    println!("lines: {total}, parsed progress: {parsed}");
    if let Some(p) = &last {
        println!("last progress: {}", serde_json::to_string(p).unwrap());
    }
    if !status.success() {
        std::process::exit(1);
    }
}
