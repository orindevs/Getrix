#!/usr/bin/env python3
"""Regenerate crates/dm-media/src/site_allowlist.rs from the installed
yt-dlp extractor registry (docs/05 section 11.1).

Usage:
  pip install yt-dlp
  python3 extensions/scripts/generate-allowlist.py

Domains are derived from extractor _TESTS urls and _VALID_URL host
tokens, collapsed to registrable domains. The extension ships only
the short popular list in src/shared/siteAllowlist.ts; this script
emits the FULL list for the app, which answers media_supported.
It also fails if any short-list host lost its extractor, so the
freshness gate (scripts/check-allowlist) catches drift both ways.
Refresh with each app release.
"""

import json
import pathlib
import re
import sys
from urllib.parse import urlparse

TLDS = {"com","net","org","io","tv","be","de","fr","es","it","nl","co","me","app","site","online","live","video","club","space","world","today","fun","xyz","info","biz","pro","cc","gg","to","im","ac","at","au","br","ca","ch","cz","dk","fi","hk","hu","id","ie","in","jp","kr","mx","no","nz","pl","pt","ro","ru","se","sg","th","tr","tw","ua","uk","us","vn","eu","asia","global","agency","digital","network","media","news","group","company","systems","technology","solutions","expert","training","academy","center","community","directory","education","events","foundation","gallery","guide","health","help","house","immo","industries","institute","international","land","legal","life","link","london","love","ltd","luxury","management","market","marketing","mba","menu","mobi","money","name","ninja","observer","one","organic","page","partners","party","pet","photo","photography","photos","pictures","pink","pizza","place","plus","poker","press","promo","pub","racing","radio","recipes","red","rehab","rent","rentals","repair","report","restaurant","review","reviews","rocks","run","sale","salon","school","science","security","services","shoes","shopping","show","singles","ski","soccer","social","software","solar","soy","storage","store","stream","studio","study","style","supplies","supply","support","surf","tattoo","tax","taxi","team","tech","tennis","theater","theatre","tips","tires","tools","top","tour","tours","town","toys","trade","trading","travel","tube","uno","vacations","vegas","ventures","vet","villas","vin","vip","vision","vodka","vote","voting","voyage","watch","webcam","website","wedding","wiki","win","wine","work","works","wtf","yoga","zone","xxx","porn","sex","adult","fm","am","sx","sh","st","ms","gs","bz","vc","lc","ag","la"}

MAJORS = ["youtube.com", "youtu.be", "vimeo.com", "dailymotion.com",
          "twitter.com", "x.com", "facebook.com", "instagram.com",
          "tiktok.com", "twitch.tv", "reddit.com", "soundcloud.com",
          "bandcamp.com"]


def registrable(host):
    parts = host.lower().strip(".").split(".")
    if len(parts) < 2:
        return None
    if not all(re.fullmatch(r"[a-z0-9-]+", p) for p in parts):
        return None
    if parts[-1] not in TLDS and len(parts[-1]) != 2:
        return None
    if len(parts) >= 3 and parts[-2] in ("co", "com", "org", "net", "ac", "gov") and len(parts[-1]) == 2:
        return ".".join(parts[-3:])
    return ".".join(parts[-2:])


