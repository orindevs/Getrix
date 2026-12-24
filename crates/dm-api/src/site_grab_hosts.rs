//! Network half of the file-host resolvers (pure parsing lives in
//! `dm_grabber::resolvers`). Called from `server::site_grab` when a
//! pasted link belongs to a known host; returns direct download
//! URL(s) instead of scraping the share page's navigation links.
//! Every fetch goes through the caller's proxy-aware client, the
//! private-host guard (before and after redirects), a 2 MiB cap,
//! and hard caps on folder expansion.

use crate::server::check_not_private_host;
use dm_core::DmError;
use dm_grabber::resolvers::{self, Host, ResolveError, ResolvedFile, RESOLVER_UA};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::Read;
use url::Url;

const MAX_BYTES: usize = 2 * 1024 * 1024;
const MAX_FILES: usize = 200;
const MAX_FOLDER_CALLS: usize = 20;
const MAX_MEDIAFIRE_PAGES: usize = 50;

struct Fetched {
    status: u16,
    final_url: String,
    body: String,
    cookies: Vec<String>,
}

fn err(code: &str, message: impl Into<String>) -> DmError {
    DmError::new(code, message)
}

fn resolve_err(e: ResolveError) -> DmError {
    let code = match e {
        ResolveError::Blocked(_) => "host_blocked",
        ResolveError::NotFound(_) => "not_found",
        ResolveError::Unrecognized(_) => "fetch_failed",
    };
    err(code, e.to_string())
}

fn fetch(
    client: &reqwest::blocking::Client,
    method: reqwest::Method,
    url: &str,
    headers: &[(String, String)],
    body: Option<(String, &'static str)>, // (payload, content-type)
) -> Result<Fetched, DmError> {
    check_not_private_host(url)?;
    // Manual redirect handling: https downgrade and private
    // redirect targets are refused, and caller headers (GoFile
    // Authorization, WeTransfer Cookie/CSRF) are confined to the
    // original host instead of replaying to every redirect hop.
    // The client itself is built with the public-only DNS
    // resolver, so rebinding names fail closed too.
    let mut all_headers: Vec<(String, String)> = vec![
        ("User-Agent".into(), RESOLVER_UA.into()),
        (
            "Accept".into(),
            "text/html,application/json,*/*;q=0.8".into(),
        ),
        ("Accept-Language".into(), "en-GB,en;q=0.9".into()),
    ];
    all_headers.extend(headers.iter().cloned());
    let mut resp = dm_engine::probe::send_following_redirects_body(
        client,
        method,
        url,
        &all_headers,
        &[],
        true,
        body,
    )
    .map_err(|e| {
        err(
            "fetch_failed",
            format!("could not reach the file host: {e}"),
        )
    })?;
    let status = resp.status().as_u16();
    let final_url = resp.url().as_str().to_owned();
    check_not_private_host(&final_url)?;
    let cookies = resp
        .headers()
        .get_all("set-cookie")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .filter_map(|v| v.split(';').next().map(|c| c.trim().to_owned()))
        .filter(|c| c.contains('='))
        .collect();
    let mut raw = Vec::new();
    resp.by_ref()
        .take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut raw)
        .map_err(|e| {
            err(
                "fetch_failed",
                format!("could not read the host's answer: {e}"),
            )
        })?;
    if raw.len() > MAX_BYTES {
        return Err(err(
            "fetch_failed",
            "the file host's answer was too large to read",
        ));
    }
    Ok(Fetched {
        status,
        final_url,
        body: String::from_utf8_lossy(&raw).into_owned(),
        cookies,
    })
}

fn get(
    client: &reqwest::blocking::Client,
    url: &str,
    headers: &[(String, String)],
) -> Result<Fetched, DmError> {
    fetch(client, reqwest::Method::GET, url, headers, None)
}

fn get_json(
    client: &reqwest::blocking::Client,
    url: &str,
    headers: &[(String, String)],
) -> Result<Value, DmError> {
    let fetched = get(client, url, headers)?;
    serde_json::from_str(&fetched.body).map_err(|_| {
        err(
            "fetch_failed",
            format!(
                "the file host sent an answer Getrix couldn't read (HTTP {})",
                fetched.status
            ),
        )
    })
}

fn cookie_header(cookies: &[String]) -> Vec<(String, String)> {
    if cookies.is_empty() {
        Vec::new()
    } else {
        vec![("Cookie".into(), cookies.join("; "))]
    }
}

fn page_url(fetched: &Fetched, fallback: &Url) -> Url {
    Url::parse(&fetched.final_url).unwrap_or_else(|_| fallback.clone())
}

