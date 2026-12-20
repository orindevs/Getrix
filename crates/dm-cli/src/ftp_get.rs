//! Experimental anonymous FTP command; not a managed queue download.
use dm_engine::{ftp_job::retrieve_anonymous_to_new_file, ftp_source::parse_ftp_source};
use std::{
    net::{IpAddr, SocketAddr},
    path::PathBuf,
    process::ExitCode,
    time::Duration,
};

const HELP: &str = "usage: dm-cli ftp-get --confirm-plaintext --server-ip IP --max-bytes N <ftp-url> <absolute-output-file>\nEXPERIMENTAL: anonymous plaintext FTP is observable and modifiable in transit. Supply an IP you have verified for the URL's host. No resume; partial files remain on error.";

struct Args {
    url: String,
    address: SocketAddr,
    dest: PathBuf,
    limit: u64,
}
fn parse(args: &[String]) -> Result<Args, &'static str> {
    if args.len() != 7
        || args[0] != "--confirm-plaintext"
        || args[1] != "--server-ip"
        || args[3] != "--max-bytes"
    {
        return Err(HELP);
    }
    let ip: IpAddr = args[2].parse().map_err(|_| "Invalid server IP")?;
    let limit: u64 = args[4].parse().map_err(|_| "Invalid byte limit")?;
    if limit == 0 || limit > 16 * 1024 * 1024 * 1024 {
        return Err("Byte limit must be between 1 and 17179869184");
    }
    let source = parse_ftp_source(&args[5], true).map_err(|_| "Invalid or unsupported FTP URL")?;
    let dest = PathBuf::from(&args[6]);
    if !dest.is_absolute() || dest.file_name().is_none() {
        return Err("Output must be an absolute file path");
    }
    Ok(Args {
        url: args[5].clone(),
        address: SocketAddr::new(ip, source.port),
        dest,
        limit,
    })
}

pub fn run(args: &[String]) -> ExitCode {
    let args = match parse(args) {
        Ok(value) => value,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::from(2);
        }
    };
    eprintln!("Experimental plaintext FTP: verify the supplied server IP. Data can be observed or changed; partial files may remain.");
    match retrieve_anonymous_to_new_file(
        &args.url,
        true,
        args.address,
        &args.dest,
        args.limit,
        Duration::from_secs(30),
        || false,
    ) {
        Ok(count) => {
            println!("Retrieved {count} bytes.");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("FTP failed: {error}. A partial file may remain.");
            ExitCode::from(1)
        }
    }
}
