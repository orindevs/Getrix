// Shapes mirror crates/dm-store rows, crates/dm-api dispatch payloads
// and the Tauri shell commands in app/src-tauri/src/main.rs.

export type DownloadState =
  | "queued"
  | "probing"
  | "downloading"
  | "paused"
  | "merging"
  | "verifying"
  | "completed"
  | "failed"
  | "cancelled";

export interface DmErrorJson {
  code: string;
  message: string;
  hint?: string | null;
}

export interface DownloadRow {
  id: string;
  url: string;
  final_url: string | null;
  referer: string | null;
  headers_json: string | null;
  cookies_ref: string | null;
  save_path: string;
  filename: string | null;
  size: number | null;
  downloaded: number;
  state: DownloadState;
  error: DmErrorJson | null;
  category_id: string | null;
  queue_id: string;
  priority: number;
  position: number;
  checksum_expected: string | null;
  checksum_actual: string | null;
  source: string;
  torrent?: { state: "fetching_metadata" | "checking" | "downloading" | "seeding" | "paused" | "error"; downloaded: number; uploaded: number; down_speed: number; up_speed: number; peers: number; error: string | null };
  etag: string | null;
  last_modified: string | null;
  connections: number;
  speed_limit_bps: number;
  auto_start: boolean;
  created_at: number;
  updated_at: number;
}

export interface SegmentRow {
  download_id: string;
  idx: number;
  start: number;
  end: number;
  downloaded: number;
}

export interface QueueRow {
  id: string;
  name: string;
  parallel_limit: number;
  speed_limit_bps: number;
  position: number;
}

/** Weekly start window. Minutes are local, starting at Monday 00:00. */
export interface ScheduleWindow {
  id: string;
  queue_id: string | null;
  window: { start: number; duration: number };
  enabled: boolean;
  created_at: number;
}

export interface BandwidthProfile {
  id: string;
  name: string;
  speed_limit_bps: number;
  created_at: number;
}
export interface BandwidthWindow extends ScheduleWindow {
  profile_id: string;
  profile_name: string;
  speed_limit_bps: number;
}

export interface CategoryRow {
  id: string;
  name: string;
  save_path: string | null;
  position: number;
}

export type PatternType = "host_suffix" | "host_contains" | "url_contains" | "extension";

export interface RuleRow {
  id: string;
  name: string;
  pattern_type: PatternType;
  pattern: string;
  category_id: string | null;
  queue_id: string | null;
  connections: number | null;
  speed_limit_bps: number | null;
  enabled: boolean;
}

export interface BackendSettings {
  auto_resume: boolean;
  max_parallel: number;
  global_speed_limit_bps: number;
  torrent_listen_port: number;
  torrent_dht_enabled: boolean;
  default_connections: number;
  default_save_path: string;
  on_complete: string;
  auto_extract: boolean;
  /** Days of history search archive to keep; 0 = forever. */
  history_retention_days: number;
  /** Global proxy URL (http/https/socks5/socks5h); "" = direct. */
  proxy_url: string;
}

export interface ProbeResult {
  final_url: string;
  total: number | null;
  accepts_ranges: boolean;
  etag: string | null;
  last_modified: string | null;
  filename_hint: string | null;
}

/** Raw snapshot emitted by the shell (rows + optional selected segments). */
export interface RawSnapshot {
  downloads: DownloadRow[];
  total: number;
  segments?: SegmentRow[];
  selected_id?: string;
}

export interface StartupState {
  ready: boolean;
  error: string | null;
  safeMode: boolean;
  stepsDone: string[];
  interrupted: number;
}

export interface AppInfo {
  version: string;
  platform: string;
  linux: boolean;
  safeMode: boolean;
  dataDir: string;
  dbPath: string;
}

export interface BrowserEntry {
  manifest: boolean;
  path?: string;
  note?: string;
  detected?: boolean;
}

export interface BrowserStatus {
  /** Host platform ("windows" | "macos" | "linux" | "other"); gates platform-only rows. */
  platform?: string;
  /** Live heartbeat of the browser extension (native-host push polls).
   *  `browsers` holds per-browser last-seen for browsers whose extension
   *  identified itself; a missing key means no identified contact yet,
   *  in which case only the aggregate above is known (label honestly). */
  extension?: {
    connected: boolean;
    last_seen_secs?: number | null;
    browsers?: Record<string, { connected: boolean; last_seen_secs?: number | null }>;
  };
  bridge?: { mode: "sidecar" | "app" | "missing"; path?: string; note?: string };
  chrome?: BrowserEntry;
  firefox?: BrowserEntry;
  firefox_flatpak?: BrowserEntry;
  firefox_snap?: BrowserEntry;
  chrome_flatpak?: BrowserEntry;
  brave?: BrowserEntry;
  vivaldi?: BrowserEntry;
  edge?: BrowserEntry;
  opera?: BrowserEntry;
  chromium?: BrowserEntry;
  safari: { available: boolean; note?: string };
}

/** View model: a row plus client-derived speed/ETA (docs/08 §5 adapter). */
export interface ViewDownload extends DownloadRow {
  name: string;
  progress: number | null; // 0..1; null when the total is unknown
  speedBps: number | null;
  etaSeconds: number | null;
}

export type ExternalTorrent = { kind: "magnet"; url: string } | { kind: "file"; name: string; bytes: number[] };