/// Resolve a known-host share link. `None` = not a known host, the
/// caller falls back to generic page grabbing.
pub(crate) fn resolve_host_link(
    client: &reqwest::blocking::Client,
    url: &Url,
) -> Option<Result<Vec<ResolvedFile>, DmError>> {
    let host = resolvers::detect(url)?;
    let resolved = match host {
        Host::Mega => Err(resolve_err(resolvers::mega_unsupported())),
        Host::Dropbox => resolvers::dropbox_direct(url)
            .map(|f| vec![f])
            .map_err(resolve_err),
        Host::GoogleDrive => drive(client, url),
        Host::MediaFire => mediafire(client, url),
        Host::GoFile => gofile(client, url),
        Host::Pixeldrain => pixeldrain(client, url),
        Host::Catbox => catbox(client, url),
        Host::WeTransfer => wetransfer(client, url),
        Host::OneFichier => fichier(client, url),
        Host::Uptobox => uptobox(client, url),
    };
    // Central gate: every resolved file, whatever parser produced
    // it, must pass host/scheme/credential validation before it
    // can become a download (and before any token header on it
    // is ever sent).
    Some(resolved.and_then(|files| {
        for file in &files {
            resolvers::validate_resolved_file(file).map_err(resolve_err)?;
        }
        Ok(files)
    }))
}

fn drive(client: &reqwest::blocking::Client, url: &Url) -> Result<Vec<ResolvedFile>, DmError> {
    let mut file = resolvers::drive_direct(url).map_err(resolve_err)?;
    // Best-effort filename from the preview page title; a private
    // file redirects to sign-in, whose title must not become the name.
    if let Ok(page) = get(client, url.as_str(), &[]) {
        if let Some(name) = resolvers::drive_name_from_page(&page.body) {
            let lower = name.to_ascii_lowercase();
            if !lower.contains("sign in") && !lower.contains("google accounts") {
                file.name = Some(name);
            }
        }
        // Older interstitial form, if that is what we landed on.
        if let Some(confirm) = resolvers::drive_confirm_form(&page.body, &page_url(&page, url)) {
            check_not_private_host(&confirm)?;
            file.url = confirm;
        }
    }
    Ok(vec![file])
}

fn mediafire(client: &reqwest::blocking::Client, url: &Url) -> Result<Vec<ResolvedFile>, DmError> {
    // Already a direct CDN link.
    if url.host_str().is_some_and(|h| h.starts_with("download")) {
        let mut f = ResolvedFile::new(url.to_string(), "MediaFire");
        f.name = url
            .path_segments()
            .and_then(|mut s| s.next_back())
            .map(|s| resolvers::percent_decode(s))
            .and_then(|n| resolvers::sanitize_name(&n));
        return Ok(vec![f]);
    }
    let Some(folder_key) = resolvers::mediafire_folder_key(url) else {
        let page = get(client, url.as_str(), &[])?;
        let file = resolvers::parse_mediafire_page(&page.body, &page_url(&page, url))
            .map_err(resolve_err)?;
        check_not_private_host(&file.url)?;
        return Ok(vec![file]);
    };
    // Folder: list via the public API (bounded BFS), then resolve
    // each file page to its direct link.
    let mut queue = vec![folder_key];
    let mut seen_folders = std::collections::HashSet::new();
    let mut file_pages: Vec<ResolvedFile> = Vec::new();
    let mut calls = 0;
    while let Some(key) = queue.pop() {
        if calls >= MAX_FOLDER_CALLS || !seen_folders.insert(key.clone()) {
            continue;
        }
        calls += 1;
        let json = get_json(client, &resolvers::mediafire_folder_api_url(&key), &[])?;
        let (files, subfolders) = resolvers::parse_mediafire_folder(&json).map_err(resolve_err)?;
        file_pages.extend(files);
        queue.extend(subfolders);
        if file_pages.len() >= MAX_FILES {
            break;
        }
    }
    if file_pages.is_empty() {
        return Err(err(
            "not_found",
            "That MediaFire folder has no downloadable files.",
        ));
    }
    let mut out = Vec::new();
    let mut last_err: Option<DmError> = None;
    for stub in file_pages.into_iter().take(MAX_MEDIAFIRE_PAGES) {
        match get(client, &stub.url, &[])
            .and_then(|page| {
                let parsed_url = Url::parse(&stub.url).unwrap_or_else(|_| url.clone());
                resolvers::parse_mediafire_page(&page.body, &page_url(&page, &parsed_url))
                    .map_err(resolve_err)
            })
            .and_then(|mut f| {
                check_not_private_host(&f.url)?;
                if f.name.is_none() {
                    f.name = stub.name.clone();
                }
                if f.size.is_none() {
                    f.size = stub.size;
                }
                Ok(f)
            }) {
            Ok(f) => out.push(f),
            Err(e) => last_err = Some(e),
        }
    }
    if out.is_empty() {
        return Err(last_err.unwrap_or_else(|| {
            err(
                "fetch_failed",
                "Couldn't resolve any file in that MediaFire folder.",
            )
        }));
    }
    Ok(out)
}

