//! Standalone loopback API server for shell-driven restart checks:
//! `cargo run -q -p dm-api --example api_server -- --db /tmp/g.db --discovery /tmp/disc.json --save-path /tmp/dl`
//! Writes the discovery file (0600, port+token), serves until killed.

use dm_api::ApiServer;
use dm_store::Store;
use std::io::Write;
use std::path::PathBuf;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let get = |flag: &str| -> Option<String> {
        args.windows(2).find(|w| w[0] == flag).map(|w| w[1].clone())
    };
    let db = PathBuf::from(get("--db").unwrap_or_else(|| "getrix.db".into()));
    let discovery = get("--discovery").map(PathBuf::from);

    let store = Store::open(&db).expect("open store");
    if let Some(save_path) = get("--save-path") {
        store
            .set_setting("default_save_path", &save_path)
            .expect("set default save path");
    }
    let server = ApiServer::start(store, discovery.as_deref()).expect("start api server");
    println!("getrix api listening on {}", server.addr());
    let _ = std::io::stdout().flush();
    loop {
        std::thread::sleep(std::time::Duration::from_secs(3600));
    }
}
