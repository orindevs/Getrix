//! Bounded robots.txt policy parsing for future site-grabber integration.
//! This is not a network client or a complete crawler; callers must fail
//! closed when retrieval or parsing fails and must check every redirect.
use url::Url;

const MAX_DOCUMENT: usize = 64 * 1024;
const MAX_RULES: usize = 512;
const MAX_PATTERN: usize = 2048;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum RobotsError {
    #[error("robots policy is too large or complex")]
    TooLarge,
    #[error("robots policy or URL is invalid")]
    Invalid,
}

#[derive(Debug)]
struct Rule {
    allow: bool,
    pattern: String,
    specificity: usize,
}
#[derive(Default)]
struct Group {
    agents: Vec<String>,
    rules: Vec<Rule>,
    crawl_delay: Option<u64>,
    has_directives: bool,
}

/// An explicitly parsed policy for a single crawler product token. No robots
/// policy is inferred from a failed HTTP request; the caller decides that case.
#[derive(Debug)]
pub struct RobotsPolicy {
    rules: Vec<Rule>,
    crawl_delay: Option<u64>,
}

fn normalize(value: &str) -> Result<String, RobotsError> {
    let bytes = value.as_bytes();
    let mut out = String::with_capacity(value.len());
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'%' {
            // A bad escape in a discovered URL (`%zz`) is literal
            // data, not a crawl-fatal error (C27): encode the %.
            let digit = |b: u8| (b as char).to_digit(16).map(|v| v as u8);
            let decoded = if i + 2 < bytes.len() {
                digit(bytes[i + 1])
                    .zip(digit(bytes[i + 2]))
                    .map(|(a, b)| a * 16 + b)
            } else {
                None
            };
            let Some(v) = decoded else {
                out.push_str("%25");
                i += 1;
                continue;
            };
            if v.is_ascii_alphanumeric() || b"-._~".contains(&v) {
                out.push(v as char);
            } else {
                out.push('%');
                out.push(
                    char::from_digit((v >> 4) as u32, 16)
                        .unwrap()
                        .to_ascii_uppercase(),
                );
                out.push(
                    char::from_digit((v & 15) as u32, 16)
                        .unwrap()
                        .to_ascii_uppercase(),
                );
            }
            i += 3;
        } else if b.is_ascii() && !b.is_ascii_control() {
            out.push(b as char);
            i += 1;
        } else {
            // Convert UTF-8 octets to the form used in URL paths.
            out.push('%');
            out.push(
                char::from_digit((b >> 4) as u32, 16)
                    .unwrap()
                    .to_ascii_uppercase(),
            );
            out.push(
                char::from_digit((b & 15) as u32, 16)
                    .unwrap()
                    .to_ascii_uppercase(),
            );
            i += 1;
        }
    }
    Ok(out)
}

fn matches(pattern: &str, target: &str) -> bool {
    let end = pattern.ends_with('$');
    let p = pattern.strip_suffix('$').unwrap_or(pattern).as_bytes();
    let s = target.as_bytes();
    let (mut i, mut j, mut star, mut retry) = (0usize, 0usize, None, 0usize);
    loop {
        if i == p.len() {
            if !end || j == s.len() {
                return true;
            }
        } else if p[i] == b'*' {
            star = Some(i);
            i += 1;
            retry = j;
            continue;
        } else if j < s.len() && p[i] == s[j] {
            i += 1;
            j += 1;
            continue;
        }
        if let Some(at) = star {
            if retry < s.len() {
                retry += 1;
                j = retry;
                i = at + 1;
                continue;
            }
        }
        return false;
    }
}

