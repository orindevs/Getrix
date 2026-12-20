//! Experimental, explicitly approved resume of an existing partial file.
//! Only Unix supports the required no-follow existing-file open.
use dm_engine::{ftp_job::retrieve_anonymous_into_partial, ftp_source::parse_ftp_source};
use std::{
    net::{IpAddr, SocketAddr},
    path::PathBuf,
    process::ExitCode,
    time::Duration,
};

const HELP: &str = "usage: dm-cli ftp-resume --confirm-plaintext --confirm-partial --server-ip IP --max-bytes N <ftp-url> <absolute-existing-partial>\nEXPERIMENTAL Unix only. FTP is unauthenticated plaintext and observable/modifiable. The entire remote prefix is retransferred and compared before append; this is not a content-authenticity guarantee. Use an exclusively owned file and trusted directory; errors may leave appended data.";
struct Args {
    url: String,
    address: SocketAddr,
    partial: PathBuf,
    limit: u64,
}
fn parse(args: &[String]) -> Result<Args, &'static str> {
    if args.len() != 8
        || args[0] != "--confirm-plaintext"
        || args[1] != "--confirm-partial"
        || args[2] != "--server-ip"
        || args[4] != "--max-bytes"
    {
        return Err(HELP);
    }
    let ip: IpAddr = args[3].parse().map_err(|_| "Invalid server IP")?;
    let limit: u64 = args[5].parse().map_err(|_| "Invalid byte limit")?;
    if limit == 0 || limit > 16 * 1024 * 1024 * 1024 {
        return Err("Byte limit must be between 1 and 17179869184");
    }
    let source = parse_ftp_source(&args[6], true).map_err(|_| "Invalid or unsupported FTP URL")?;
    let partial = PathBuf::from(&args[7]);
    if !partial.is_absolute() || partial.file_name().is_none() {
        return Err("Partial must be an absolute file path");
    }
    Ok(Args {
        url: args[6].clone(),
        address: SocketAddr::new(ip, source.port),
        partial,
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
    eprintln!("Experimental plaintext FTP resume: verify the IP and use an exclusively owned file in a trusted directory. Errors may leave appended data.");
    let result = (|| -> Result<u64, Box<dyn std::error::Error>> {
        let mut file = dm_core::new_output::open_existing_partial(&args.partial)?;
        let prefix = file.metadata()?.len();
        let count = retrieve_anonymous_into_partial(
            &args.url,
            true,
            args.address,
            &mut file,
            prefix,
            args.limit,
            Duration::from_secs(30),
            || false,
        )?;
        file.sync_all()?;
        Ok(count)
    })();
    match result {
        Ok(count) => {
            println!("Verified and retrieved {count} total bytes into the selected partial.");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!(
                "FTP resume failed: {error}. Appended data may remain; result is not published."
            );
            ExitCode::from(1)
        }
    }
}
