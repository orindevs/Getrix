//! dm-nmhost binary: native-messaging host entry point. The relay
//! itself lives in the library (`dm_nmhost::run_host`) so the Getrix
//! app executable can run the same code when this sidecar binary is
//! not shipped in a package.

fn main() -> std::io::Result<()> {
    dm_nmhost::run_host()
}
