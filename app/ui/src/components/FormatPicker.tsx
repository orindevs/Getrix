import * as Dialog from "@radix-ui/react-dialog";
import { useMemo, useState } from "react";
import { formatBytes } from "../lib/format";
import type { MediaFormat, MediaProbeInfo, QualityOption } from "../lib/types";
import { Button } from "./Button";
import { saveThumbnail } from "../lib/thumbCache";

export interface PickerChoice {
  url: string;
  preset?: string;
  format_selector?: string;
  format_ids?: string[];
  merge_output_format?: string;
  embed_thumbnail: boolean;
  split_chapters: boolean;
  write_subtitles: boolean;
  subtitle_langs: string[];
  mode?: "delegate" | "accelerated";
}

type TabId = "video" | "audio" | "subtitles" | "playlist";
type Selection =
  | { kind: "option"; option: QualityOption }
  | { kind: "preset"; preset: string }
  | { kind: "format"; formatId: string }
  | null;

function hasVideo(f: MediaFormat): boolean {
  if (f.video_only || f.combined) return true;
  if (f.audio_only) return false;
  if (f.vcodec === "none") return false;
  return Boolean(f.vcodec || f.width || f.height);
}
function hasAudio(f: MediaFormat): boolean {
  if (f.audio_only || f.combined) return true;
  if (f.video_only) return false;
  if (f.acodec === "none") return false;
  // Unknown acodec on a video format means combined (Instagram
  // progressive files report acodec: null), not silent.
  return Boolean(f.acodec || hasVideo(f));
}
function formatSize(f: MediaFormat): number | null {
  return f.filesize ?? f.filesize_approx;
}
function largestSize(formats: MediaFormat[]): number | null {
  let best: number | null = null;
  for (const f of formats) {
    const s = formatSize(f);
    if (s !== null && (best === null || s > best)) best = s;
  }
  return best;
}
function shortCodec(codec: string | null): string {
  if (!codec || codec === "none") return "unknown";
  return codec.split(".")[0] ?? codec;
}
function resolutionOf(f: MediaFormat): string {
  if (f.resolution) return f.resolution;
  if (f.width && f.height) return `${f.width}x${f.height}`;
  return f.format_note ?? "unknown";
}