export type UiEvent =
  | { type: "external_torrent"; input: ExternalTorrent }
  | { type: "external_torrent_rejected"; count: number }
  | { type: "external_torrent_delivery_error"; retrying: boolean }
  | { type: "clipboard_url_detected"; url: string }
  | { type: "file_drop_unsupported" }
  | { type: "download_completed"; names: string[]; ids: string[]; count: number }
  | { type: "download_failed"; names: string[]; count: number }
  | { type: "notification_action"; action: string; ids: string[] }
  | { type: "deep_link_add"; url: string }
  | { type: "deep_link_overflow"; count: number }
  | { type: "deep_link_delivery_error"; retrying: boolean }
  | { type: "open_add_dialog" }
  | { type: "add_dialog_delivery_error"; retrying: boolean }
  | { type: "tray_open_download"; id: string }
  | { type: "tray_navigation_status"; status: "ready" | "retrying" | "unavailable" }
  | { type: "event_listener_error"; event: "clipboard suggestions" | "completion notices" | "failure notices" | "notification actions" };

export type MotionPref = "full" | "reduced" | "off";
export type ThemePref = "dark" | "light" | "system";
export type ModePref = "simple" | "advanced";
export type DensityPref = "comfortable" | "compact";

export type ViewName =
  | "downloads"
  | "settings"
  | "queues"
  | "rules"
  | "history"
  | "media"
  | "torrents"
  | "scheduler";

export type SidebarFilter =
  | { kind: "all" }
  | { kind: "unfinished" }
  | { kind: "state"; state: DownloadState }
  | { kind: "category"; id: string }
  | { kind: "queue"; id: string };

// A named search query saved from the toolbar and shown under Saved views.
export interface SavedFilter {
  id: string;
  name: string;
  query: string;
  pinned?: boolean;
}

export interface LogEntry {
  t: number;
  text: string;
}

/* Media: probe results, Delegate jobs, components. */

export interface MediaFormat {
  format_id: string | null;
  ext: string | null;
  width: number | null;
  height: number | null;
  fps: number | null;
  resolution: string | null;
  vcodec: string | null;
  acodec: string | null;
  tbr: number | null;
  abr: number | null;
  vbr: number | null;
  filesize: number | null;
  filesize_approx: number | null;
  protocol: string | null;
  format_note: string | null;
  language: string | null;
  /** Computed by the backend: video with no audio track. */
  video_only?: boolean;
  /** Computed: audio with no video track. */
  audio_only?: boolean;
  /** Computed: single file carrying video and audio. */
  combined?: boolean;
  /** Computed warning when picking this format alone surprises. */
  format_warning?: string | null;
}

/** One quality the probe actually offers (backend-derived from the
 *  real formats; selector already carries its audio leg). */
export interface QualityOption {
  id: string;
  label: string;
  hint: string;
  selector: string;
  format_ids: string[];
  merge: boolean;
  quality_height?: number | null;
  width?: number | null;
  height?: number | null;
  fps?: number | null;
  size_bytes?: number | null;
  size_approx: boolean;
  preset?: string | null;
  audio_only: boolean;
}

export interface MediaChapter {
  start_time: number | null;
  end_time: number | null;
  title: string | null;
}

export interface MediaEntry {
  id: string | null;
  title: string | null;
  url: string | null;
  duration: number | null;
}

export interface MediaProbeInfo {
  id: string | null;
  title: string | null;
  uploader: string | null;
  channel: string | null;
  duration: number | null;
  thumbnail: string | null;
  webpage_url: string | null;
  extractor: string | null;
  extractor_key: string | null;
  is_live: boolean;
  age_limit: number | null;
  _type: string | null;
  formats: MediaFormat[];
  subtitles: Record<string, unknown>;
  automatic_captions: Record<string, unknown>;
  chapters: MediaChapter[];
  entries: MediaEntry[];
  format_count: number;
  /** Real quality options derived from `formats` by the backend. */
  quality_options?: QualityOption[];
}

export interface MediaProbeResponse {
  probe: MediaProbeInfo;
  quality_options?: QualityOption[];
  ffmpeg_available?: boolean;
  preset: string | null;
  open_picker: boolean;
  job_id?: string;
  started?: boolean;
  start_error?: { code: string; message: string };
}

export interface MediaJobProgress {
  downloaded_bytes: number | null;
  total_bytes: number | null;
  speed: number | null;
  eta_seconds: number | null;
  fragment_index: number | null;
  fragment_count: number | null;
  filename: string | null;
  status: string | null;
  overall_percent?: number | null;
  phase?: string | null;
}

export interface MediaJob {
  mode?: string;
  id: string;
  url: string;
  state: string;
  progress: MediaJobProgress;
  final_path: string | null;
  error_kind: string | null;
  error_message: string | null;
  error_action: string | null;
  log_tail: string[];
  format_selector: string;
  cookies_mode: string;
  output_dir: string;
  title?: string | null;
  thumbnail?: string | null;
  site_name?: string | null;
}

export interface ComponentInfo {
  name: string;
  version: string | null;
  channel: string | null;
  sha256: string | null;
  binary_path: string | null;
  system_path: string | null;
  installing: boolean;
  install_error: string | null;
}

export interface ComponentUpdate {
  name: string;
  current: string | null;
  latest: string | null;
  update_available: boolean;
  checked: boolean;
}