fn gofile(client: &reqwest::blocking::Client, url: &Url) -> Result<Vec<ResolvedFile>, DmError> {
    // Already a direct store link (still needs its cookie, which we
    // cannot mint for someone else's session - pass it through and
    // let the engine's probe report honestly).
    if url.host_str().is_some_and(|h| h.starts_with("store")) {
        return Ok(vec![ResolvedFile::new(url.to_string(), "GoFile")]);
    }
    let Some(content_id) = resolvers::gofile_content_id(url) else {
        return Err(err(
            "not_found",
            "That GoFile link has no content id. Copy the full share link (gofile.io/d/...).",
        ));
    };
    // Guest account (no sign-up): token for the API + download cookie.
    let account = fetch(
        client,
        reqwest::Method::POST,
        "https://api.gofile.io/accounts",
        &[],
        Some(("{}".into(), "application/json")),
    )?;
    let account_json: Value = serde_json::from_str(&account.body).unwrap_or(Value::Null);
    let token = resolvers::gofile_guest_token(&account_json).ok_or_else(|| {
        err(
            "fetch_failed",
            "GoFile wouldn't create a guest session. Try again in a moment.",
        )
    })?;
    // Website token: sha256("{ua}::{locale}::{token}::{unix/14400}::{salt}").
    let salt = get(client, "https://gofile.io/dist/js/wt.obf.js", &[])
        .ok()
        .and_then(|js| resolvers::gofile_salt_from_js(&js.body))
        .unwrap_or_else(|| resolvers::GOFILE_FALLBACK_SALT.to_owned());
    let bucket = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() / 14400)
        .unwrap_or(0);
    let website_token = format!(
        "{:x}",
        Sha256::digest(format!("{RESOLVER_UA}::en-GB::{token}::{bucket}::{salt}").as_bytes())
    );
    let headers = vec![
        ("Authorization".into(), format!("Bearer {token}")),
        ("X-Website-Token".into(), website_token),
        ("X-BL".into(), "en-GB".into()),
    ];
    let mut queue = vec![content_id];
    let mut seen = std::collections::HashSet::new();
    let mut out: Vec<ResolvedFile> = Vec::new();
    let mut calls = 0;
    while let Some(id) = queue.pop() {
        if calls >= MAX_FOLDER_CALLS || !seen.insert(id.clone()) {
            continue;
        }
        calls += 1;
        let json = get_json(
            client,
            &format!("https://api.gofile.io/contents/{id}"),
            &headers,
        )?;
        let (files, subfolders) =
            resolvers::parse_gofile_contents(&json, &token).map_err(resolve_err)?;
        for f in files {
            check_not_private_host(&f.url)?;
            out.push(f);
            if out.len() >= MAX_FILES {
                return Ok(out);
            }
        }
        queue.extend(subfolders);
    }
    if out.is_empty() {
        return Err(err(
            "not_found",
            "That GoFile link has no downloadable files.",
        ));
    }
    Ok(out)
}

fn pixeldrain(client: &reqwest::blocking::Client, url: &Url) -> Result<Vec<ResolvedFile>, DmError> {
    match resolvers::pixeldrain_ref(url) {
        Some(resolvers::PixeldrainRef::File(id)) => {
            let json = get_json(
                client,
                &format!("https://pixeldrain.com/api/file/{id}/info"),
                &[],
            )?;
            Ok(vec![
                resolvers::parse_pixeldrain_info(&json, &id).map_err(resolve_err)?
            ])
        }
        Some(resolvers::PixeldrainRef::List(id)) => {
            let json = get_json(
                client,
                &format!("https://pixeldrain.com/api/list/{id}"),
                &[],
            )?;
            let files = resolvers::parse_pixeldrain_list(&json).map_err(resolve_err)?;
            if files.is_empty() {
                return Err(err("not_found", "That Pixeldrain list has no files."));
            }
            Ok(files.into_iter().take(MAX_FILES).collect())
        }
        None => Err(err(
            "not_found",
            "That Pixeldrain link is not a file or list link (pixeldrain.com/u/... or /l/...).",
        )),
    }
}