// Quality rows come from probe.quality_options — the formats this
// site actually offers, each selector already carrying its audio
// leg. No invented 1080p/720p rows.
export function FormatPicker({
  url,
  probe,
  onClose,
  submitting,
  submitError,
  addedEntries,
  onDownload,
  onDownloadEntry,
}: {
  url: string;
  probe: MediaProbeInfo;
  onClose: () => void;
  submitting: boolean;
  submitError: string | null;
  addedEntries: string[];
  onDownload: (choice: PickerChoice) => void;
  onDownloadEntry: (entryUrl: string) => void;
}) {
  const [tab, setTab] = useState<TabId>("video");
  const qualityOptions = probe.quality_options ?? [];
  const videoOptions = qualityOptions.filter((o) => !o.audio_only);
  const audioOption = qualityOptions.find((o) => o.audio_only) ?? null;
  const [selection, setSelection] = useState<Selection>(() =>
    videoOptions[0] ? { kind: "option", option: videoOptions[0] } : { kind: "preset", preset: "best" });
  const [container, setContainer] = useState<string>("");
  const [embedThumbnail, setEmbedThumbnail] = useState(false);
  const [splitChapters, setSplitChapters] = useState(false);
  const [writeSubtitles, setWriteSubtitles] = useState(false);
  const [subLangs, setSubLangs] = useState<string[]>([]);
  const [mode, setMode] = useState<"delegate" | "accelerated">("delegate");

  // Persist only unsigned public thumbnails, keyed by hash —
  // never the signed source URL (audit UI low).
  saveThumbnail(url, probe.thumbnail, probe.title);
  const subtitleLangs = useMemo(
    () => Array.from(new Set([...Object.keys(probe.subtitles), ...Object.keys(probe.automatic_captions)])),
    [probe],
  );
  const videoFormats = useMemo(
    () => probe.formats.filter((f) => hasVideo(f) && f.format_id && f.format_note !== "storyboard"),
    [probe],
  );
  const audioFormats = useMemo(
    () => probe.formats.filter((f) => hasAudio(f) && !hasVideo(f) && f.format_id),
    [probe],
  );

  const bestAudioId = useMemo(() => {
    const audios = probe.formats.filter((f) => f.audio_only && f.format_id);
    audios.sort((a, b) => (b.abr ?? b.tbr ?? 0) - (a.abr ?? a.tbr ?? 0));
    return audios[0]?.format_id ?? null;
  }, [probe]);
  const estimated = useMemo(() => {
    if (!selection) return null;
    if (selection.kind === "option") return selection.option.size_bytes ?? null;
    if (selection.kind === "preset") return null;
    const f = probe.formats.find((x) => x.format_id === selection.formatId);
    if (!f) return null;
    const own = formatSize(f);
    if (f.video_only && bestAudioId) {
      const a = probe.formats.find((x) => x.format_id === bestAudioId);
      const as = a ? formatSize(a) : null;
      if (own !== null && as !== null) return own + as;
    }
    return own;
  }, [selection, probe, bestAudioId]);

  const toggleLang = (lang: string) =>
    setSubLangs((prev) => (prev.includes(lang) ? prev.filter((l) => l !== lang) : [...prev, lang]));

  const submit = () => {
    if (!selection || submitting) return;
    const choice: PickerChoice = {
      url,
      embed_thumbnail: embedThumbnail,
      split_chapters: splitChapters && probe.chapters.length > 0,
      write_subtitles: writeSubtitles && subtitleLangs.length > 0,
      subtitle_langs: writeSubtitles ? subLangs : [],
      mode,
    };
    if (selection.kind === "option") {
      choice.format_selector = selection.option.selector;
      choice.format_ids = selection.option.format_ids;
      const merge = container || (selection.option.merge ? "mp4" : "");
      if (merge) choice.merge_output_format = merge;
    } else if (selection.kind === "preset") {
      choice.preset = selection.preset;
      const merge = container || (selection.preset !== "audio" ? "mp4" : "");
      if (merge) choice.merge_output_format = merge;
    } else {
      // A video-only custom format merges with best audio — never
      // a silent download.
      const f = probe.formats.find((x) => x.format_id === selection.formatId);
      if (f?.video_only && bestAudioId) {
        choice.format_selector = `${selection.formatId}+${bestAudioId}`;
        choice.format_ids = [selection.formatId, bestAudioId];
        choice.merge_output_format = container || "mp4";
      } else {
        choice.format_selector = selection.formatId;
        choice.format_ids = [selection.formatId];
        if (container) choice.merge_output_format = container;
      }
    }
    onDownload(choice);
  };

  const tabs: { id: TabId; label: string }[] = [
    { id: "video", label: "Video" },
    { id: "audio", label: "Audio only" },
    { id: "subtitles", label: "Subtitles" },
    { id: "playlist", label: "Playlist" },
  ];

  return (
    <Dialog.Root open onOpenChange={(o) => { if (!o) onClose(); }}>
      <Dialog.Portal>
        <Dialog.Overlay className="overlay" />
        <Dialog.Content className="dialog-content" style={{ width: 640 }} aria-describedby={undefined}>
          <div className="dialog-head">
            <div style={{ flex: 1, minWidth: 0 }}>
              <Dialog.Title className="dialog-title">{probe.title ?? "Choose formats"}</Dialog.Title>
              <Dialog.Description className="dialog-desc">
                {[probe.channel ?? probe.uploader, probe.extractor].filter(Boolean).join(", ") || url}
              </Dialog.Description>
            </div>
          </div>

          <div className="tabs-list picker-tabs" role="tablist" aria-label="Format groups">
            {tabs.map((t) => (
              <button
                key={t.id}
                type="button"
                role="tab"
                aria-selected={tab === t.id}
                className="tabs-trigger"
                data-state={tab === t.id ? "active" : "inactive"}
                onClick={() => setTab(t.id)}
              >
                {t.label}
              </button>
            ))}
          </div>

          <div className="picker-body">
            {tab === "video" ? (
              <>
                {videoOptions.length > 0 ? videoOptions.map((o) => (
                  <button
                    key={o.id}
                    type="button"
                    className="preset-row"
                    data-selected={selection?.kind === "option" && selection.option.id === o.id}
                    aria-pressed={selection?.kind === "option" && selection.option.id === o.id}
                    onClick={() => setSelection({ kind: "option", option: o })}
                  >
                    <span className="preset-label">{o.label}</span>
                    <span className="preset-hint">{o.hint}</span>
                    <span className="preset-size num">
                      {o.size_bytes ? `${o.size_approx ? "≈ " : ""}${formatBytes(o.size_bytes)}` : "unknown size"}
                    </span>
                  </button>
                )) : (
                  <button
                    type="button"
                    className="preset-row"
                    data-selected={selection?.kind === "preset" && selection.preset === "best"}
                    aria-pressed={selection?.kind === "preset" && selection.preset === "best"}
                    onClick={() => setSelection({ kind: "preset", preset: "best" })}
                  >
                    <span className="preset-label">Best available</span>
                    <span className="preset-hint">Highest quality with audio</span>
                    <span className="preset-size num">unknown size</span>
                  </button>
                )}
                <h3 className="detail-h">Custom formats</h3>
                <FormatTable
                  formats={videoFormats}
                  selection={selection}
                  onSelect={(id) => setSelection({ kind: "format", formatId: id })}
                  audioOnly={false}
                />
              </>
            ) : null}

            {tab === "audio" ? (
              <>
                {audioOption ? (
                  <button
                    type="button"
                    className="preset-row"
                    data-selected={selection?.kind === "option" && selection.option.id === audioOption.id}
                    aria-pressed={selection?.kind === "option" && selection.option.id === audioOption.id}
                    onClick={() => setSelection({ kind: "option", option: audioOption })}
                  >
                    <span className="preset-label">{audioOption.label}</span>
                    <span className="preset-hint">{audioOption.hint}</span>
                    <span className="preset-size num">
                      {audioOption.size_bytes ? `${audioOption.size_approx ? "≈ " : ""}${formatBytes(audioOption.size_bytes)}` : "unknown size"}
                    </span>
                  </button>
                ) : (
                  <p className="muted-note">No audio track reported for this page.</p>
                )}
                <h3 className="detail-h">Custom formats</h3>
                <FormatTable
                  formats={audioFormats}
                  selection={selection}
                  onSelect={(id) => setSelection({ kind: "format", formatId: id })}
                  audioOnly
                />
              </>
            ) : null}

            {tab === "subtitles" ? (
              subtitleLangs.length === 0 ? (
                <p className="muted-note">No subtitles reported for this page.</p>
              ) : (
                <div className="picker-checks">
                  {subtitleLangs.map((lang) => (
                    <label key={lang} className="check-label">
                      <input
                        type="checkbox"
                        checked={subLangs.includes(lang)}
                        onChange={() => toggleLang(lang)}
                      />
                      {lang}
                      {probe.subtitles[lang] ? "" : " (automatic)"}
                    </label>
                  ))}
                </div>
              )
            ) : null}

            {tab === "playlist" ? (
              probe.entries.length === 0 ? (
                <p className="muted-note">This page is not a playlist.</p>
              ) : (
                <div className="picker-checks">
                  {probe.entries.map((entry, i) => (
                    <div key={entry.id ?? i} className="playlist-entry">
                      <span className="playlist-entry-title">
                        {entry.title ?? entry.id ?? `Entry ${i + 1}`}
                      </span>
                      {entry.duration ? (
                        <span className="muted-note num">{Math.round(entry.duration)}s</span>
                      ) : null}
                      <Button
                        size="sm"
                        disabled={!entry.url || submitting || addedEntries.includes(entry.url)}
                        onClick={() => entry.url && onDownloadEntry(entry.url)}
                      >
                        {entry.url && addedEntries.includes(entry.url) ? "Added" : "Download"}
                      </Button>
                    </div>
                  ))}
                </div>
              )
            ) : null}
          </div>

          <div className="picker-extras">
            <label className="check-label">
              Container
              <select
                className="input picker-select"
                value={container}
                onChange={(e) => setContainer(e.target.value)}
                aria-label="Output container"
              >
                <option value="">Auto</option>
                <option value="mp4">MP4</option>
                <option value="mkv">MKV</option>
                <option value="webm">WebM</option>
              </select>
            </label>
            <label className="check-label">
              <input type="checkbox" checked={embedThumbnail} onChange={(e) => setEmbedThumbnail(e.target.checked)} />
              Embed thumbnail
            </label>
            <label className="check-label">
              <input
                type="checkbox"
                checked={splitChapters}
                disabled={probe.chapters.length === 0}
                onChange={(e) => setSplitChapters(e.target.checked)}
              />
              Split by chapters
            </label>
            <label className="check-label">
              <input
                type="checkbox"
                checked={writeSubtitles}
                disabled={subtitleLangs.length === 0}
                onChange={(e) => setWriteSubtitles(e.target.checked)}
              />
              Write subtitles
            </label>
          </div>

          <div className="picker-extras picker-mode-row">
            <span className="picker-mode-label">Download engine</span>
            <div className="picker-mode-toggle" role="radiogroup" aria-label="Download engine">
              <button
                type="button"
                role="radio"
                aria-checked={mode === "delegate"}
                className={mode === "delegate" ? "mode-chip is-active" : "mode-chip"}
                onClick={() => setMode("delegate")}
              >
                Delegate
              </button>
              <button
                type="button"
                role="radio"
                aria-checked={mode === "accelerated"}
                className={mode === "accelerated" ? "mode-chip is-active" : "mode-chip"}
                onClick={() => setMode("accelerated")}
              >
                Accelerated
              </button>
            </div>
            <span className="muted-note">
              {mode === "accelerated"
                ? "Getrix downloads directly and merges. Falls back to Delegate if the site refuses."
                : "yt-dlp downloads and merges."}
            </span>
          </div>

          {submitError ? <p className="media-error" role="alert">{submitError}</p> : null}
          <div className="dialog-foot">
            <span className="picker-estimate num">
              {tab === "playlist"
                ? "Per entry"
                : estimated !== null
                  ? `Estimated size: ${formatBytes(estimated)}`
                  : "Estimated size: unknown"}
            </span>
            <span className="spacer" />
            <Button variant="ghost" onClick={onClose}>Cancel</Button>
            <Button variant="primary" loading={submitting} disabled={tab === "playlist" || !selection} onClick={submit}>
              Download
            </Button>
          </div>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}

function FormatTable({
  formats,
  selection,
  onSelect,
  audioOnly,
}: {
  formats: MediaFormat[];
  selection: Selection;
  onSelect: (formatId: string) => void;
  audioOnly: boolean;
}) {
  if (formats.length === 0) {
    return <p className="muted-note">{audioOnly ? "No audio only formats reported." : "No video formats reported."}</p>;
  }
  return (
    <table className="detail-table">
      <thead>
        <tr>
          <th scope="col">Format</th>
          <th scope="col">{audioOnly ? "Bitrate" : "Resolution"}</th>
          <th scope="col">FPS</th>
          <th scope="col">Codec</th>
          <th scope="col">Size</th>
          <th scope="col">Streams</th>
          <th scope="col">Protocol</th>
        </tr>
      </thead>
      <tbody>
        {formats.map((f) => {
          const id = f.format_id ?? "";
          const selected = selection?.kind === "format" && selection.formatId === id;
          return (
            <tr
              key={id}
              className="picker-row"
              data-selected={selected}
              onClick={() => onSelect(id)}
              aria-selected={selected}
            >
              <td className="num">{id}</td>
              <td className="num">
                {audioOnly
                  ? f.abr
                    ? `${Math.round(f.abr)} kbps`
                    : f.tbr
                      ? `${Math.round(f.tbr)} kbps`
                      : "unknown"
                  : resolutionOf(f)}
              </td>
              <td className="num">{!audioOnly && f.fps ? Math.round(f.fps) : "unknown"}</td>
              <td className="num">{shortCodec(audioOnly ? f.acodec : f.vcodec)}</td>
              <td className="num">
                {(() => {
                  const s = formatSize(f);
                  return s !== null ? formatBytes(s) : "unknown";
                })()}
              </td>
              <td className="num">{f.video_only ? "video only — audio merged in" : f.audio_only ? "audio only" : f.combined ? "video + audio" : "unknown"}</td>
              <td className="num">{f.protocol ?? "unknown"}</td>
            </tr>
          );
        })}
      </tbody>
    </table>
  );
}
