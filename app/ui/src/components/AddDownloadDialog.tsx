import * as Dialog from "@radix-ui/react-dialog";
import * as Select from "@radix-ui/react-select";
import * as Slider from "@radix-ui/react-slider";
import { useEffect, useMemo, useRef, useState } from "react";
import { emitTo } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { toast } from "sonner";
import { formatBytes, hostOf } from "../lib/format";
import { useStore } from "../lib/store";
import { plainErrorLine } from "../lib/plainError";
import { errCode, errText, getTransport, isTauriRuntime } from "../lib/transport";
import { privateUrlSummary } from "../lib/urlPrivacy";
import { classifyLink } from "../lib/linkKind";
import type { DownloadRow, ProbeResult } from "../lib/types";
import { Button } from "./Button";
import { ChevronDownIcon, ChevronRightIcon, FilmIcon, LinkIcon, XIcon } from "./icons";
import { useTranslation } from "react-i18next";

function parseLinks(text: string): { urls: string[]; invalid: number } {
  const entries = text.trim().split(/\s+/).filter(Boolean);
  const urls: string[] = [];
  const magnets: string[] = [];
  let invalid = 0;
  for (const entry of entries) {
    try {
      const url = new URL(entry);
      if (url.protocol === "magnet:") {
        magnets.push(entry);
      } else if ((url.protocol === "https:" || url.protocol === "http:") && url.hostname) {
        // Preserve the exact input, including trailing punctuation and signed parameters.
        urls.push(entry);
      } else invalid += 1;
    } catch { invalid += 1; }
  }
  // Magnets are added right here as torrents; they cannot mix with a batch.
  if (magnets.length > 0 && urls.length + magnets.length > 1) {
    return { urls, invalid: invalid + magnets.length };
  }
  return { urls: [...urls, ...magnets], invalid };
}

// Same local reader the Torrents review dialog uses: .torrent metainfo is
// small (server caps it at 512 KiB), so a chunked binary string is enough.
async function fileToBase64(file: File): Promise<string> {
  const data = new Uint8Array(await file.arrayBuffer());
  let binary = "";
  for (let i = 0; i < data.length; i += 16_384) binary += String.fromCharCode(...data.subarray(i, i + 16_384));
  return btoa(binary);
}

type ProbeState = "idle" | "probing" | "done" | "error";

