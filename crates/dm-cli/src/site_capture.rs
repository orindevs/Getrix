//! Explicit opt-in for the experimental raw site capture pipeline.
//! Not a desktop UI, offline website, or production security boundary.
use dm_grabber::{
    capture_job::capture_site_to_new_file,
    frontier::{Frontier, Limits},
};
use std::{path::PathBuf, process::ExitCode};
use url::Url;

const HELP: &str = "usage: dm-cli site-capture --confirm-network <http(s)-url> <absolute-output-file>\nEXPERIMENTAL: contacts the site, stores raw untrusted content and URLs (including queries), and does not build an offline website. A failed job can leave a partial file. Use a trusted output directory.";

fn parse(args: &[String]) -> Result<(Url, PathBuf, Limits), &'static str> {
    if args.len() != 3 || args[0] != "--confirm-network" {
        return Err(HELP);
    }
    let url = Url::parse(&args[1]).map_err(|_| "Invalid capture URL")?;
    let dest = PathBuf::from(&args[2]);
    if !dest.is_absolute() || dest.file_name().is_none() {
        return Err("Output must be an absolute file path");
    }
    let limits = Limits {
        max_pages: 20,
        max_depth: 2,
        max_bytes: 1024 * 1024,
    };
    Frontier::new(url.clone(), limits).map_err(|_| "Invalid capture URL")?;
    Ok((url, dest, limits))
}

pub fn run(args: &[String]) -> ExitCode {
    let (url, dest, limits) = match parse(args) {
        Ok(value) => value,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::from(2);
        }
    };
    eprintln!("Experimental capture: contacts the site and stores raw untrusted content; a failed job may leave a partial file.");
    match capture_site_to_new_file(url, limits, &dest) {
        Ok(count) => {
            println!("Captured {count} responses into a raw archive.");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("Capture failed: {error}. A partial file may remain.");
            ExitCode::from(1)
        }
    }
}
