//! Spike D probe runner: `cargo run -p dm-media --example probe -- <url>`
//! Uses `$YT_DLP` or `yt-dlp` from PATH. See docs/spikes/D-yt-dlp-probe.md.

use std::env;

fn main() {
    let url = env::args().nth(1).unwrap_or_else(|| {
        eprintln!("usage: probe <url>");
        std::process::exit(2);
    });
    let ytdlp = env::var("YT_DLP").unwrap_or_else(|_| "yt-dlp".into());
    match dm_media::probe_url(std::path::Path::new(&ytdlp), &url) {
        Ok(info) => println!("{}", serde_json::to_string_pretty(&info).unwrap()),
        Err(e) => {
            eprintln!("probe failed: {e}");
            std::process::exit(1);
        }
    }
}
