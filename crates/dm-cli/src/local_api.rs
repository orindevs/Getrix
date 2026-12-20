//! Explicitly scoped loopback client; never accepts an arbitrary endpoint,
//! token argument or raw command. The desktop remains the settings authority.
use serde_json::{json, Value};
use std::{
    io::{Read, Write},
    net::{Ipv4Addr, SocketAddrV4, TcpStream},
    process::ExitCode,
    time::Duration,
};

const MAX_DISCOVERY: u64 = 4096;
const MAX_RESPONSE: u64 = 8 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(10);
const MAGNET_TIMEOUT: Duration = Duration::from_secs(75);

#[derive(Debug)]
enum Request {
    Version,
    Health,
    Command(&'static str, Value),
}

fn valid_id(s: &str) -> Result<&str, String> {
    if s.is_empty()
        || s.len() > 128
        || !s
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        Err("download id is invalid".into())
    } else {
        Ok(s)
    }
}
fn nonempty(s: &str) -> Result<&str, String> {
    if s.is_empty() || s.len() > 65536 {
        Err("argument must be nonempty and at most 65536 bytes".into())
    } else {
        Ok(s)
    }
}
fn parse(args: &[String]) -> Result<Request, String> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        ["version"] => Ok(Request::Version),
        ["status"] => Ok(Request::Health),
        ["status", id] => Ok(Request::Command("get_details", json!({"id":valid_id(id)?}))),
        ["list"] => Ok(Request::Command("list", json!({}))),
        ["queues"] => Ok(Request::Command("queue_list", json!({}))),
        ["limits"] => Ok(Request::Command("get_settings", json!({}))),
        ["limits", "--global", value] => {
            let n = value
                .parse::<u64>()
                .ok()
                .filter(|n| *n <= 1_000_000_000_000)
                .ok_or("global limit must be an integer from 0 to 1000000000000")?;
            Ok(Request::Command(
                "set_settings",
                json!({"values":{"global_speed_limit_bps":n}}),
            ))
        }
        ["pause", id] => Ok(Request::Command("pause", json!({"id":valid_id(id)?}))),
        ["resume", id] => Ok(Request::Command("resume", json!({"id":valid_id(id)?}))),
        ["remove", id] => Ok(Request::Command(
            "remove",
            json!({"id":valid_id(id)?,"delete_file":false}),
        )),
        ["remove", id, "--delete-file"] => Ok(Request::Command(
            "remove",
            json!({"id":valid_id(id)?,"delete_file":true}),
        )),
        ["add", url, rest @ ..] => {
            let url = nonempty(url)?;
            let mut payload = json!({"url":url});
            let mut dest = false;
            let mut queue = false;
            let mut parts = rest.iter();
            while let Some(flag) = parts.next() {
                let value = nonempty(parts.next().ok_or("missing option value")?)?;
                if value.starts_with("--") {
                    return Err("missing option value".into());
                }
                match *flag {
                    "--dest" if !dest => {
                        payload["save_path"] = json!(value);
                        dest = true;
                    }
                    "--queue" if !queue => {
                        payload["queue_id"] = json!(value);
                        queue = true;
                    }
                    _ => return Err("unknown or repeated add option".into()),
                }
            }
            Ok(Request::Command("add_download", payload))
        }
        _ => Err("invalid command or arguments; run dm-cli without arguments for usage".into()),
    }
}