fn catbox(client: &reqwest::blocking::Client, url: &Url) -> Result<Vec<ResolvedFile>, DmError> {
    if let Some(f) = resolvers::catbox_direct(url) {
        return Ok(vec![f]);
    }
    let page = get(client, url.as_str(), &[])?;
    let files = resolvers::parse_catbox_album(&page.body, &page_url(&page, url));
    if files.is_empty() {
        return Err(err(
            "not_found",
            "No Catbox files were found on that page. Paste a files.catbox.moe link or an album link.",
        ));
    }
    Ok(files.into_iter().take(MAX_FILES).collect())
}

fn wetransfer(client: &reqwest::blocking::Client, url: &Url) -> Result<Vec<ResolvedFile>, DmError> {
    // Follow the short link / preview redirect to the transfer URL,
    // keeping its cookies + CSRF token for the API call.
    let page = get(client, url.as_str(), &[])?;
    let final_url = page_url(&page, url);
    let Some(reference) =
        resolvers::wetransfer_ref(&final_url).or_else(|| resolvers::wetransfer_ref(url))
    else {
        return Err(err(
            "not_found",
            "That WeTransfer link doesn't point at a transfer. It may have expired.",
        ));
    };
    let csrf = resolvers::wetransfer_csrf(&page.body).or_else(|| {
        get(client, "https://wetransfer.com/", &[])
            .ok()
            .and_then(|home| resolvers::wetransfer_csrf(&home.body))
    });
    let mut payload = json!({
        "security_hash": reference.security_hash,
        "intent": "entire_transfer",
    });
    if let Some(recipient) = &reference.recipient_id {
        payload["recipient_id"] = json!(recipient);
    }
    let mut headers = cookie_header(&page.cookies);
    headers.push(("x-requested-with".into(), "XMLHttpRequest".into()));
    headers.push(("Referer".into(), final_url.to_string()));
    if let Some(csrf) = csrf {
        headers.push(("x-csrf-token".into(), csrf));
    }
    let answer = fetch(
        client,
        reqwest::Method::POST,
        &format!(
            "https://wetransfer.com/api/v4/transfers/{}/download",
            reference.transfer_id
        ),
        &headers,
        Some((payload.to_string(), "application/json")),
    )?;
    let json: Value = serde_json::from_str(&answer.body).unwrap_or(Value::Null);
    let file = resolvers::parse_wetransfer_download(&json).map_err(resolve_err)?;
    check_not_private_host(&file.url)?;
    Ok(vec![file])
}

fn fichier(client: &reqwest::blocking::Client, url: &Url) -> Result<Vec<ResolvedFile>, DmError> {
    let page = get(client, url.as_str(), &[])?;
    let page_parsed = page_url(&page, url);
    match resolvers::parse_1fichier_page(&page.body, &page_parsed) {
        Ok(f) => {
            check_not_private_host(&f.url)?;
            Ok(vec![f])
        }
        Err(ResolveError::Unrecognized(_)) => {
            // One free-form POST, the step the site's own button does.
            // If a wait/captcha wall answers, that reason is reported.
            let fields = resolvers::fichier_form_fields(&page.body);
            let body = fields
                .iter()
                .map(|(k, v)| format!("{}={}", urlencoding(k), urlencoding(v)))
                .collect::<Vec<_>>()
                .join("&");
            let mut headers = cookie_header(&page.cookies);
            headers.push(("Referer".into(), page.final_url.clone()));
            let answer = fetch(
                client,
                reqwest::Method::POST,
                &page.final_url,
                &headers,
                Some((body, "application/x-www-form-urlencoded")),
            )?;
            let f = resolvers::parse_1fichier_page(&answer.body, &page_url(&answer, url))
                .map_err(resolve_err)?;
            check_not_private_host(&f.url)?;
            Ok(vec![f])
        }
        Err(e) => Err(resolve_err(e)),
    }
}

fn uptobox(client: &reqwest::blocking::Client, url: &Url) -> Result<Vec<ResolvedFile>, DmError> {
    let page = get(client, url.as_str(), &[])?;
    let f =
        resolvers::parse_uptobox_page(&page.body, &page_url(&page, url)).map_err(resolve_err)?;
    check_not_private_host(&f.url)?;
    Ok(vec![f])
}

fn urlencoding(raw: &str) -> String {
    raw.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            b' ' => "+".to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}
