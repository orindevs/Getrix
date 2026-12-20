//! Offline, text-only export of an experimental raw site capture.
use dm_grabber::offline::export_archive;
use std::{path::PathBuf, process::ExitCode};

const HELP: &str = "usage: dm-cli offline-export <absolute-capture-file> <absolute-existing-output-directory>\nEXPERIMENTAL: produces text-only HTML with links to captured pages; formatting, scripts and media are not preserved. Use trusted paths. Existing files are not overwritten; partial files may remain.";
fn parse(args: &[String]) -> Result<(PathBuf, PathBuf), &'static str> {
    if args.len() != 2 {
        return Err(HELP);
    }
    let archive = PathBuf::from(&args[0]);
    let output = PathBuf::from(&args[1]);
    if !archive.is_absolute() || !output.is_absolute() || archive.file_name().is_none() {
        return Err("Input and output must be absolute paths");
    }
    Ok((archive, output))
}
pub fn run(args: &[String]) -> ExitCode {
    let (source, directory) = match parse(args) {
        Ok(value) => value,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::from(2);
        }
    };
    let result = export_archive(&source, &directory);
    match result {
        Ok(count) => {
            println!("Exported {count} text-only pages and an index.");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("Offline export failed: {error}. Partial files may remain.");
            ExitCode::from(1)
        }
    }
}
