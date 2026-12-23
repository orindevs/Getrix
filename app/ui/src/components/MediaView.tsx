import { useCallback, useEffect, useRef, useState } from "react";
import { convertFileSrc } from "@tauri-apps/api/core";
import { toast } from "sonner";
import { formatBytes, formatEta, formatSpeed, hostOf } from "../lib/format";
import { plainError } from "../lib/plainError";
import { errText, getTransport } from "../lib/transport";
import { useStore } from "../lib/store";
import type { ComponentInfo, MediaJob, MediaProbeInfo, ViewDownload } from "../lib/types";
import { Button } from "./Button";
import { FormatPicker, type PickerChoice } from "./FormatPicker";
import { FileTypeIcon, fileKind } from "./FileTypeIcon";
import { EmptyIllustration } from "./EmptyState";
import { useTranslation } from "react-i18next";

const STAGE_LABELS: Record<string, string> = {
  queued: "Queued",
  extracting: "Extracting info",
  downloading_video: "Downloading video",
  downloading_audio: "Downloading audio",
  merging: "Merging",
  post_processing: "Finishing",
  paused: "Paused",
  done: "Done",
  failed: "Failed",
  cancelled: "Cancelled",
};

type CookieChoice =
  | { kind: "none" }
  | { kind: "browser"; browser: string }
  | { kind: "file"; path: string };

const BROWSERS = ["chrome", "firefox", "edge", "brave", "chromium"] as const;

const PREVIEW_AUDIO = /\.(mp3|flac|wav|ogg|m4a|opus|aac)$/i;
const PREVIEW_VIDEO = /\.(mp4|webm|mkv|mov|avi|m4v|ts)$/i;

function cookiePayload(choice: CookieChoice): Record<string, string> {
  switch (choice.kind) {
    case "browser":
      return { cookies_mode: "browser", browser: choice.browser };
    case "file":
      return { cookies_file: choice.path };
    default:
      return {};
  }
}

const ACTIVE_STATES = new Set([
  "queued",
  "extracting",
  "downloading_video",
  "downloading_audio",
  "merging",
  "post_processing",
]);

