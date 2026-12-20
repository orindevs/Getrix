use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::net::SocketAddrV4;
use std::net::SocketAddrV6;
use std::sync::{
    Arc, Weak,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

use anyhow::Context;
use anyhow::bail;
use backon::ExponentialBuilder;
use backon::Retryable;
use futures::FutureExt;
use futures::StreamExt;
use futures::future::Either;
use futures::stream::BoxStream;
use futures::stream::FuturesUnordered;
use tracing::Instrument;
use tracing::debug;
use tracing::debug_span;
use tracing::trace;
use tracing::trace_span;
use url::Url;

use crate::tracker_comms_http;
use crate::tracker_comms_udp;
use crate::tracker_comms_udp::UdpTrackerClient;
use librqbit_core::hash_id::Id20;

// Limits apply to decoded HTTP response bytes, including chunked responses.
const MAX_HTTP_TRACKER_BYTES: usize = 1024 * 1024;
const MAX_TRACKER_ELEMENTS: usize = 50_000;
const MAX_TRACKER_DEPTH: usize = 32;
const MAX_PEERS_PER_ANNOUNCE: usize = 256;
const MAX_TRACKER_ID_BYTES: usize = 4096;

// Preflight hostile bencode before the serde decoder, which otherwise has no
// recursion or element budget. Tracker dictionaries need not be sorted here.
fn validate_tracker_bencode(data: &[u8]) -> anyhow::Result<()> {
    struct Scan<'a> {
        data: &'a [u8],
        pos: usize,
        elements: usize,
    }
    impl Scan<'_> {
        fn string(&mut self) -> anyhow::Result<()> {
            let start = self.pos;
            let mut length = 0usize;
            while let Some(b'0'..=b'9') = self.data.get(self.pos) {
                length = length
                    .checked_mul(10)
                    .and_then(|n| n.checked_add((self.data[self.pos] - b'0') as usize))
                    .context("tracker string length overflow")?;
                self.pos += 1;
            }
            if self.pos == start || self.data.get(self.pos) != Some(&b':') {
                bail!("invalid tracker string");
            }
            self.pos += 1;
            self.pos = self
                .pos
                .checked_add(length)
                .filter(|end| *end <= self.data.len())
                .context("truncated tracker string")?;
            Ok(())
        }
        fn value(&mut self, depth: usize) -> anyhow::Result<()> {
            if depth > MAX_TRACKER_DEPTH {
                bail!("tracker bencode depth exceeded");
            }
            self.elements += 1;
            if self.elements > MAX_TRACKER_ELEMENTS {
                bail!("tracker bencode element limit exceeded");
            }
            match self.data.get(self.pos) {
                Some(b'0'..=b'9') => self.string(),
                Some(b'i') => {
                    self.pos += 1;
                    if self.data.get(self.pos) == Some(&b'-') {
                        self.pos += 1;
                    }
                    let start = self.pos;
                    while self.data.get(self.pos).is_some_and(u8::is_ascii_digit) {
                        self.pos += 1;
                    }
                    if self.pos == start || self.data.get(self.pos) != Some(&b'e') {
                        bail!("invalid tracker integer");
                    }
                    self.pos += 1;
                    Ok(())
                }
                Some(b'l' | b'd') => {
                    let dict = self.data[self.pos] == b'd';
                    self.pos += 1;
                    while self.data.get(self.pos) != Some(&b'e') {
                        if self.pos >= self.data.len() {
                            bail!("truncated tracker container");
                        }
                        if dict {
                            self.elements += 1;
                            if self.elements > MAX_TRACKER_ELEMENTS {
                                bail!("tracker bencode element limit exceeded");
                            }
                            self.string()?;
                        }
                        self.value(depth + 1)?;
                    }
                    self.pos += 1;
                    Ok(())
                }
                _ => bail!("invalid tracker bencode token"),
            }
        }
    }
    let mut scan = Scan {
        data,
        pos: 0,
        elements: 0,
    };
    scan.value(0)?;
    if scan.pos != data.len() {
        bail!("trailing tracker bencode");
    }
    Ok(())
}