struct Discovery {
    port: u16,
    token: String,
}
fn discover() -> Result<Discovery, String> {
    let path = dm_api::default_data_dir().join("discovery.json");
    let file = std::fs::File::open(path)
        .map_err(|_| "Getrix discovery unavailable; start the desktop app")?;
    let mut bytes = Vec::new();
    file.take(MAX_DISCOVERY + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "cannot read Getrix discovery")?;
    if bytes.len() as u64 > MAX_DISCOVERY {
        return Err("invalid Getrix discovery".into());
    }
    let d: Value = serde_json::from_slice(&bytes).map_err(|_| "invalid Getrix discovery")?;
    let port = d
        .get("port")
        .and_then(Value::as_u64)
        .and_then(|n| u16::try_from(n).ok())
        .filter(|n| *n != 0)
        .ok_or("invalid Getrix discovery port")?;
    let token = d
        .get("token")
        .and_then(Value::as_str)
        .filter(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or("invalid Getrix discovery token")?;
    if d.get("version").and_then(Value::as_u64) != Some(u64::from(dm_api::PROTOCOL_VERSION)) {
        return Err("unsupported discovery protocol version".into());
    }
    Ok(Discovery {
        port,
        token: token.to_owned(),
    })
}
fn response_timeout(request: &Request) -> Duration {
    match request {
        Request::Command("add_download", payload)
            if payload
                .get("url")
                .and_then(Value::as_str)
                .is_some_and(|url| url.starts_with("magnet:?")) =>
        {
            MAGNET_TIMEOUT
        }
        _ => TIMEOUT,
    }
}

fn exchange(d: &Discovery, request: &Request) -> Result<Value, String> {
    let (method, path, body) = match request {
        Request::Health => ("GET", "/health", Vec::new()),
        Request::Command(command, payload) => (
            "POST",
            "/command",
            serde_json::to_vec(
                &json!({"v":dm_api::PROTOCOL_VERSION,"id":"cli","type":command,"payload":payload}),
            )
            .map_err(|_| "cannot serialize request")?,
        ),
        Request::Version => return Err("invalid network request".into()),
    };
    if body.len() > dm_api::MAX_MESSAGE_BYTES {
        return Err("request exceeds local API limit".into());
    }
    let address = SocketAddrV4::new(Ipv4Addr::LOCALHOST, d.port);
    let mut stream = TcpStream::connect_timeout(&address.into(), TIMEOUT)
        .map_err(|_| "Getrix is not reachable; start the desktop app")?;
    let deadline = std::time::Instant::now() + response_timeout(request);
    stream
        .set_read_timeout(Some(response_timeout(request)))
        .map_err(|_| "cannot configure connection")?;
    stream
        .set_write_timeout(Some(TIMEOUT))
        .map_err(|_| "cannot configure connection")?;
    let header = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", d.port, d.token, body.len());
    stream
        .write_all(header.as_bytes())
        .and_then(|_| stream.write_all(&body))
        .map_err(|_| "cannot send local API request")?;
    // A29: total deadline — a drip-feeding peer cannot hold the CLI
    // past the response timeout by resetting a per-read timer.
    let mut raw = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let remaining = deadline
            .checked_duration_since(std::time::Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or("local API response timed out")?;
        stream
            .set_read_timeout(Some(remaining))
            .map_err(|_| "cannot configure connection")?;
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                raw.extend_from_slice(&chunk[..n]);
                if raw.len() as u64 > MAX_RESPONSE {
                    return Err("local API response too large".into());
                }
            }
            Err(_) => return Err("cannot read local API response".into()),
        }
    }
    let boundary = raw
        .windows(4)
        .position(|v| v == b"\r\n\r\n")
        .ok_or("invalid local API response")?;
    let head = std::str::from_utf8(&raw[..boundary]).map_err(|_| "invalid local API response")?;
    let mut lines = head.split("\r\n");
    let status = lines
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or("invalid local API status")?;
    let mut length = None;
    for line in lines {
        let (key, value) = line.split_once(':').ok_or("invalid local API header")?;
        if key.eq_ignore_ascii_case("content-length") {
            if length.is_some() {
                return Err("duplicate local API content length".into());
            }
            length = Some(
                value
                    .trim()
                    .parse::<usize>()
                    .map_err(|_| "invalid local API content length")?,
            );
        }
        if key.eq_ignore_ascii_case("transfer-encoding") {
            return Err("unsupported local API transfer encoding".into());
        }
    }
    let content = &raw[boundary + 4..];
    if length != Some(content.len()) {
        return Err("truncated local API response".into());
    }
    if status != 200 {
        return Err(format!("local API returned HTTP {status}"));
    }
    let envelope: Value = serde_json::from_slice(content).map_err(|_| "invalid local API JSON")?;
    if envelope.get("v").and_then(Value::as_u64) != Some(u64::from(dm_api::PROTOCOL_VERSION)) {
        return Err("unsupported local API response version".into());
    }
    let expected_id = if matches!(request, Request::Health) {
        ""
    } else {
        "cli"
    };
    if envelope.get("id").and_then(Value::as_str) != Some(expected_id) {
        return Err("local API response ID mismatch".into());
    }
    let payload = envelope.get("payload").ok_or("missing local API payload")?;
    if envelope.get("type").and_then(Value::as_str) == Some("error") {
        let code = payload
            .get("code")
            .and_then(Value::as_str)
            .unwrap_or("error");
        let message = payload
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("request failed");
        return Err(format!("{code}: {message}"));
    }
    let expected_type = match request {
        Request::Health => "health",
        Request::Command(name, _) => *name,
        // run() handles Version before exchange(); answer defensively
        // instead of panicking if that ever changes.
        Request::Version => return Err("version is handled locally".into()),
    };
    let expected_type = format!("{expected_type}_result");
    if envelope.get("type").and_then(Value::as_str) != Some(expected_type.as_str()) {
        return Err("local API response type mismatch".into());
    }
    Ok(payload.clone())
}

pub fn run(args: &[String]) -> ExitCode {
    let request = match parse(args) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("dm-cli: {e}");
            return ExitCode::from(2);
        }
    };
    if matches!(request, Request::Version) {
        println!("dm-cli {}", dm_core::VERSION);
        return ExitCode::SUCCESS;
    }
    match discover().and_then(|d| exchange(&d, &request)) {
        Ok(mut value) => {
            // A06 defense in depth: never print stored credentials,
            // even if an older app echoes them.
            redact(&mut value);
            println!(
                "{}",
                serde_json::to_string_pretty(&value).unwrap_or_else(|_| "{}".into())
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("dm-cli: {e}");
            ExitCode::from(1)
        }
    }
}

fn redact(value: &mut Value) {
    match value {
        Value::Object(map) => {
            map.remove("headers_json");
            map.remove("cookies_ref");
            for v in map.values_mut() {
                redact(v);
            }
        }
        Value::Array(items) => {
            for item in items {
                redact(item);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn ids_are_validated() {
        assert!(parse(&argv(&["pause", "../../etc"])).is_err());
        assert!(parse(&argv(&["remove", &"x".repeat(200)])).is_err());
        assert!(parse(&argv(&["pause", "dl_abc123"])).is_ok());
        assert!(parse(&argv(&["add", "https://e.com/f", "--dest", "--queue"])).is_err());
        assert!(parse(&argv(&[
            "add",
            "https://e.com/f",
            "--dest",
            "/tmp/a",
            "--dest",
            "/tmp/b"
        ]))
        .is_err());
    }

    #[test]
    fn output_redaction_strips_credentials() {
        let mut value = json!({"items": [{"id": "dl_1", "headers_json": "{\"Cookie\":\"SECRET\"}", "cookies_ref": "ref"}]});
        redact(&mut value);
        assert!(!value.to_string().contains("SECRET"));
        assert!(!value.to_string().contains("headers_json"));
    }
}