export function MediaView() {
  const { t } = useTranslation();
  const developer = useStore((s) => s.developer);
  const mediaJobs = useStore((s) => s.mediaJobs);
  const mediaJobsStatus = useStore((s) => s.mediaJobsStatus);
  const refreshMediaJobs = useStore((s) => s.refreshMediaJobs);
  const [url, setUrl] = useState("");
  const urlDraft = useStore((s) => s.mediaUrlDraft);
  const setMediaUrlDraft = useStore((s) => s.setMediaUrlDraft);
  const [pendingProbe, setPendingProbe] = useState<string | null>(null);
  useEffect(() => {
    if (!urlDraft) return;
    setUrl(urlDraft);
    setPendingProbe(urlDraft);
    setMediaUrlDraft(null);
  }, [urlDraft, setMediaUrlDraft]);
  const [probing, setProbing] = useState(false);
  const [probeTarget, setProbeTarget] = useState<string | null>(null);
  // Persistent inline probe error: a toast alone expires in seconds,
  // so a fast failure looked exactly like "nothing happened".
  const [probeError, setProbeError] = useState<{ title: string; detail: string } | null>(null);
  const probeSequence = useRef(0);
  const urlInputRef = useRef<HTMLInputElement>(null);
  const [picker, setPicker] = useState<{ url: string; probe: MediaProbeInfo } | null>(null);
  const [components, setComponents] = useState<ComponentInfo[] | null>(null);
  const [componentLoading, setComponentLoading] = useState(true);
  const [componentError, setComponentError] = useState<string | null>(null);
  const componentSequence = useRef(0);
  const probeInFlight = useRef(false);
  const submitInFlight = useRef(false);
  const [submitting, setSubmitting] = useState(false);
  const [submitError, setSubmitError] = useState<string | null>(null);
  const [addedEntries, setAddedEntries] = useState<string[]>([]);
  const [cookieChoice, setCookieChoice] = useState<CookieChoice>({ kind: "none" });
  const [cookieBrowser, setCookieBrowser] = useState<string>("chrome");
  const [cookieFile, setCookieFile] = useState("");
  const downloads = useStore((s) => s.downloads);
  const [playing, setPlaying] = useState<ViewDownload | null>(null);

  const localMedia = downloads
    .filter(
      (d) =>
        d.state === "completed" &&
        d.filename &&
        (PREVIEW_AUDIO.test(d.filename) || PREVIEW_VIDEO.test(d.filename)),
    )
    .slice(0, 50);
  const previewPath = (d: ViewDownload) =>
    `${d.save_path.replace(/[\\/]+$/, "")}/${d.filename ?? ""}`;
  const previewFailed = () =>
    toast.info("This file can't be previewed; it may have moved, or its folder is outside the preview scope.");

  const loadComponents = useCallback(async (silent = false) => {
    const sequence = ++componentSequence.current;
    if (!silent) { setComponentLoading(true); setComponents(null); setComponentError(null); }
    try {
      const res = await getTransport().command<{ items: ComponentInfo[] }>("components_list");
      if (!res || !Array.isArray(res.items)) throw new Error("Component status was not returned");
      if (sequence === componentSequence.current) setComponents(res.items);
    } catch (e) {
      if (!silent && sequence === componentSequence.current) setComponentError(errText(e) || "Unknown error");
    } finally {
      if (!silent && sequence === componentSequence.current) setComponentLoading(false);
    }
  }, []);

  useEffect(() => {
    void refreshMediaJobs();
    void loadComponents();
    const timer = window.setInterval(() => void refreshMediaJobs(), 1000);
    return () => { window.clearInterval(timer); ++componentSequence.current; };
  }, [refreshMediaJobs, loadComponents]);

  // Media tools download in the background on first run: keep polling
  // while yt-dlp is missing or any tool is installing, so this view
  // becomes usable on its own instead of showing a stale "missing".
  const toolsPending = !components || components.some((c) => c.installing || !c.binary_path);
  useEffect(() => {
    if (!toolsPending) return;
    const timer = window.setInterval(() => void loadComponents(true), 3000);
    return () => window.clearInterval(timer);
  }, [toolsPending, loadComponents]);

  const [installingTool, setInstallingTool] = useState(false);
  const installYtdlp = async () => {
    setInstallingTool(true);
    try {
      await getTransport().command("components_install", { name: "yt-dlp" });
      toast.success("yt-dlp installed");
    } catch (e) {
      toast.error("yt-dlp download failed", { description: `${errText(e)} Getrix will keep retrying in the background.` });
    } finally {
      setInstallingTool(false);
      void loadComponents(true);
    }
  };

  const ytdlp = components?.find((c) => c.name === "yt-dlp");
  const toolReported = Boolean(ytdlp && (ytdlp.binary_path || ytdlp.system_path));

  const probe = async (override?: string) => {
    const target = (override ?? url).trim();
    if (!target || !toolReported || probeInFlight.current || submitInFlight.current) return;
    probeInFlight.current = true; setProbing(true);
    setProbeTarget(target); setProbeError(null);
    const sequence = ++probeSequence.current;
    // Watchdog: the backend probe deadline is 30 s; if no answer
    // arrives shortly after, say so and re-enable instead of
    // spinning (or sitting silent) forever. A late answer for a
    // superseded sequence is ignored.
    let watchdog: number | undefined;
    try {
      const res = await Promise.race([
        getTransport().command<{
          probe: MediaProbeInfo;
          open_picker: boolean;
        }>("media_probe", {
          url: target,
          open_picker: true,
          ...cookiePayload(
            cookieChoice.kind === "browser"
              ? { kind: "browser", browser: cookieBrowser }
              : cookieChoice,
          ),
        }),
        new Promise<never>((_, reject) => {
          watchdog = window.setTimeout(
            () =>
              reject({
                code: "probe_timeout",
                message: "Fetching formats timed out. Check your connection and try again.",
              }),
            45_000,
          );
        }),
      ]);
      if (sequence !== probeSequence.current) return;
      if (!res || !res.probe || !Array.isArray(res.probe.formats)) {
        throw {
          code: "bad_probe",
          message: "The media probe returned no format information. Try again.",
        };
      }
      setAddedEntries([]); setSubmitError(null);
      setPicker({ url: target, probe: res.probe });
    } catch (e) {
      if (sequence !== probeSequence.current) return;
      const plain = plainError(e, "Couldn't fetch formats");
      setProbeError(plain);
      toast.error(plain.title, { description: plain.detail });
    } finally {
      if (watchdog !== undefined) window.clearTimeout(watchdog);
      if (sequence === probeSequence.current) {
        probeInFlight.current = false; setProbing(false); setProbeTarget(null);
      }
    }
  };

  const cancelProbe = () => {
    // No backend cancel for a probe: stop waiting here and ignore the
    // late answer. The lookup itself may finish in the background.
    ++probeSequence.current;
    probeInFlight.current = false;
    setProbing(false);
    setProbeTarget(null);
    toast.info("Stopped waiting for formats", {
      description: "The lookup may finish in the background; nothing was downloaded.",
    });
  };

  // Deep-link / add-dialog hand-off: probe as soon as the tool status
  // is known, or say what is missing instead of failing silently
  // (docs/05 §11.1.3 "Try on this page" lands here from the extension).
  useEffect(() => {
    if (pendingProbe === null || !components) return;
    const target = pendingProbe;
    setPendingProbe(null);
    if (toolReported) void probe(target);
    else toast.error(t("media.no_ytdlp"));
  }, [pendingProbe, components, toolReported, t]);

  const submitDownload = async (params: Record<string, unknown>, entryUrl?: string) => {
    if (submitInFlight.current || (entryUrl && addedEntries.includes(entryUrl))) return;
    submitInFlight.current = true; setSubmitting(true); setSubmitError(null);
    try {
      await getTransport().command("media_download", { ...params, ...cookiePayload(cookieChoice) });
      toast.success("Media request accepted", { description: "Check the media list for its current status." });
      if (entryUrl) setAddedEntries((entries) => [...entries, entryUrl]);
      else setPicker(null);
      void refreshMediaJobs();
    } catch (e) {
      const message = `${errText(e).replace(/\.$/, "")}. The request outcome may be unknown; check the media list before retrying.`;
      setSubmitError(message);
      toast.error("Media request could not be confirmed", { description: message });
      void refreshMediaJobs();
    } finally {
      submitInFlight.current = false; setSubmitting(false);
    }
  };

  return (
    <div style={{ overflow: "auto", minHeight: 0 }}>
      <div className="list-head" style={{ padding: "16px 24px 0" }}>
        <h1 className="set-title" style={{ marginBottom: 0 }}>{t("media.title")}</h1>
        <span className="muted-note">{t("media.subtitle")}</span>
      </div>

      {componentLoading ? (
        <div
          className="setup-card skel-stack"
          aria-busy="true"
          aria-label="Loading video-tool status"
          style={{ padding: "16px 20px" }}
        >
          <div className="skel" style={{ width: "42%", height: 14 }} />
          <div className="skel" style={{ width: "74%" }} />
          <div className="skel" style={{ width: "58%", height: 3 }} />
        </div>
      ) : componentError || !ytdlp ? (
        <div className="setup-card" role="alert">
          <div style={{ flex: 1 }}><div className="setup-card-title">{t("media.tool_status_unavailable")}</div><div className="muted-note">{developer && componentError ? `${componentError} ` : ""}Refresh before inspecting a media source.</div></div>
          <Button size="sm" onClick={() => void loadComponents()}>{t("common.retry")}</Button>
        </div>
      ) : !toolReported ? (
        <div className="setup-card" role="status">
          <div><div className="setup-card-title">{ytdlp.installing ? "Downloading yt-dlp…" : t("media.no_ytdlp")}</div><div className="muted-note">{ytdlp.installing
            ? "Media tools download in the background on first run. This page updates automatically when yt-dlp is ready."
            : `${ytdlp.version ? `Managed version ${ytdlp.version} is recorded, but its binary was not found. ` : ""}${ytdlp.install_error ? `Last download failed (${ytdlp.install_error}). ` : ""}Getrix retries automatically in the background, or install now.`}</div></div>
          {ytdlp.installing ? null : (
            <Button size="sm" variant="primary" loading={installingTool} onClick={() => void installYtdlp()}>Install yt-dlp</Button>
          )}
          <Button size="sm" onClick={() => void loadComponents()}>{t("media.refresh_status")}</Button>
        </div>
      ) : null}

      <div style={{ display: "flex", gap: 8, padding: "0 24px 16px" }}>
        <input
          ref={urlInputRef}
          className="input mono"
          style={{ flex: 1 }}
          placeholder={t("media.paste_link")}
          value={url}
          onChange={(e) => { setUrl(e.target.value); setProbeError(null); }}
          onKeyDown={(e) => { if (e.key === "Enter") void probe(); }}
          aria-label={t("media.page_link")}
        />
        <Button variant="primary" loading={probing} disabled={!url.trim() || !toolReported || submitting} onClick={() => void probe()}>
          Get formats
        </Button>
      </div>

      {probing ? (
        <div className="setup-card" role="status" aria-busy="true" style={{ padding: "12px 20px" }}>
          <span className="spinner" aria-hidden="true" />
          <div style={{ flex: 1 }}>
            <div className="setup-card-title">Fetching formats…</div>
            <div className="muted-note">
              Asking {probeTarget ? hostOf(probeTarget) : "the site"} via yt-dlp. This can take up to about 30 seconds.
            </div>
          </div>
          <Button size="sm" variant="ghost" onClick={cancelProbe}>Cancel</Button>
        </div>
      ) : probeError ? (
        <div className="setup-card" role="alert" style={{ padding: "12px 20px" }}>
          <div style={{ flex: 1 }}>
            <div className="setup-card-title">{probeError.title}</div>
            <div className="muted-note">{probeError.detail}</div>
          </div>
          <Button size="sm" variant="primary" disabled={!url.trim() || !toolReported} onClick={() => void probe()}>
            Try again
          </Button>
        </div>
      ) : null}

      <div className="cookie-row" role="group" aria-label={t("media.sign_in_cookies")}>
        <span className="cookie-label">Sign-in</span>
        <div className="cookie-toggle" role="radiogroup" aria-label={t("media.sign_in_cookies")}>
          <button
            type="button"
            role="radio"
            aria-checked={cookieChoice.kind === "none"}
            className={cookieChoice.kind === "none" ? "mode-chip is-active" : "mode-chip"}
            onClick={() => setCookieChoice({ kind: "none" })}
          >
            None
          </button>
          <button
            type="button"
            role="radio"
            aria-checked={cookieChoice.kind === "browser"}
            className={cookieChoice.kind === "browser" ? "mode-chip is-active" : "mode-chip"}
            onClick={() => setCookieChoice({ kind: "browser", browser: cookieBrowser })}
          >
            From browser
          </button>
          <button
            type="button"
            role="radio"
            aria-checked={cookieChoice.kind === "file"}
            className={cookieChoice.kind === "file" ? "mode-chip is-active" : "mode-chip"}
            onClick={() => setCookieChoice({ kind: "file", path: cookieFile })}
          >
            From file
          </button>
        </div>
        {cookieChoice.kind === "browser" ? (
          <select
            className="select cookie-browser"
            aria-label={t("media.browser")}
            value={cookieBrowser}
            onChange={(e) => {
              setCookieBrowser(e.target.value);
              setCookieChoice({ kind: "browser", browser: e.target.value });
            }}
          >
            {BROWSERS.map((b) => (
              <option key={b} value={b}>
                {(b[0] ?? "").toUpperCase() + b.slice(1)}
              </option>
            ))}
          </select>
        ) : null}
        {cookieChoice.kind === "file" ? (
          <input
            className="input mono cookie-file"
            placeholder={t("media.cookies_hint")}
            value={cookieFile}
            aria-label={t("media.cookies_path")}
            onChange={(e) => {
              setCookieFile(e.target.value);
              setCookieChoice({ kind: "file", path: e.target.value });
            }}
          />
        ) : null}
        <span className="muted-note">Browser or file cookies may grant access to signed-in accounts. Use them only when needed.</span>
      </div>

      {mediaJobsStatus === "loading" ? (
        <div aria-busy="true" aria-label={t("media.loading_jobs")} style={{ padding: "0 24px" }}>
          {[0, 1, 2].map((i) => (
            <div className="skel-row" key={i}>
              <div className="skel" style={{ width: `${62 - i * 7}%` }} />
              <div className="skel" style={{ width: `${44 - i * 5}%`, height: 3 }} />
            </div>
          ))}
        </div>
      ) : null}
      {mediaJobsStatus === "unavailable" ? <div className="setup-card" role="status"><div style={{ flex: 1 }}>Media jobs are unavailable. Previously loaded jobs, if any, may be out of date; retrying automatically.</div><Button size="sm" onClick={() => void refreshMediaJobs()}>{t("common.retry")}</Button></div> : null}
      {mediaJobs.length === 0 ? (mediaJobsStatus === "ready" ? (
        <div className="empty-state empty-state--filter">
          <EmptyIllustration variant="media" />
          <div className="es-title">No media jobs yet</div>
          <p className="es-text">Paste a video or audio page link and Getrix will fetch its formats.</p>
          <div className="es-actions">
            <Button variant="primary" onClick={() => { urlInputRef.current?.scrollIntoView({ block: "center" }); urlInputRef.current?.focus(); }}>Paste a media link</Button>
          </div>
        </div>
      ) : null) : (
        <div aria-label={t("media.downloads")}>
          {mediaJobs.map((job) => (
            <MediaJobRow key={job.id} job={job} stale={mediaJobsStatus !== "ready"} onChanged={() => void refreshMediaJobs()} />
          ))}
        </div>
      )}

      {localMedia.length > 0 || playing ? (
        <div style={{ padding: "8px 24px 24px" }} aria-label="Local media">
          <div style={{ marginBottom: 8 }}>
            <h2 className="set-title" style={{ fontSize: "var(--text-lg)", marginBottom: 0 }}>On this computer</h2>
            <span className="muted-note">Completed video and audio files. Play them here.</span>
          </div>
          {playing ? (
            <div className="media-preview" role="region" aria-label={`Preview ${playing.filename ?? "file"}`}>
              <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center", gap: 8, marginBottom: 8 }}>
                <span className="media-row-title" style={{ flex: 1 }} title={previewPath(playing)}>{playing.filename}</span>
                <Button size="sm" onClick={() => setPlaying(null)}>Close</Button>
              </div>
              {playing.filename && PREVIEW_AUDIO.test(playing.filename) ? (
                <audio
                  controls
                  autoPlay
                  src={convertFileSrc(previewPath(playing))}
                  style={{ width: "100%" }}
                  onError={previewFailed}
                />
              ) : (
                <video
                  controls
                  src={convertFileSrc(previewPath(playing))}
                  style={{ maxWidth: "100%", maxHeight: 360, background: "var(--color-ink)", display: "block" }}
                  onError={previewFailed}
                />
              )}
            </div>
          ) : null}
          <ul className="local-media-list">
            {localMedia.map((d) => (
              <li key={d.id} className="media-row job-card">
                <FileTypeIcon name={d.filename} />
                <div className="media-row-main name-stack">
                  <div className="name-line"><span className="name" title={previewPath(d)}>{d.filename}</span></div>
                  <div className="sub-line"><span className="sub-text">Completed · {formatBytes(d.size)}{d.save_path ? ` · ${d.save_path}` : ""}</span></div>
                </div>
                <Button size="sm" variant="primary" onClick={() => setPlaying(d)}>Play</Button>
              </li>
            ))}
          </ul>
        </div>
      ) : null}

      {picker ? (
        <FormatPicker
          url={picker.url}
          probe={picker.probe}
          onClose={() => setPicker(null)}
          submitting={submitting}
          submitError={submitError}
          addedEntries={addedEntries}
          onDownload={(choice) => void submitDownload({ ...choice })}
          onDownloadEntry={(entryUrl) => void submitDownload({ url: entryUrl, preset: "best" }, entryUrl)}
        />
      ) : null}
    </div>
  );
}