async fn read_bounded_tracker_body(mut response: reqwest::Response) -> anyhow::Result<Vec<u8>> {
    if response
        .content_length()
        .is_some_and(|len| len > MAX_HTTP_TRACKER_BYTES as u64)
    {
        bail!("tracker response exceeds 1 MiB");
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if chunk.len() > MAX_HTTP_TRACKER_BYTES - body.len() {
            bail!("tracker response exceeds 1 MiB");
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

pub struct TrackerComms {
    info_hash: Id20,
    peer_id: Id20,
    stats: Box<dyn TorrentStatsProvider>,
    force_tracker_interval: Option<Duration>,
    tx: Sender,
    // This MUST be set as trackers don't work with 0 port.
    announce_port: u16,
    reqwest_client: reqwest::Client,
    key: u32,
    acknowledged_http: parking_lot::RwLock<HashSet<Url>>,
    // Opaque, untrusted tracker identifiers are scoped to the original URL.
    http_tracker_ids: Arc<parking_lot::RwLock<HashMap<Url, Vec<u8>>>>,
    acknowledged_udp: parking_lot::RwLock<HashMap<Url, HashSet<SocketAddr>>>,
    stream_closed: AtomicBool,
    stream_closed_notify: tokio::sync::Notify,
}

#[derive(Default, Clone, Copy)]
pub enum TrackerCommsStatsState {
    #[default]
    None,
    Initializing,
    Paused,
    Live,
}

#[derive(Default, Clone, Copy)]
pub struct TrackerCommsStats {
    pub uploaded_bytes: u64,
    /// Payload transferred since this live session began.
    pub downloaded_bytes: u64,
    /// Hash-verified bytes, independent of the transferred counter.
    pub verified_bytes: u64,
    pub total_bytes: u64,
    pub torrent_state: TrackerCommsStatsState,
}

impl TrackerCommsStats {
    pub fn get_left_to_download_bytes(&self) -> u64 {
        let total = self.total_bytes;
        let down = self.verified_bytes;
        if total >= down {
            return total - down;
        }
        0
    }

    pub fn is_completed(&self) -> bool {
        self.verified_bytes >= self.total_bytes
    }
}

/// Latest tracker response, reported counts are untrusted and may be absent.
#[derive(Debug, Clone, Copy)]
pub struct TrackerObservation {
    pub success: bool,
    pub seeders: Option<u64>,
    pub leechers: Option<u64>,
    pub last_announce_unix: Option<u64>,
}

pub trait TorrentStatsProvider: Send + Sync {
    fn get(&self) -> TrackerCommsStats;
    /// Allow the session to wait for the peer stream to close before stopping.
    fn tracker_comms_started(&self, _comms: Weak<TrackerComms>) {}
    /// Last observed announce result, without exposing untrusted error text.
    fn tracker_result(
        &self,
        _url: &Url,
        _success: bool,
        _seeders: Option<u64>,
        _leechers: Option<u64>,
    ) {
    }
}

impl TorrentStatsProvider for () {
    fn get(&self) -> TrackerCommsStats {
        Default::default()
    }
}

type Sender = tokio::sync::mpsc::Sender<SocketAddr>;

enum SupportedTracker {
    Udp(Url),
    Http(Url),
}

impl std::fmt::Debug for SupportedTracker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SupportedTracker::Udp(u) => std::fmt::Display::fmt(u, f),
            SupportedTracker::Http(u) => std::fmt::Display::fmt(u, f),
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum UdpTrackerResolveResult {
    One(SocketAddr),
    Two(SocketAddrV4, SocketAddrV6),
}

async fn udp_tracker_to_socket_addrs(
    host: url::Host<&str>,
    port: u16,
) -> anyhow::Result<UdpTrackerResolveResult> {
    let res = match host {
        url::Host::Domain(name) => {
            // Use the first IPv4 and the first IPv6 addresses only.

            let mut v4: Option<SocketAddrV4> = None;
            let mut v6: Option<SocketAddrV6> = None;
            for addr in tokio::net::lookup_host((name, port))
                .await
                .with_context(|| format!("error looking up hostname {name}"))?
            {
                match (v4, v6, addr) {
                    (None, _, SocketAddr::V4(addr)) => v4 = Some(addr),
                    (_, None, SocketAddr::V6(addr)) => v6 = Some(addr),
                    _ => continue,
                }
            }
            let res = match (v4, v6) {
                (Some(v4), Some(v6)) => UdpTrackerResolveResult::Two(v4, v6),
                (Some(v4), None) => UdpTrackerResolveResult::One(v4.into()),
                (None, Some(v6)) => UdpTrackerResolveResult::One(v6.into()),
                _ => anyhow::bail!("zero addresses returned looking up {name}"),
            };
            trace!(?res, "resolved");
            res
        }
        url::Host::Ipv4(addr) => UdpTrackerResolveResult::One((addr, port).into()),
        url::Host::Ipv6(addr) => UdpTrackerResolveResult::One((addr, port).into()),
    };
    Ok(res)
}

impl TrackerComms {
    // TODO: fix too many args
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        info_hash: Id20,
        peer_id: Id20,
        trackers: HashSet<Url>,
        stats: Box<dyn TorrentStatsProvider>,
        force_interval: Option<Duration>,
        announce_port: u16,
        reqwest_client: reqwest::Client,
        udp_client: UdpTrackerClient,
        reannounce: tokio::sync::watch::Receiver<u64>,
        http_tracker_ids: Arc<parking_lot::RwLock<HashMap<Url, Vec<u8>>>>,
    ) -> Option<BoxStream<'static, SocketAddr>> {
        let trackers = trackers
            .into_iter()
            .filter_map(|t| match t.scheme() {
                "http" | "https" => Some(SupportedTracker::Http(t)),
                "udp" => Some(SupportedTracker::Udp(t)),
                _ => {
                    debug!("unsupported tracker URL scheme");
                    None
                }
            })
            .collect::<Vec<_>>();
        if trackers.is_empty() {
            debug!(?info_hash, "trackers list is empty");
            return None;
        }

        tracing::trace!(
            tracker_count = trackers.len(),
            "tracker monitors configured"
        );

        let (tx, mut rx) = tokio::sync::mpsc::channel::<SocketAddr>(16);

        let s = async_stream::stream! {
            use futures::StreamExt;
            let comms = Arc::new(Self {
                info_hash,
                peer_id,
                stats,
                force_tracker_interval: force_interval,
                tx,
                announce_port,
                reqwest_client,
                key: rand::random(),
                acknowledged_http: parking_lot::RwLock::new(HashSet::new()),
                http_tracker_ids,
                acknowledged_udp: parking_lot::RwLock::new(HashMap::new()),
                stream_closed: AtomicBool::new(false),
                stream_closed_notify: tokio::sync::Notify::new(),
            });
            struct StreamGuard(Arc<TrackerComms>);
            impl Drop for StreamGuard {
                fn drop(&mut self) {
                    self.0.stream_closed.store(true, Ordering::Release);
                    self.0.stream_closed_notify.notify_one();
                }
            }
            let _guard = StreamGuard(comms.clone());
            comms.stats.tracker_comms_started(Arc::downgrade(&comms));
            let mut futures = FuturesUnordered::new();
            for tracker in trackers {
                futures.push(comms.add_tracker(tracker, &udp_client, reannounce.clone()))
            }
            while !(futures.is_empty()) {
                tokio::select! {
                    addr = rx.recv() => {
                        if let Some(addr) = addr {
                            yield addr;
                        }
                    }
                    e = futures.next(), if !futures.is_empty() => {
                        if let Some(Err(_)) = e {
                            debug!("tracker monitor stopped with an error");
                        }
                    }
                }
            }
        };

        Some(s.boxed())
    }

    /// Capture counters before the torrent is paused or removed from the session.
    pub fn snapshot_for_stop(&self) -> TrackerCommsStats {
        self.stats.get()
    }

    /// Once the peer stream has been canceled, attempt a bounded stop for each
    /// destination that acknowledged a started announce. No work is detached.
    pub async fn stop_after_stream_closed(&self, udp: &UdpTrackerClient, stats: TrackerCommsStats) {
        let work = async {
            loop {
                let notified = self.stream_closed_notify.notified();
                if self.stream_closed.load(Ordering::Acquire) {
                    break;
                }
                notified.await;
            }
            let http = self
                .acknowledged_http
                .read()
                .iter()
                .cloned()
                .collect::<Vec<_>>();
            let udp_addresses = self
                .acknowledged_udp
                .read()
                .iter()
                .flat_map(|(url, addresses)| addresses.iter().map(move |addr| (url.clone(), *addr)))
                .collect::<Vec<_>>();
            let http_work = http.iter().map(|url| async {
                let _ = self
                    .tracker_one_request_http(
                        url,
                        Some(tracker_comms_http::TrackerRequestEvent::Stopped),
                        &stats,
                    )
                    .await;
            });
            let udp_work = udp_addresses.iter().map(|(url, address)| async {
                let _ = self
                    .tracker_one_request_udp(
                        Some(url),
                        *address,
                        udp,
                        &stats,
                        tracker_comms_udp::EVENT_STOPPED,
                    )
                    .await;
            });
            tokio::join!(
                futures::future::join_all(http_work),
                futures::future::join_all(udp_work)
            );
        };
        let _ = tokio::time::timeout(Duration::from_secs(3), work).await;
    }

    fn add_tracker(
        &self,
        url: SupportedTracker,
        client: &UdpTrackerClient,
        reannounce: tokio::sync::watch::Receiver<u64>,
    ) -> Either<
        impl std::future::Future<Output = anyhow::Result<()>> + '_ + Send,
        impl std::future::Future<Output = anyhow::Result<()>> + '_ + Send,
    > {
        let info_hash = self.info_hash;
        match url {
            SupportedTracker::Udp(url) => {
                let span = debug_span!(parent: None, "udp_tracker", info_hash = ?info_hash);
                self.task_single_tracker_monitor_udp(url, client.clone(), reannounce)
                    .instrument(span)
                    .right_future()
            }
            SupportedTracker::Http(url) => {
                let span = debug_span!(
                    parent: None,
                    "http_tracker",
                    info_hash = ?info_hash
                );
                self.task_single_tracker_monitor_http(url, reannounce)
                    .instrument(span)
                    .left_future()
            }
        }
    }

    async fn task_single_tracker_monitor_http(
        &self,
        tracker_url: Url,
        mut reannounce: tokio::sync::watch::Receiver<u64>,
    ) -> anyhow::Result<()> {
        trace!("starting tracker monitor");
        let mut last_success_complete: Option<bool> = None;

        loop {
            let (interval, complete) = (|| async {
                // Re-read on every retry; a failed request can be delayed long
                // enough for a recheck or completion to change the state.
                let stats = self.stats.get();
                let complete = stats.is_completed();
                let event = match last_success_complete {
                    None => Some(tracker_comms_http::TrackerRequestEvent::Started),
                    Some(false) if complete => {
                        Some(tracker_comms_http::TrackerRequestEvent::Completed)
                    }
                    _ => None,
                };
                let interval = self
                    .tracker_one_request_http(&tracker_url, event, &stats)
                    .await?;
                Ok::<_, anyhow::Error>((interval, complete))
            })
            .retry(
                ExponentialBuilder::new()
                    .without_max_times()
                    .with_jitter()
                    .with_factor(2.)
                    .with_min_delay(Duration::from_secs(10))
                    .with_max_delay(Duration::from_secs(600)),
            )
            .notify(|_err, retry_in| {
                self.stats.tracker_result(&tracker_url, false, None, None);
                debug!(?retry_in, "tracker request failed");
            })
            .await
            .context("this shouldn't fail")?;

            last_success_complete = Some(complete);
            let interval = self.force_tracker_interval.unwrap_or(interval);
            debug!("sleeping for {:?} after calling tracker", interval);
            tokio::select! {
                _ = tokio::time::sleep(interval) => {},
                changed = reannounce.changed() => {
                    if changed.is_err() { tokio::time::sleep(interval).await; }
                },
            }
        }
    }

    async fn tracker_one_request_http(
        &self,
        tracker_url: &Url,
        event: Option<tracker_comms_http::TrackerRequestEvent>,
        stats: &TrackerCommsStats,
    ) -> anyhow::Result<Duration> {
        let tracker_id = self.http_tracker_ids.read().get(tracker_url).cloned();
        let request = tracker_comms_http::TrackerRequest {
            info_hash: &self.info_hash,
            peer_id: &self.peer_id,
            port: self.announce_port,
            uploaded: stats.uploaded_bytes,
            downloaded: stats.downloaded_bytes,
            left: stats.get_left_to_download_bytes(),
            compact: true,
            no_peer_id: false,
            event,
            ip: None,
            numwant: matches!(
                event,
                Some(tracker_comms_http::TrackerRequestEvent::Stopped)
            )
            .then_some(0),
            key: Some(self.key),
            trackerid: tracker_id.as_deref(),
        };

        let mut url = tracker_url.clone();

        let mut queries = request.as_querystring();
        if let Some(url_query) = url.query() {
            queries.push_str(&format!("&{}", url_query));
        }
        url.set_query(Some(&queries));

        let response: reqwest::Response = self
            .reqwest_client
            .get(url)
            .timeout(Duration::from_secs(30))
            .send()
            .await?;
        if !response.status().is_success() {
            anyhow::bail!("tracker responded with {:?}", response.status());
        }
        let bytes = read_bounded_tracker_body(response).await?;
        validate_tracker_bencode(&bytes)?;
        if let Ok((error, _)) =
            bencode::from_bytes_with_rest::<tracker_comms_http::TrackerError>(&bytes)
        {
            anyhow::bail!(
                "tracker returned failure. Failure reason: {}",
                error.failure_reason
            )
        };
        let response = bencode::from_bytes_with_rest::<tracker_comms_http::TrackerResponse>(&bytes)
            .map_err(|e| {
                tracing::trace!("error deserializing tracker response");
                e.into_kind()
            })?
            .0;

        if let Some(id) = response.tracker_id.as_ref() {
            let id: &[u8] = id.as_ref();
            if id.len() <= MAX_TRACKER_ID_BYTES {
                self.http_tracker_ids.write().insert(tracker_url.clone(), id.to_vec());
            }
        }
        if matches!(
            event,
            Some(tracker_comms_http::TrackerRequestEvent::Started)
        ) {
            self.acknowledged_http.write().insert(tracker_url.clone());
        }
        self.stats
            .tracker_result(tracker_url, true, response.complete, response.incomplete);
        if !matches!(
            event,
            Some(tracker_comms_http::TrackerRequestEvent::Stopped)
        ) {
            for peer in response.iter_peers().take(MAX_PEERS_PER_ANNOUNCE) {
                self.tx.send(peer).await?;
            }
        }
        // The recommended interval and minimum are distinct: choosing the
        // minimum when it is smaller would announce earlier than recommended.
        // Match the UDP floor so a hostile zero interval cannot spin.
        let interval = response.interval.max(response.min_interval.unwrap_or(0)).max(5);
        Ok(Duration::from_secs(interval))
    }

    async fn task_single_tracker_monitor_udp(
        &self,
        url: Url,
        client: UdpTrackerClient,
        mut reannounce: tokio::sync::watch::Receiver<u64>,
    ) -> anyhow::Result<()> {
        if url.scheme() != "udp" {
            bail!("expected UDP scheme in {}", url);
        }
        let (host, port) = (
            url.host().context("missing host")?,
            url.port().context("missing port")?,
        );

        let mut sleep_interval: Option<Duration> = None;
        let mut prev_addrs: Option<UdpTrackerResolveResult> = None;
        // Each resolved socket is a distinct announce destination; a success
        // at one cannot acknowledge a failed started/completed at another.
        // Retain only the current resolver results to keep memory bounded and
        // treat a changed destination as a new tracker session.
        let mut last_success: HashMap<SocketAddr, bool> = HashMap::new();
        loop {
            if let Some(i) = sleep_interval {
                trace!(interval=?sleep_interval, "sleeping");
                tokio::select! {
                    _ = tokio::time::sleep(i) => {},
                    changed = reannounce.changed() => {
                        if changed.is_err() { tokio::time::sleep(i).await; }
                    },
                }
            }

            // This should retry forever until the addrs are resolved.
            let addrs = (async || {
                udp_tracker_to_socket_addrs(host.clone(), port)
                    .instrument(trace_span!("resolve"))
                    .await
                    .or_else(|err| prev_addrs.ok_or(err))
            })
            .retry(
                ExponentialBuilder::new()
                    .without_max_times()
                    .with_max_delay(Duration::from_secs(60))
                    .with_jitter(),
            )
            .notify(|_err, retry| {
                self.stats.tracker_result(&url, false, None, None);
                debug!(retry_in=?retry, "tracker resolution failed");
            })
            .await
            .context("this shouldn't happen: failed resolving tracker addrs")?;

            prev_addrs = Some(addrs);
            let stats = self.stats.get();
            let complete = stats.is_completed();
            let current = match addrs {
                UdpTrackerResolveResult::One(addr) => vec![addr],
                UdpTrackerResolveResult::Two(v4, v6) => vec![v4.into(), v6.into()],
            };
            last_success.retain(|address, _| current.contains(address));
            self.acknowledged_udp
                .write()
                .entry(url.clone())
                .or_default()
                .retain(|address| current.contains(address));
            let event_for = |addr: &SocketAddr| match last_success.get(addr) {
                None => tracker_comms_udp::EVENT_STARTED,
                Some(false) if complete => tracker_comms_udp::EVENT_COMPLETED,
                _ => tracker_comms_udp::EVENT_NONE,
            };

            match addrs {
                UdpTrackerResolveResult::One(addr) => {
                    let event = event_for(&addr);
                    match self
                        .tracker_one_request_udp(Some(&url), addr, &client, &stats, event)
                        .instrument(trace_span!("udp request", ?addr))
                        .await
                    {
                        Ok((sleep, seeders, leechers)) => {
                            self.stats
                                .tracker_result(&url, true, Some(seeders), Some(leechers));
                            last_success.insert(addr, complete);
                            sleep_interval = Some(self.force_tracker_interval.unwrap_or(sleep));
                        }
                        Err(_) => {
                            self.stats.tracker_result(&url, false, None, None);
                            sleep_interval = Some(sleep_interval.unwrap_or(Duration::from_secs(60)))
                        }
                    }
                }
                UdpTrackerResolveResult::Two(v4, v6) => {
                    let addr4 = SocketAddr::from(v4);
                    let addr6 = SocketAddr::from(v6);
                    let event4 = event_for(&addr4);
                    let event6 = event_for(&addr6);
                    let (r4, r6) = tokio::join!(
                        self.tracker_one_request_udp(Some(&url), addr4, &client, &stats, event4)
                            .instrument(trace_span!("udp request", addr=?v4)),
                        self.tracker_one_request_udp(Some(&url), addr6, &client, &stats, event6)
                            .instrument(trace_span!("udp request", addr=?v6))
                    );
                    if r4.is_ok() {
                        last_success.insert(addr4, complete);
                    }
                    if r6.is_ok() {
                        last_success.insert(addr6, complete);
                    }
                    let result = r4.or(r6).ok();
                    if let Some((_, seeders, leechers)) = result {
                        self.stats
                            .tracker_result(&url, true, Some(seeders), Some(leechers));
                    } else {
                        self.stats.tracker_result(&url, false, None, None);
                    }
                    let interval = result
                        .map(|(interval, _, _)| interval)
                        .or(sleep_interval)
                        .unwrap_or(Duration::from_secs(60));
                    sleep_interval = Some(self.force_tracker_interval.unwrap_or(interval));
                }
            }
        }
    }

    async fn tracker_one_request_udp(
        &self,
        tracker_url: Option<&Url>,
        addr: SocketAddr,
        client: &UdpTrackerClient,
        stats: &TrackerCommsStats,
        event: u32,
    ) -> anyhow::Result<(Duration, u64, u64)> {
        use tracker_comms_udp::*;

        let request = AnnounceFields {
            info_hash: self.info_hash,
            peer_id: self.peer_id,
            downloaded: stats.downloaded_bytes,
            left: stats.get_left_to_download_bytes(),
            uploaded: stats.uploaded_bytes,
            event,
            key: self.key,
            port: self.announce_port,
            url_data: tracker_url
                .map(|url| {
                    let mut data = url.path().as_bytes().to_vec();
                    if let Some(query) = url.query() {
                        data.push(b'?');
                        data.extend_from_slice(query.as_bytes());
                    }
                    data
                })
                .unwrap_or_default(),
        };

        match client.announce(addr, request).await {
            Ok(response) => {
                // Acknowledgment is recorded before forwarding peers, since a
                // full peer channel can otherwise delay monitor cancellation.
                if event == EVENT_STARTED {
                    if let Some(url) = tracker_url {
                        self.acknowledged_udp
                            .write()
                            .entry(url.clone())
                            .or_default()
                            .insert(addr);
                    }
                }
                trace!(len = response.addrs.len(), "received announce response");
                if event != EVENT_STOPPED {
                    for addr in response.addrs.into_iter().take(MAX_PEERS_PER_ANNOUNCE) {
                        self.tx.send(addr).await.context("rx closed")?;
                    }
                }
                let sleep = response.interval.max(5);
                let sleep = Duration::from_secs(sleep as u64);
                Ok((sleep, response.seeders.into(), response.leechers.into()))
            }
            Err(e) => {
                debug!(?addr, "error reading announce response");
                Err(e)
            }
        }
    }
}

#[cfg(test)]
mod getrix_limits_tests {
    use super::*;
    #[test]
    fn http_interval_respects_recommended_and_minimum_without_busy_loop() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let bodies = [
            "d8:intervali60e12:min intervali10e5:peers0:e",
            "d8:intervali60e12:min intervali90e5:peers0:e",
            "d8:intervali0e5:peers0:e",
        ];
        let server = std::thread::spawn(move || {
            for body in bodies {
                let (mut conn, _) = listener.accept().unwrap();
                conn.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
                let mut request = [0u8; 4096];
                conn.read(&mut request).unwrap();
                write!(conn, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body).unwrap();
            }
        });
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let (tx, _rx) = tokio::sync::mpsc::channel(16);
            let comms = TrackerComms {
                info_hash: Id20::new([1; 20]), peer_id: Id20::new([2; 20]),
                stats: Box::new(()), force_tracker_interval: None, tx,
                announce_port: 6881, reqwest_client: reqwest::Client::builder().no_proxy().build().unwrap(),
                key: 123, acknowledged_http: parking_lot::RwLock::new(HashSet::new()),
                http_tracker_ids: Arc::new(parking_lot::RwLock::new(HashMap::new())),
                acknowledged_udp: parking_lot::RwLock::new(HashMap::new()),
                stream_closed: AtomicBool::new(false), stream_closed_notify: tokio::sync::Notify::new(),
            };
            let url = Url::parse(&format!("http://{addr}/announce")).unwrap();
            for expected in [60, 90, 5] {
                let actual = comms.tracker_one_request_http(&url, None, &TrackerCommsStats::default()).await.unwrap();
                assert_eq!(actual, Duration::from_secs(expected));
            }
        });
        server.join().unwrap();
    }

    #[test]
    fn http_tracker_ids_are_encoded_retained_and_isolated_per_url() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let mut requests = Vec::new();
            for index in 0..6 {
                let (mut conn, _) = listener.accept().unwrap();
                conn.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
                let mut request = [0u8; 4096];
                let n = conn.read(&mut request).unwrap();
                requests.push(String::from_utf8(request[..n].to_vec()).unwrap());
                let body = match index {
                    0 => b"d8:intervali60e5:peers0:10:tracker id3:A&\xffe".to_vec(),
                    1 => b"d8:intervali60e5:peers0:10:tracker id1:Be".to_vec(),
                    3 => {
                        let mut body = format!("d8:intervali60e5:peers0:10:tracker id{}:", MAX_TRACKER_ID_BYTES + 1).into_bytes();
                        body.extend(vec![b'x'; MAX_TRACKER_ID_BYTES + 1]);
                        body.push(b'e');
                        body
                    },
                    _ => b"d8:intervali60e5:peers0:e".to_vec(),
                };
                write!(conn, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).unwrap();
                conn.write_all(&body).unwrap();
            }
            requests
        });
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let (tx, _rx) = tokio::sync::mpsc::channel(16);
            let comms = TrackerComms {
                info_hash: Id20::new([1; 20]), peer_id: Id20::new([2; 20]),
                stats: Box::new(()), force_tracker_interval: None, tx,
                announce_port: 6881, reqwest_client: reqwest::Client::builder().no_proxy().build().unwrap(),
                key: 123, acknowledged_http: parking_lot::RwLock::new(HashSet::new()),
                http_tracker_ids: Arc::new(parking_lot::RwLock::new(HashMap::new())),
                acknowledged_udp: parking_lot::RwLock::new(HashMap::new()),
                stream_closed: AtomicBool::new(false), stream_closed_notify: tokio::sync::Notify::new(),
            };
            let a = Url::parse(&format!("http://{addr}/a")).unwrap();
            let b = Url::parse(&format!("http://{addr}/b")).unwrap();
            let stats = TrackerCommsStats::default();
            for (url, event) in [(&a, None), (&b, None), (&a, None), (&a, None), (&a, Some(tracker_comms_http::TrackerRequestEvent::Stopped)), (&b, None)] {
                comms.tracker_one_request_http(url, event, &stats).await.unwrap();
            }
        });
        let requests = server.join().unwrap();
        assert!(!requests[0].contains("trackerid="));
        assert!(!requests[1].contains("trackerid="));
        assert!(requests[2].contains("trackerid=A%26%FF"), "{:?}", requests[2]);
        assert!(requests[3].contains("trackerid=A%26%FF"));
        assert!(requests[4].contains("trackerid=A%26%FF"));
        assert!(requests[5].contains("trackerid=B"));
    }

    #[test]
    fn stopped_http_announce_requests_no_peers_and_discards_response_peers() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            conn.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let mut request = [0u8; 4096];
            let n = conn.read(&mut request).unwrap();
            let body = b"d8:intervali60e5:peers6:\x7f\x00\x00\x01\x1a\xe1e";
            write!(
                conn,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .unwrap();
            conn.write_all(body).unwrap();
            String::from_utf8(request[..n].to_vec()).unwrap()
        });
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (request, no_peers) = rt.block_on(async {
            let (tx, mut rx) = tokio::sync::mpsc::channel(16);
            let comms = TrackerComms {
                info_hash: Id20::new([1u8; 20]),
                peer_id: Id20::new([2u8; 20]),
                stats: Box::new(()),
                force_tracker_interval: None,
                tx,
                announce_port: 6881,
                reqwest_client: reqwest::Client::builder().no_proxy().build().unwrap(),
                key: 123,
                acknowledged_http: parking_lot::RwLock::new(HashSet::new()),
                http_tracker_ids: Arc::new(parking_lot::RwLock::new(HashMap::new())),
                acknowledged_udp: parking_lot::RwLock::new(HashMap::new()),
                stream_closed: AtomicBool::new(false),
                stream_closed_notify: tokio::sync::Notify::new(),
            };
            let url = Url::parse(&format!("http://{addr}/announce")).unwrap();
            let stats = TrackerCommsStats {
                downloaded_bytes: 17,
                uploaded_bytes: 4,
                verified_bytes: 20,
                total_bytes: 50,
                ..Default::default()
            };
            comms
                .tracker_one_request_http(
                    &url,
                    Some(tracker_comms_http::TrackerRequestEvent::Stopped),
                    &stats,
                )
                .await
                .unwrap();
            (server.join().unwrap(), rx.try_recv().is_err())
        });
        assert!(request.contains("event=stopped"));
        assert!(request.contains("numwant=0"));
        assert!(
            request.contains("downloaded=17")
                && request.contains("uploaded=4")
                && request.contains("left=30")
        );
        assert!(no_peers);
    }

    #[test]
    fn stopped_udp_announce_discards_response_peers() {
        let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let addr = socket.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let mut buf = [0u8; 1024];
            for expected in [0u32, 1u32] {
                let (size, peer) = socket.recv_from(&mut buf).unwrap();
                assert!(peer.ip().is_loopback());
                assert_eq!(u32::from_be_bytes(buf[8..12].try_into().unwrap()), expected);
                let mut response = expected.to_be_bytes().to_vec();
                response.extend_from_slice(&buf[12..16]);
                if expected == 0 {
                    response.extend_from_slice(&42u64.to_be_bytes());
                } else {
                    assert_eq!(size, 98);
                    assert_eq!(
                        u32::from_be_bytes(buf[80..84].try_into().unwrap()),
                        tracker_comms_udp::EVENT_STOPPED
                    );
                    assert_eq!(i32::from_be_bytes(buf[92..96].try_into().unwrap()), 0);
                    response.extend_from_slice(&60u32.to_be_bytes());
                    response.extend_from_slice(&0u32.to_be_bytes());
                    response.extend_from_slice(&1u32.to_be_bytes());
                    response.extend_from_slice(&[127, 0, 0, 1, 0x1a, 0xe1]);
                }
                socket.send_to(&response, peer).unwrap();
            }
        });
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let token = tokio_util::sync::CancellationToken::new();
            let client = UdpTrackerClient::new(token.clone(), None).await.unwrap();
            let (tx, mut rx) = tokio::sync::mpsc::channel(16);
            let comms = TrackerComms {
                info_hash: Id20::new([1u8; 20]),
                peer_id: Id20::new([2u8; 20]),
                stats: Box::new(()),
                force_tracker_interval: None,
                tx,
                announce_port: 6881,
                reqwest_client: reqwest::Client::builder().no_proxy().build().unwrap(),
                key: 123,
                acknowledged_http: parking_lot::RwLock::new(HashSet::new()),
                http_tracker_ids: Arc::new(parking_lot::RwLock::new(HashMap::new())),
                acknowledged_udp: parking_lot::RwLock::new(HashMap::new()),
                stream_closed: AtomicBool::new(false),
                stream_closed_notify: tokio::sync::Notify::new(),
            };
            comms
                .tracker_one_request_udp(
                    None,
                    addr,
                    &client,
                    &TrackerCommsStats::default(),
                    tracker_comms_udp::EVENT_STOPPED,
                )
                .await
                .unwrap();
            assert!(rx.try_recv().is_err());
            token.cancel();
        });
        server.join().unwrap();
    }

    #[test]
    fn udp_start_ack_is_recorded_before_peer_channel_backpressure() {
        let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let addr = socket.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let mut buf = [0u8; 1024];
            for expected in [0u32, 1u32] {
                let (_, peer) = socket.recv_from(&mut buf).unwrap();
                let action = u32::from_be_bytes(buf[8..12].try_into().unwrap());
                assert_eq!(action, expected);
                let mut response = action.to_be_bytes().to_vec();
                response.extend_from_slice(&buf[12..16]);
                if action == 0 {
                    response.extend_from_slice(&42u64.to_be_bytes());
                } else {
                    response.extend_from_slice(&60u32.to_be_bytes());
                    response.extend_from_slice(&0u32.to_be_bytes());
                    response.extend_from_slice(&0u32.to_be_bytes());
                    response
                        .extend_from_slice(&[127, 0, 0, 1, 0x1a, 0xe1, 127, 0, 0, 1, 0x1a, 0xe2]);
                }
                socket.send_to(&response, peer).unwrap();
            }
        });
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let token = tokio_util::sync::CancellationToken::new();
            let client = UdpTrackerClient::new(token.clone(), None).await.unwrap();
            let (tx, _rx) = tokio::sync::mpsc::channel(1);
            let comms = TrackerComms {
                info_hash: Id20::new([1; 20]),
                peer_id: Id20::new([2; 20]),
                stats: Box::new(()),
                force_tracker_interval: None,
                tx,
                announce_port: 6881,
                reqwest_client: reqwest::Client::builder().no_proxy().build().unwrap(),
                key: 123,
                acknowledged_http: parking_lot::RwLock::new(HashSet::new()),
                http_tracker_ids: Arc::new(parking_lot::RwLock::new(HashMap::new())),
                acknowledged_udp: parking_lot::RwLock::new(HashMap::new()),
                stream_closed: AtomicBool::new(false),
                stream_closed_notify: tokio::sync::Notify::new(),
            };
            let url = Url::parse(&format!("udp://{addr}/announce")).unwrap();
            assert!(
                tokio::time::timeout(
                    Duration::from_millis(300),
                    comms.tracker_one_request_udp(
                        Some(&url),
                        addr,
                        &client,
                        &TrackerCommsStats::default(),
                        tracker_comms_udp::EVENT_STARTED
                    )
                )
                .await
                .is_err()
            );
            assert!(
                comms
                    .acknowledged_udp
                    .read()
                    .get(&url)
                    .unwrap()
                    .contains(&addr)
            );
            token.cancel();
        });
        server.join().unwrap();
    }

    #[test]
    fn tracker_monitor_logs_do_not_expose_passkeys() {
        use tracing::{
            Event, Metadata, Subscriber,
            field::{Field, Visit},
            span::{Attributes, Id, Record},
        };
        #[derive(Clone)]
        struct Capture(std::sync::Arc<std::sync::Mutex<String>>);
        struct Visitor(Capture);
        impl Visit for Visitor {
            fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
                use std::fmt::Write;
                let _ = write!(self.0.0.lock().unwrap(), "{}={:?} ", field.name(), value);
            }
        }
        impl Subscriber for Capture {
            fn enabled(&self, metadata: &Metadata<'_>) -> bool {
                metadata.target().starts_with("librqbit_tracker_comms")
            }
            fn new_span(&self, attrs: &Attributes<'_>) -> Id {
                attrs.record(&mut Visitor(self.clone()));
                Id::from_u64(1)
            }
            fn record(&self, _id: &Id, values: &Record<'_>) {
                values.record(&mut Visitor(self.clone()));
            }
            fn record_follows_from(&self, _id: &Id, _follows: &Id) {}
            fn event(&self, event: &Event<'_>) {
                event.record(&mut Visitor(self.clone()));
            }
            fn enter(&self, _id: &Id) {}
            fn exit(&self, _id: &Id) {}
        }
        let sink = Capture(Default::default());
        let _guard = tracing::subscriber::set_default(sink.clone());
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        let url = Url::parse(&format!("http://{addr}/secret-passkey?token=secret-query")).unwrap();
        let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let udp_addr = socket.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let mut request = [0u8; 1024];
            let (_, peer) = socket.recv_from(&mut request).unwrap();
            let mut response = 3u32.to_be_bytes().to_vec();
            response.extend_from_slice(&request[12..16]);
            response.extend_from_slice(b"secret-udp-echo");
            socket.send_to(&response, peer).unwrap();
        });
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let token = tokio_util::sync::CancellationToken::new();
            let udp = UdpTrackerClient::new(token.clone(), None).await.unwrap();
            let (_, rx) = tokio::sync::watch::channel(0u64);
            let mut stream = TrackerComms::start(
                Id20::new([1; 20]),
                Id20::new([2; 20]),
                [url].into_iter().collect(),
                Box::new(()),
                None,
                6881,
                reqwest::Client::builder().no_proxy().build().unwrap(),
                udp.clone(),
                rx,
                Arc::new(parking_lot::RwLock::new(HashMap::new())),
            )
            .unwrap();
            use futures::StreamExt;
            let _ = tokio::time::timeout(Duration::from_millis(300), stream.next()).await;
            drop(stream);
            let fields = tracker_comms_udp::AnnounceFields {
                info_hash: Id20::new([1; 20]),
                peer_id: Id20::new([2; 20]),
                downloaded: 0,
                left: 1,
                uploaded: 0,
                event: tracker_comms_udp::EVENT_STARTED,
                key: 123,
                port: 6881,
                url_data: Vec::new(),
            };
            assert!(udp.announce(udp_addr, fields).await.is_err());
            token.cancel();
        });
        server.join().unwrap();
        let logs = sink.0.lock().unwrap().clone();
        assert!(
            !logs.contains("secret-passkey")
                && !logs.contains("secret-query")
                && !logs.contains("secret-udp-echo"),
            "tracker credentials appeared in logs: {logs}"
        );
    }

    #[test]
    fn response_body_cap_covers_declared_and_streamed_lengths() {
        use std::io::{Read, Write};
        for (length, declared, expected_ok) in [
            (MAX_HTTP_TRACKER_BYTES, false, true),
            (MAX_HTTP_TRACKER_BYTES + 1, false, false),
            (MAX_HTTP_TRACKER_BYTES + 1, true, false),
        ] {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let server = std::thread::spawn(move || {
                let (mut conn, _) = listener.accept().unwrap();
                let mut request = [0; 2048];
                let _ = conn.read(&mut request);
                let header = if declared {
                    format!("HTTP/1.0 200 OK\r\nContent-Length: {length}\r\n\r\n")
                } else {
                    "HTTP/1.0 200 OK\r\n\r\n".to_owned()
                };
                let _ = conn.write_all(header.as_bytes());
                let _ = conn.write_all(&vec![b'x'; length]);
            });
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let result = rt.block_on(async {
                let response = reqwest::Client::new()
                    .get(format!("http://{addr}/"))
                    .send()
                    .await
                    .unwrap();
                read_bounded_tracker_body(response).await
            });
            assert_eq!(result.is_ok(), expected_ok);
            if expected_ok {
                assert_eq!(result.unwrap().len(), length);
            }
            server.join().unwrap();
        }
    }

    #[test]
    fn rejects_deep_truncated_and_overpopulated_responses() {
        assert!(validate_tracker_bencode(b"d8:intervali60e5:peers0:e").is_ok());
        let deep = [
            vec![b'l'; MAX_TRACKER_DEPTH + 2],
            vec![b'e'; MAX_TRACKER_DEPTH + 2],
        ]
        .concat();
        assert!(validate_tracker_bencode(&deep).is_err());
        assert!(validate_tracker_bencode(b"d1:a9999999999999999999999999999999:xe").is_err());
        assert!(validate_tracker_bencode(b"d1:ali1eeeextra").is_err());
        assert!(validate_tracker_bencode(b"d1:ali1ee").is_err());
        let mut many = vec![b'l'];
        for _ in 0..MAX_TRACKER_ELEMENTS {
            many.extend_from_slice(b"0:");
        }
        many.push(b'e');
        assert!(validate_tracker_bencode(&many).is_err());
    }
}