def main():
    from yt_dlp.extractor import gen_extractors

    domains = set(MAJORS)
    for ex in gen_extractors():
        for t in getattr(ex, "_TESTS", []) or []:
            u = t.get("url", "") if isinstance(t, dict) else ""
            try:
                h = urlparse(u).hostname or ""
            except Exception:
                h = ""
            d = registrable(h) if h else None
            if d:
                domains.add(d)
        pat = getattr(ex, "_VALID_URL", "") or ""
        pats = list(pat) if isinstance(pat, (list, tuple)) else [pat]
        for p in pats:
            # Unescape regex dots first: patterns write hosts as
            # `invidious\.bp\.projectsegfau\.lt`; scanning the raw
            # pattern misses/depends on alternation adjacency and made
            # the output nondeterministic run-to-run (CI freshness gate
            # needs byte-stable output). Normalizing makes the scan
            # complete and order-independent.
            pat_text = str(p).lower().replace("\\.", ".")
            for tok in re.findall(r"[a-z0-9][a-z0-9-]*(?:\.[a-z0-9][a-z0-9-]*)+", pat_text):
                d = registrable(tok)
                if d:
                    domains.add(d)

    hosts = sorted(domains)

    # The extension's short popular list must stay a subset of the
    # full extractor list (docs/05 section 11.1): a host whose
    # extractor was removed would silently dead-end the pill path.
    repo_root = pathlib.Path(__file__).resolve().parents[2]
    short_src = (repo_root / "extensions" / "src" / "shared" / "siteAllowlist.ts").read_text()
    block = short_src.split("SITE_HOSTS", 1)[1].split("];", 1)[0]
    short_hosts = re.findall(r'"([a-z0-9.-]+)"', block)
    missing = [h for h in short_hosts if h not in domains]
    if missing:
        print(f"short-list hosts without an extractor: {missing}", file=sys.stderr)
        sys.exit(1)

    body = ",\n    ".join(json.dumps(h) for h in hosts)
    out = f'''// GENERATED by extensions/scripts/generate-allowlist.py — do not edit by hand.
// Every registrable domain with a yt-dlp extractor (docs/05 section 11.1).
// The extension ships only a short popular list; the app answers
// `media_supported {{url}}` from this full list.

/// Sorted registrable domains with an extractor.
pub const SITE_HOSTS: &[&str] = &[
    {body},
];

/// Host part of a URL, lowercased, without port or userinfo.
/// Returns None for host-less or malformed input.
fn url_host(url: &str) -> Option<String> {{
    let rest = url.split("://").nth(1).unwrap_or(url);
    let authority = rest.split(['/', '?', '#']).next()?;
    let hostport = authority.rsplit('@').next()?;
    if hostport.starts_with('[') {{
        return None; // IPv6 literal: never an extractor site
    }}
    let host = hostport.split(':').next()?.trim_end_matches('.');
    if host.is_empty() || !host.contains('.') {{
        return None;
    }}
    Some(host.to_ascii_lowercase())
}}

/// True when the URL's host (or a parent domain) has an extractor.
pub fn is_supported_url(url: &str) -> bool {{
    let Some(host) = url_host(url) else {{
        return false;
    }};
    if SITE_HOSTS.binary_search(&host.as_str()).is_ok() {{
        return true;
    }}
    // Parent domains with at least two labels (mirrors the
    // extension's isAllowlisted walk).
    let mut rest: &str = &host;
    while let Some(idx) = rest.find('.') {{
        rest = &rest[idx + 1..];
        if !rest.contains('.') {{
            break;
        }}
        if SITE_HOSTS.binary_search(&rest).is_ok() {{
            return true;
        }}
    }}
    false
}}

#[cfg(test)]
mod tests {{
    use super::is_supported_url;

    #[test]
    fn known_and_unknown_hosts() {{
        assert!(is_supported_url("https://www.youtube.com/watch?v=x"));
        assert!(is_supported_url("https://m.youtube.com/watch?v=x"));
        assert!(is_supported_url("https://youtu.be/x"));
        assert!(is_supported_url("https://music.youtube.com/watch?v=x"));
        assert!(!is_supported_url("https://example.invalid/page"));
        assert!(!is_supported_url("not a url"));
        assert!(!is_supported_url("https://localhost:8080/x"));
    }}
}}
'''
    # Default output: crates/dm-media/src/site_allowlist.rs, resolved
    # relative to this script so the generator works from any cwd
    # (CI runs it from the repo root).
    default_dest = repo_root / "crates" / "dm-media" / "src" / "site_allowlist.rs"
    dest = sys.argv[1] if len(sys.argv) > 1 else str(default_dest)
    with open(dest, "w") as f:
        f.write(out)
    print(f"wrote {dest}: {len(hosts)} hosts")


if __name__ == "__main__":
    main()