function MediaJobRow({ job, stale, onChanged }: { job: MediaJob; stale: boolean; onChanged: () => void }) {
  const { t } = useTranslation();
  const actionInFlight = useRef(false);
  const [busy, setBusy] = useState(false);
  const run = (cmd: string) => async () => {
    if (stale || actionInFlight.current) return;
    actionInFlight.current = true; setBusy(true);
    try {
      await getTransport().command(cmd, { id: job.id });
    } catch (e) {
      toast.error("Media action could not be confirmed", { description: `${errText(e).replace(/\.$/, "")}. Its outcome may be unknown; check the refreshed status before retrying.` });
    } finally {
      onChanged(); actionInFlight.current = false; setBusy(false);
    }
  };

  const p = job.progress;
  const stage = p.phase ?? STAGE_LABELS[job.state] ?? job.state;
  // Weighted overall % (video+audio+merge), monotonic — raw
  // per-stream bytes jump when the audio stream starts.
  const pct = p.overall_percent != null
    ? Math.min(100, Math.round(p.overall_percent))
    : p.downloaded_bytes !== null && p.total_bytes !== null && p.total_bytes > 0
      ? Math.min(100, Math.round((p.downloaded_bytes / p.total_bytes) * 100))
      : null;
  const title = job.title
    ?? (job.final_path ? job.final_path.split(/[\\/]/).pop() ?? job.final_path : hostOf(job.url));
  const progressText = [
    p.downloaded_bytes !== null
      ? `${formatBytes(p.downloaded_bytes)}${p.total_bytes !== null ? ` of ${formatBytes(p.total_bytes)}` : ""}`
      : null,
    p.speed ? formatSpeed(p.speed) : null,
    p.eta_seconds !== null && p.eta_seconds !== undefined ? formatEta(Math.round(p.eta_seconds)) : null,
  ]
    .filter(Boolean)
    .join(" · ");

  const copyPath = async () => {
    if (!job.final_path) return;
    try {
      await navigator.clipboard.writeText(job.final_path);
      toast.success("Path copied");
    } catch (e) {
      toast.error(errText(e));
    }
  };

  const tileKind = fileKind(job.final_path ?? job.progress.filename ?? title);
  return (
    <div className="media-row job-card">
      <FileTypeIcon name={job.final_path ?? job.progress.filename ?? title} kind={tileKind === "file" ? "video" : tileKind} />
      <div className="media-row-main name-stack">
        <div className="name-line"><span className="name" title={job.final_path ?? job.url}>{title}</span></div>
        <div className="sub-line">
          <span className={`sub-text ${job.state === "failed" ? "is-error" : ""}`}>
            {stage}
            {progressText ? ` · ${progressText}` : ""}
            {pct !== null && job.state !== "done" ? ` · ${pct}%` : ""}
            {job.state === "done" && job.final_path ? ` · ${job.final_path}` : ""}
          </span>
        </div>
        {pct !== null && job.state !== "done" ? (
          <div
            className="progress row-progress"
            role="progressbar"
            aria-valuenow={Math.round(pct)}
            aria-valuemin={0}
            aria-valuemax={100}
            aria-label={`Progress: ${title}`}
          >
            <div className={`progress-fill ${job.state === "paused" ? "is-paused" : job.state === "failed" ? "is-failed" : ""}`} style={{ transform: `scaleX(${pct / 100})` }} />
          </div>
        ) : null}
        {job.state === "failed" && job.error_message ? (
          <div className="media-error" role="alert">
            {plainError({ code: job.error_kind ?? "media_failed", message: job.error_message.split("\n")[0] }).title}
            {" — "}
            {plainError({ code: job.error_kind ?? "media_failed", message: job.error_message.split("\n")[0] }).detail}
            {job.error_kind === "login_required" ? (
              <span className="login-fix">
                {" "}
                Retry uses the job’s original sign-in settings. To use different settings, start a new media request after checking this job’s status.
              </span>
            ) : null}
          </div>
        ) : null}
      </div>
      {ACTIVE_STATES.has(job.state) ? (
        <>
          <Button size="sm" disabled={stale || busy} onClick={() => void run("media_pause")()}>{t("common.pause")}</Button>
          <Button size="sm" variant="danger" disabled={stale || busy} onClick={() => void run("media_cancel")()}>{t("common.cancel")}</Button>
        </>
      ) : null}
      {job.state === "paused" ? (
        <>
          <Button size="sm" variant="primary" disabled={stale || busy} onClick={() => void run("media_resume")()}>{t("common.resume")}</Button>
          <Button size="sm" variant="danger" disabled={stale || busy} onClick={() => void run("media_cancel")()}>{t("common.cancel")}</Button>
        </>
      ) : null}
      {job.state === "failed" ? (
        <Button size="sm" variant="primary" disabled={stale || busy} onClick={() => void run("media_resume")()}>{t("common.retry")}</Button>
      ) : null}
      {job.state === "done" && job.final_path ? (
        <Button size="sm" onClick={() => void copyPath()}>{t("media.copy_path")}</Button>
      ) : null}
    </div>
  );
}