export function AddDownloadDialog({ standalone = false }: { standalone?: boolean }) {
  const { t } = useTranslation();
  const addDialog = useStore((s) => s.addDialog);
  const closeAdd = useStore((s) => s.closeAdd);
  const clipboardUrl = useStore((s) => s.clipboardUrl);
  const settings = useStore((s) => s.settings);
  const categories = useStore((s) => s.categories);
  const queues = useStore((s) => s.queues);
  const addDownload = useStore((s) => s.addDownload);
  const addBatch = useStore((s) => s.addBatch);
  const setSelected = useStore((s) => s.setSelected);
  const openDownload = useStore((s) => s.openDownload);
  const setView = useStore((s) => s.setView);
  const setSidebarFilter = useStore((s) => s.setSidebarFilter);
  const setMediaUrlDraft = useStore((s) => s.setMediaUrlDraft);

  const closeWindow = () => {
    closeAdd();
    if (standalone && isTauriRuntime()) void getCurrentWindow().close();
  };
  // In the standalone window the main window owns navigation: emit the
  // route over an event, close this window, and report whether it ran.
  const routeAway = async (view: string, extra: Record<string, unknown> = {}) => {
    if (standalone && isTauriRuntime()) {
      await emitTo("main", "dialog_navigate", { view, ...extra });
      closeWindow();
      return true;
    }
    return false;
  };

  const [text, setText] = useState("");
  const [probeState, setProbeState] = useState<ProbeState>("idle");
  const [probe, setProbe] = useState<ProbeResult | null>(null);
  const [probeEnabled, setProbeEnabled] = useState(true);
  const [probeError, setProbeError] = useState("");
  const [filename, setFilename] = useState("");
  const [savePath, setSavePath] = useState("");
  const [categoryId, setCategoryId] = useState("__none__");
  const [queueId, setQueueId] = useState("__default__");
  const [advanced, setAdvanced] = useState(false);
  const [connections, setConnections] = useState<number | null>(null);
  const [speedMb, setSpeedMb] = useState("");
  const [referer, setReferer] = useState("");
  const [submitting, setSubmitting] = useState(false);
  const [submitError, setSubmitError] = useState("");
  const [duplicate, setDuplicate] = useState<DownloadRow | null>(null);
  const [shake, setShake] = useState(false);
  const probeSeq = useRef(0);
  const torrentFileRef = useRef<HTMLInputElement>(null);
  const filenameEdited = useRef(false);
  const submittingRef = useRef(false);
  const duplicateAck = useRef(false);

  const open = addDialog !== null;

  // Reset local state each time the dialog opens.
  useEffect(() => {
    if (!open) return;
    const initial = addDialog?.initialUrl ?? "";
    setText(initial);
    setProbeState("idle");
    setProbe(null);
    setDetected("http");
    setProbeEnabled(!addDialog?.deferProbe);
    setProbeError("");
    setFilename(addDialog?.initialFilename ?? "");
    filenameEdited.current = !!addDialog?.reDownload;
    setSavePath(addDialog?.initialSavePath ?? settings?.default_save_path ?? "");
    setCategoryId("__none__");
    setQueueId("__default__");
    setAdvanced(false);
    setConnections(settings?.default_connections ?? null);
    setSpeedMb("");
    setReferer("");
    setSubmitError("");
    setDuplicate(null);
    duplicateAck.current = false;
    setShake(false);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open]);

  const editLinks = (value: string) => {
    setText(value);
    // The duplicate prompt applies to the exact URL it checked.
    setDuplicate(null);
    duplicateAck.current = false;
  };

  const { urls, invalid } = useMemo(() => parseLinks(text), [text]);
  const singleUrl = invalid === 0 && urls.length === 1 ? urls[0] : undefined;
  const isBatch = urls.length > 1;

  // Auto-detect the link kind: magnets/.torrent add a torrent,
  // supported media sites go to Media (quality picker), and
  // everything else — direct file URLs, file-host pages, unknown
  // links — stays a normal HTTP download showing filename/size/
  // save/start. Classification is instant (lib/linkKind); only an
  // unknown Full-flavor host asks the backend yt-dlp site list
  // (list-only, no live generic page probe that would upgrade
  // almost any page to "media").
  const [detected, setDetected] = useState<"http" | "torrent" | "media">("http");
  const detectSeq = useRef(0);
  useEffect(() => {
    if (!open || !singleUrl) {
      setDetected("http");
      return;
    }
    const c = classifyLink(singleUrl);
    if (!c || c.kind === "direct" || c.kind === "grabber") {
      setDetected("http");
      if (!c?.maybeMedia) return;
    } else {
      setDetected(c.kind === "media" ? "media" : "torrent");
      return;
    }
    const seq = ++detectSeq.current;
    const timer = window.setTimeout(() => {
      if (detectSeq.current !== seq) return;
      getTransport()
        .command<{ supported?: boolean; kind?: string }>("media_supported", { url: singleUrl })
        .then((res) => { if (detectSeq.current === seq && res?.kind === "media") setDetected("media"); })
        .catch(() => { /* stays a direct download */ });
    }, 400);
    return () => { window.clearTimeout(timer); ++detectSeq.current; };
  }, [singleUrl, open]);

  // Probe 400 ms after typing stops (docs/04 §7.3).
  const torrentInput = !!singleUrl && (singleUrl.startsWith("magnet:") || /\.torrent(?:$|\?)/i.test(singleUrl));
  useEffect(() => {
    if (!open || !singleUrl || !probeEnabled || torrentInput) {
      ++probeSeq.current;
      setProbeState("idle");
      setProbe(null);
      return;
    }
    setProbeState("probing");
    const seq = ++probeSeq.current;
    const timer = window.setTimeout(() => {
      if (probeSeq.current !== seq || submittingRef.current) return;
      getTransport().command<ProbeResult>("probe_url", { url: singleUrl })
        .then((res) => {
          if (probeSeq.current !== seq) return;
          setProbe(res);
          setProbeState("done");
          if (res.filename_hint && !filenameEdited.current) setFilename(res.filename_hint);
        })
        .catch((e) => {
          if (probeSeq.current !== seq) return;
          setProbe(null);
          setProbeState("error");
          setProbeError(plainErrorLine(e, "Couldn't inspect this link"));
          setShake(true);
          window.setTimeout(() => setShake(false), 500);
        });
    }, 400);
    return () => { window.clearTimeout(timer); ++probeSeq.current; };
  }, [singleUrl, open, probeEnabled, torrentInput]);

  // Shared by the URL submit path and the .torrent file picker so both
  // honor the same destination, queue and limit fields.
  const buildParams = (): { params: Record<string, unknown> } | null => {
    const rateInput = speedMb.trim();
    const mbPerSecond = rateInput ? Number(rateInput) : 0;
    const speedLimitBps = Math.round(mbPerSecond * 1024 * 1024);
    if (rateInput && (!Number.isFinite(mbPerSecond) || mbPerSecond <= 0 || !Number.isSafeInteger(speedLimitBps) || speedLimitBps < 1)) {
      setSubmitError("Enter a positive speed limit in MB/s, or leave it empty for no limit.");
      setAdvanced(true);
      return null;
    }
    const params: Record<string, unknown> = {
      save_path: savePath || undefined,
      speed_limit_bps: speedLimitBps,
    };
    if (connections !== null) params["connections"] = connections;
    if (categoryId !== "__none__") params["category_id"] = categoryId;
    if (queueId !== "__default__") params["queue_id"] = queueId;
    if (referer.trim()) params["referer"] = referer.trim();
    return { params };
  };

  // Adds a picked .torrent file with the dialog's current options; the
  // separate Add-torrent entry was removed in favor of this dialog.
  const addTorrentFile = async (file: File) => {
    if (submittingRef.current) return;
    const built = buildParams();
    if (!built) {
      setShake(true);
      window.setTimeout(() => setShake(false), 500);
      return;
    }
    if (file.size > 512 * 1024) {
      setSubmitError("Torrent files are limited to 512 KiB.");
      setShake(true);
      window.setTimeout(() => setShake(false), 500);
      return;
    }
    submittingRef.current = true;
    setSubmitting(true);
    setSubmitError("");
    try {
      const metainfoBase64 = await fileToBase64(file);
      await getTransport().command("torrent_add_file", { metainfo_base64: metainfoBase64, ...built.params });
      toast.success(`Torrent added: ${file.name}`);
      if (await routeAway("torrents")) return;
      closeAdd();
      setView("torrents");
    } catch (e) {
      setSubmitError(`${errText(e).replace(/\.$/, "")}. Check the torrent file and try again.`);
      setShake(true);
      window.setTimeout(() => setShake(false), 500);
    } finally {
      submittingRef.current = false;
      setSubmitting(false);
    }
  };

  const submit = async () => {
    if (submittingRef.current || urls.length === 0 || invalid > 0) return;
    // Media pages still leave for their own flow; torrents are added here.
    if (!isBatch && singleUrl && detected === "media") {
      if (await routeAway("media", { url: singleUrl })) return;
      setMediaUrlDraft(singleUrl);
      closeAdd();
      setView("media");
      return;
    }
    const built = buildParams();
    if (!built) return;
    const params = built.params;
    submittingRef.current = true;
    ++probeSeq.current;
    setProbeEnabled(false);
    setSubmitting(true);
    setSubmitError("");
    try {
      if (!isBatch && singleUrl && detected === "torrent") {
        if (!singleUrl.startsWith("magnet:")) {
          setSubmitError(t("add.err_direct_torrent"));
          return;
        }
        await getTransport().command("torrent_add_magnet", { magnet: singleUrl, ...params });
        toast.success("Torrent added");
        if (await routeAway("torrents")) return;
        closeAdd();
        setView("torrents");
        return;
      }
      if (isBatch) {
        const result = await addBatch(urls, params);
        // Duplicates are not failures: focus the existing row instead.
        const dupes = result.failed.filter((item) => item.code === "duplicate" && item.existing_id);
        const rejected = result.failed.filter((item) => !dupes.includes(item));
        if (rejected.length > 0) {
          setText(rejected.map((item) => item.url).join("\n"));
          setSubmitError(`${result.added.length} request${result.added.length === 1 ? " was" : "s were"} accepted; ${rejected.length} could not be added. Only rejected links remain below. ${rejected[0]?.message ?? "Review the links and retry."}`);
        } else {
          // The standalone window stays open after a batch so the toast is
          // readable; single adds close like IDM's dialog.
          if (!standalone) closeAdd();
          if (result.added.length > 0) {
            toast.success(`${result.added.length} download request${result.added.length === 1 ? "" : "s"} added`);
          }
          const existingId = dupes[0]?.existing_id;
          if (existingId) {
            toast.info(`${dupes.length} link${dupes.length === 1 ? " is" : "s are"} already in the list; opening the existing entry.`);
            setView("downloads");
            setSidebarFilter({ kind: "all" });
            setSelected(existingId);
            openDownload(existingId);
          }
        }
      } else if (singleUrl) {
        if (!addDialog?.reDownload && !duplicateAck.current) {
          // Exact stored-URL match against the full database. A failed lookup
          // does not block adding and makes no claim that no duplicate exists.
          const matches = await getTransport()
            .command<{ items: DownloadRow[] }>("lookup_source", { url: singleUrl })
            .catch(() => null);
          const hit = matches?.items?.[0];
          if (hit) {
            setDuplicate(hit);
            return;
          }
        }
        if (filename.trim()) params["filename"] = filename.trim();
        const row = await addDownload({ url: singleUrl, ...params });
        if (await routeAway("downloads", { id: row.id })) return;
        closeAdd();
        setView("downloads");
        setSidebarFilter({ kind: "all" });
        setSelected(row.id);
      }
    } catch (e) {
      // Server-side duplicate guard: show the same friendly prompt as the
      // pre-submit lookup instead of a raw error.
      if (errCode(e) === "duplicate" && singleUrl && !addDialog?.reDownload) {
        const matches = await getTransport()
          .command<{ items: DownloadRow[] }>("lookup_source", { url: singleUrl })
          .catch(() => null);
        const hit = matches?.items?.[0];
        if (hit) {
          setDuplicate(hit);
          return;
        }
      }
      setSubmitError(`${errText(e).replace(/\.$/, "")}. The request outcome may be unknown; check the download list before retrying.`);
      setShake(true);
      window.setTimeout(() => setShake(false), 500);
    } finally {
      submittingRef.current = false;
      setSubmitting(false);
    }
  };

  const wellMeta = invalid > 0
    ? `${invalid} invalid or unsupported link${invalid === 1 ? "" : "s"}; enter HTTP or HTTPS links separated by whitespace`
    : isBatch
    ? `${urls.length} links found`
    : !probeEnabled && singleUrl
      ? "Source not inspected"
    : probeState === "probing"
      ? "Probing server…"
      : probeState === "error"
        ? probeError
        : probeState === "done" && probe
          ? `${formatBytes(probe.total)} · ${probe.accepts_ranges ? "range support reported" : "range support not reported"}`
          : "Paste one or more links";

  return (
    <Dialog.Root open={open} onOpenChange={(o) => { if (!o && !submittingRef.current) closeWindow(); }}>
      {/* No forceMount: a force-mounted modal Overlay keeps Radix's
          RemoveScroll (wheel lock) active for the lifetime of the app,
          which kills scrolling everywhere (overlay wheel capture). */}
      <Dialog.Portal>
        <Dialog.Overlay className="overlay" />
        <Dialog.Content className={`dialog-content${standalone ? " dlg-standalone" : ""}`} aria-describedby={undefined} onEscapeKeyDown={(e) => { if (submittingRef.current) e.preventDefault(); }} onPointerDownOutside={(e) => { if (submittingRef.current) e.preventDefault(); }}>
          {standalone ? (
            <div className="dlg-grabbar" data-tauri-drag-region>
              <span className="dlg-grabbar-t" data-tauri-drag-region>{t("add.window_title")}</span>
              <button type="button" className="dlg-close" aria-label={t("add.close_dialog")} onClick={closeWindow}>
                <XIcon width={16} height={16} />
              </button>
            </div>
          ) : null}
          <div className="dialog-head">
            <div style={{ flex: 1 }}>
              <Dialog.Title className="dialog-title">{standalone ? (addDialog?.reDownload ? t("add.title_standalone") : t("add.title_standalone")) : addDialog?.reDownload ? t("add.title_redownload") : t("add.title")}</Dialog.Title>
              <Dialog.Description className="dialog-desc">{standalone
                ? "Review the link and destination, then start the download."
                : addDialog?.reDownload
                  ? "The original entry is kept. Choose a different filename or folder; existing files can still cause the new request to fail. Headers and other settings are not copied. "
                  : "Review the links. "}{standalone ? "" : probeEnabled ? "Source inspection runs as you type. " : "Inspecting a source can contact its server; choose Inspect source to do so. "}{standalone ? "" : "Adding starts requests subject to queue limits and source support."}</Dialog.Description>
            </div>
          </div>

          <div className="dialog-body">
            {clipboardUrl && !text.includes(clipboardUrl) ? (
              <div className="clip-strip">
                <LinkIcon width={16} height={16} />
                <span className="mono">{privateUrlSummary(clipboardUrl)}</span>
                <Button size="sm" disabled={submitting} onClick={() => { ++probeSeq.current; setProbeEnabled(false); editLinks(clipboardUrl); }}>{t("add.use_it")}</Button>
              </div>
            ) : null}

            {singleUrl && detected === "torrent" ? (
              <div className="clip-strip">
                <span style={{ flex: 1 }}>
                  {singleUrl.startsWith("magnet:")
                    ? t("add.magnet_detected")
                    : t("add.torrent_detected")}
                </span>
              </div>
            ) : null}

            {singleUrl && detected === "media" ? (
              <div className="clip-strip">
                <FilmIcon width={16} height={16} />
                <span style={{ flex: 1 }}>{t("add.yt_detected")}</span>
              </div>
            ) : null}

            <div className={`well ${shake ? "is-shaking" : ""}`}>
              <span className="tick tick-tl" />
              <span className="tick tick-tr" />
              <span className="tick tick-bl" />
              <span className="tick tick-br" />
              <textarea
                aria-label={t("add.links")}
                placeholder={"https://example.com/file.iso\nOne link per line for batch adds"}
                value={text}
                disabled={submitting}
                autoFocus
                rows={3}
                onChange={(e) => editLinks(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) void submit();
                }}
              />
              <div className="well-meta">
                <span className={invalid > 0 || probeState === "error" ? "is-error" : undefined} style={invalid > 0 || probeState === "error" ? { color: "var(--color-error)" } : undefined}>{wellMeta}</span>
                <span className="kbd">Ctrl+Enter</span>
              </div>
            </div>

            {!probeEnabled && singleUrl ? (
              <div><Button size="sm" disabled={submitting} onClick={() => setProbeEnabled(true)}>{t("add.inspect")}</Button></div>
            ) : null}

            {probeState === "probing" ? (
              <div style={{ display: "flex", alignItems: "center", gap: 8 }} role="status" aria-busy="true">
                <span className="spinner" aria-hidden="true" />
                <span className="muted-note" style={{ flex: 1 }}>Checking this link with the server… you can add it without waiting.</span>
                <Button size="sm" variant="ghost" disabled={submitting} onClick={() => { ++probeSeq.current; setProbeEnabled(false); setProbeState("idle"); }}>Cancel check</Button>
              </div>
            ) : null}
            {probeState === "error" ? (
              <div style={{ display: "flex", alignItems: "center", gap: 8 }} role="alert">
                <span className="muted-note" style={{ flex: 1 }}>{probeError} You can still add the download.</span>
                <Button size="sm" disabled={submitting} onClick={() => { setProbeEnabled(false); window.setTimeout(() => setProbeEnabled(true), 0); }}>Retry check</Button>
              </div>
            ) : null}

            {probeState === "done" && probe && !isBatch ? (
              standalone ? (
                <p className="muted-note" role="status">
                  {formatBytes(probe.total)} · {hostOf(probe.final_url)} · {probe.accepts_ranges ? "range support reported" : "range support not reported"}
                </p>
              ) : (
              <div className="meta-dl">
                <div className="dl-row">
                  <dt>{t("add.size")}</dt>
                  <dd>{formatBytes(probe.total)}</dd>
                </div>
                <div className="dl-row">
                  <dt>{t("add.range_support")}</dt>
                  <dd>{probe.accepts_ranges ? "Reported by probe; resume is not guaranteed" : "Not reported by probe"}</dd>
                </div>
                <div className="dl-row">
                  <dt>{t("add.server")}</dt>
                  <dd>{hostOf(probe.final_url)}</dd>
                </div>
              </div>
              )
            ) : null}

            {!isBatch ? (
              <div className="field">
                <label className="field-label" htmlFor="add-filename">{t("add.file_name")}</label>
                <input id="add-filename" className="input mono" value={filename} disabled={submitting} placeholder={t("add.from_server")} onChange={(e) => { filenameEdited.current = true; setFilename(e.target.value); }} />
                <span className="field-hint">{t("add.name_hint")}</span>
              </div>
            ) : null}

            <div className="form-grid">
              <div className="field">
                <label className="field-label" htmlFor="add-savepath">{t("add.save_folder")}</label>
                <input id="add-savepath" className="input mono" value={savePath} disabled={submitting} onChange={(e) => setSavePath(e.target.value)} />
              </div>
              <div className="field">
                <span className="field-label">{t("add.category")}</span>
                <Select.Root value={categoryId} onValueChange={setCategoryId} disabled={submitting}>
                  <Select.Trigger className="select-trigger" aria-label={t("add.category")}>
                    <Select.Value />
                    <ChevronDownIcon />
                  </Select.Trigger>
                  <Select.Portal>
                    <Select.Content className="select-content" position="popper" sideOffset={4}>
                      <Select.Viewport>
                        <Select.Item value="__none__" className="select-item"><Select.ItemText>None</Select.ItemText></Select.Item>
                        {categories.map((c) => (
                          <Select.Item key={c.id} value={c.id} className="select-item"><Select.ItemText>{c.name}</Select.ItemText></Select.Item>
                        ))}
                      </Select.Viewport>
                    </Select.Content>
                  </Select.Portal>
                </Select.Root>
              </div>
              {!standalone ? (
              <div className="field">
                <span className="field-label">Queue</span>
                <Select.Root value={queueId} onValueChange={setQueueId} disabled={submitting}>
                  <Select.Trigger className="select-trigger" aria-label="Queue">
                    <Select.Value />
                    <ChevronDownIcon />
                  </Select.Trigger>
                  <Select.Portal>
                    <Select.Content className="select-content" position="popper" sideOffset={4}>
                      <Select.Viewport>
                        <Select.Item value="__default__" className="select-item"><Select.ItemText>Default queue</Select.ItemText></Select.Item>
                        {queues.map((q) => (
                          <Select.Item key={q.id} value={q.id} className="select-item"><Select.ItemText>{q.name}</Select.ItemText></Select.Item>
                        ))}
                      </Select.Viewport>
                    </Select.Content>
                  </Select.Portal>
                </Select.Root>
              </div>
              ) : null}
            </div>

            <div>
              <button type="button" className="adv-toggle press" disabled={submitting} aria-expanded={advanced} onClick={() => setAdvanced((v) => !v)}>
                <ChevronRightIcon /> Advanced
              </button>
              <div className={`adv-region ${advanced ? "open" : ""}`}>
                <div className="adv-inner">
                  <div className="field">
                    <span className="field-label">Connections</span>
                    <div className="slider-row">
                      {connections === null ? <span className="muted-note">Unavailable; backend default will be used.</span> : <>
                        <Slider.Root
                        className="slider-root"
                        disabled={submitting}
                        min={1}
                        max={32}
                        step={1}
                        value={[connections]}
                        onValueChange={(v) => setConnections(v[0] ?? 4)}
                        aria-label="Connections"
                      >
                        <Slider.Track className="slider-track">
                          <Slider.Range className="slider-range" />
                        </Slider.Track>
                        <Slider.Thumb className="slider-thumb" />
                      </Slider.Root>
                      <span className="num">{connections}</span>
                      </>}
                    </div>
                  </div>
                  <div className="form-grid">
                    <div className="field">
                      <label className="field-label" htmlFor="add-speed">Speed limit (MB/s, empty = none)</label>
                      <input id="add-speed" className="input mono" inputMode="decimal" value={speedMb} disabled={submitting} placeholder="Unlimited" onChange={(e) => setSpeedMb(e.target.value)} />
                    </div>
                    <div className="field">
                      <label className="field-label" htmlFor="add-referer">Referer</label>
                      <input id="add-referer" className="input mono" value={referer} disabled={submitting} placeholder="https://…" onChange={(e) => setReferer(e.target.value)} />
                    </div>
                  </div>
                </div>
              </div>
            </div>

            {duplicate ? (
              <div className="clip-strip" role="alert">
                <span style={{ flex: 1 }}>
                  Already listed: <span className="mono">{duplicate.filename || duplicate.url}</span> ({duplicate.state}).
                </span>
                <Button size="sm" disabled={submitting} onClick={() => { const id = duplicate.id; setDuplicate(null); duplicateAck.current = false; void routeAway("downloads", { id }).then((routed) => { if (!routed) { closeAdd(); openDownload(id); } }); }}>Open existing</Button>
                <Button size="sm" disabled={submitting} onClick={() => { duplicateAck.current = true; setDuplicate(null); void submit(); }}>Download anyway</Button>
                <Button size="sm" variant="ghost" disabled={submitting} onClick={() => { setDuplicate(null); duplicateAck.current = false; }}>Cancel</Button>
              </div>
            ) : null}

            {submitError ? <p className="field-hint is-error" role="alert">{submitError}</p> : null}
          </div>

          <div className="dialog-foot">
            <div className="spacer" />
            <input
              ref={torrentFileRef}
              type="file"
              accept=".torrent,application/x-bittorrent"
              hidden
              onChange={(e) => { const f = e.target.files?.[0]; e.target.value = ""; if (f) void addTorrentFile(f); }}
            />
            <Button variant="ghost" disabled={submitting} onClick={() => torrentFileRef.current?.click()}>Torrent file…</Button>
            <Button variant="ghost" disabled={submitting} onClick={closeWindow}>Cancel</Button>
            <Button variant="primary" disabled={urls.length === 0 || invalid > 0 || submitting} loading={submitting} onClick={() => void submit()}>
              {isBatch
                ? t("add.batch", { count: urls.length })
                : detected === "media"
                  ? t("add.to_media")
                  : detected === "torrent"
                    ? t("add.add_torrent")
                    : standalone
                      ? t("add.start_download")
                      : t("add.title")}
            </Button>
          </div>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