impl RobotsPolicy {
    pub fn parse(body: &[u8], product: &str) -> Result<Self, RobotsError> {
        if body.len() > MAX_DOCUMENT {
            return Err(RobotsError::TooLarge);
        }
        if product.is_empty()
            || !product
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(RobotsError::Invalid);
        }
        let source = std::str::from_utf8(body)
            .map_err(|_| RobotsError::Invalid)?
            .trim_start_matches('\u{feff}');
        let mut groups = Vec::<Group>::new();
        let mut group = Group::default();
        let mut count = 0;
        for line in source.lines() {
            let line = line.split('#').next().unwrap_or("").trim();
            let Some((key, value)) = line.split_once(':') else {
                continue;
            };
            let key = key.trim();
            let value = value.trim();
            if key.eq_ignore_ascii_case("user-agent") {
                if group.has_directives {
                    groups.push(std::mem::take(&mut group));
                }
                if !value.is_empty() {
                    group.agents.push(value.to_ascii_lowercase());
                }
            } else if key.eq_ignore_ascii_case("crawl-delay") {
                if group.agents.is_empty() {
                    continue;
                }
                group.has_directives = true;
                // Honour crawl-delay, clamped to one hour (C29).
                if let Ok(secs) = value.parse::<u64>() {
                    group.crawl_delay = Some(secs.min(3600));
                }
            } else if key.eq_ignore_ascii_case("allow") || key.eq_ignore_ascii_case("disallow") {
                if group.agents.is_empty() {
                    continue;
                }
                group.has_directives = true;
                if value.is_empty() {
                    continue;
                }
                count += 1;
                if count > MAX_RULES || value.len() > MAX_PATTERN {
                    return Err(RobotsError::TooLarge);
                }
                // Patterns not starting with `/` or `*` would never
                // match a target path and fail open (C29): anchor them.
                let anchored;
                let value = if value.starts_with('/') || value.starts_with('*') {
                    value
                } else {
                    anchored = format!("/{value}");
                    &anchored
                };
                let pattern = normalize(value)?;
                let specificity = pattern.bytes().filter(|&b| b != b'*' && b != b'$').count();
                group.rules.push(Rule {
                    allow: key.eq_ignore_ascii_case("allow"),
                    pattern,
                    specificity,
                });
            }
        }
        if !group.agents.is_empty() {
            groups.push(group);
        }
        let product = product.to_ascii_lowercase();
        // Token matching (C29): exact product token, or token plus a
        // `-version` suffix — `User-agent: Get` must not capture the
        // `Getrix` crawler ahead of the `*` group.
        let score = |g: &Group| {
            g.agents
                .iter()
                .filter_map(|a| {
                    if a == "*" {
                        Some(0)
                    } else if product == *a
                        || product
                            .strip_prefix(a.as_str())
                            .is_some_and(|rest| rest.starts_with('-'))
                    {
                        Some(a.len())
                    } else {
                        None
                    }
                })
                .max()
        };
        let best = groups.iter().filter_map(score).max();
        let selected: Vec<Group> = groups
            .into_iter()
            .filter(|g| best.is_some() && score(g) == best)
            .collect();
        let crawl_delay = selected.iter().filter_map(|g| g.crawl_delay).max();
        let rules = selected.into_iter().flat_map(|g| g.rules).collect();
        Ok(Self { rules, crawl_delay })
    }

    /// Crawl-delay for this crawler, in seconds (clamped at parse).
    pub fn crawl_delay(&self) -> Option<u64> {
        self.crawl_delay
    }

    pub fn allows(&self, url: &Url) -> Result<bool, RobotsError> {
        if !matches!(url.scheme(), "http" | "https") || url.host().is_none() {
            return Err(RobotsError::Invalid);
        }
        let mut target = url.path().to_owned();
        if let Some(query) = url.query() {
            target.push('?');
            target.push_str(query);
        }
        let target = normalize(&target)?;
        let best = self
            .rules
            .iter()
            .filter(|r| matches(&r.pattern, &target))
            .max_by_key(|r| (r.specificity, r.allow));
        Ok(best.is_none_or(|r| r.allow))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(path: &str) -> Url {
        Url::parse(&format!("https://example.com{path}")).unwrap()
    }

    #[test]
    fn crawl_delay_parsed_and_clamped() {
        let policy = RobotsPolicy::parse(
            b"User-agent: *\nCrawl-delay: 60\nDisallow: /private/\n",
            "Getrix",
        )
        .unwrap();
        assert_eq!(policy.crawl_delay(), Some(60));
        assert!(!policy.allows(&url("/private/x")).unwrap());
        let policy = RobotsPolicy::parse(b"User-agent: *\nCrawl-delay: 99999\n", "Getrix").unwrap();
        assert_eq!(policy.crawl_delay(), Some(3600));
    }

    #[test]
    fn pattern_without_leading_slash_matches() {
        let policy = RobotsPolicy::parse(b"User-agent: *\nDisallow: private/\n", "Getrix").unwrap();
        assert!(!policy.allows(&url("/private/x")).unwrap());
    }

    #[test]
    fn agent_prefix_does_not_capture() {
        let policy = RobotsPolicy::parse(
            b"User-agent: Get\nDisallow: /\n\nUser-agent: *\nDisallow: /tmp/\n",
            "Getrix",
        )
        .unwrap();
        assert!(policy.allows(&url("/index")).unwrap());
        assert!(!policy.allows(&url("/tmp/x")).unwrap());
    }

    #[test]
    fn bad_percent_escape_in_url_is_not_fatal() {
        let policy =
            RobotsPolicy::parse(b"User-agent: *\nDisallow: /private/\n", "Getrix").unwrap();
        assert!(policy.allows(&url("/a%zz")).unwrap());
    }
}
