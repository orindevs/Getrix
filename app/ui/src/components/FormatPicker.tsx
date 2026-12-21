import * as Dialog from "@radix-ui/react-dialog";
import { useMemo, useState } from "react";
import { formatBytes } from "../lib/format";
import type { MediaFormat, MediaProbeInfo } from "../lib/types";
import { Button } from "./Button";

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
  | { kind: "preset"; preset: string }
  | { kind: "format"; formatId: string }
  | null;

function hasVideo(f: MediaFormat): boolean {
  return f.vcodec !== null && f.vcodec !== "none";
}
function hasAudio(f: MediaFormat): boolean {
  return f.acodec !== null && f.acodec !== "none";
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
function estimateForPreset(preset: string, formats: MediaFormat[]): number | null {
  const videos = formats.filter(hasVideo);
  const audios = formats.filter((f) => hasAudio(f) && !hasVideo(f));
  const cap = preset === "1080p" ? 1080 : preset === "720p" ? 720 : null;
  const capped = cap ? videos.filter((f) => (f.height ?? Infinity) <= cap) : videos;
  if (preset === "audio" || preset === "m4a") return largestSize(audios);
  const v = largestSize(capped.length > 0 ? capped : videos);
  const a = largestSize(audios);
  if (v !== null && a !== null) return v + a;
  return v ?? a ?? largestSize(formats);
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

const PRESETS: { id: string; label: string; hint: string; merge?: string }[] = [
  { id: "best", label: "Best available", hint: "Highest quality with audio" },
  { id: "1080p", label: "1080p MP4", hint: "Up to 1080p, merged to MP4", merge: "mp4" },
  { id: "720p", label: "720p MP4", hint: "Up to 720p, merged to MP4", merge: "mp4" },
];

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
  const [selection, setSelection] = useState<Selection>({ kind: "preset", preset: "best" });
  const [container, setContainer] = useState<string>("");
  const [embedThumbnail, setEmbedThumbnail] = useState(false);
  const [splitChapters, setSplitChapters] = useState(false);
  const [writeSubtitles, setWriteSubtitles] = useState(false);
  const [subLangs, setSubLangs] = useState<string[]>([]);
  const [mode, setMode] = useState<"delegate" | "accelerated">("delegate");

  try { if (probe.thumbnail) { const m = JSON.parse(localStorage.getItem("getrix-thumbs") ?? "{}"); m[url] = probe.thumbnail; localStorage.setItem("getrix-thumbs", JSON.stringify(m)); } } catch { /* ignore */ }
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

  const estimated = useMemo(() => {
    if (!selection) return null;
    if (selection.kind === "preset") return estimateForPreset(selection.preset, probe.formats);
    const f = probe.formats.find((x) => x.format_id === selection.formatId);
    return f ? formatSize(f) : null;
  }, [selection, probe]);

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
    if (selection.kind === "preset") {
      choice.preset = selection.preset;
      const presetRow = PRESETS.find((p) => p.id === selection.preset);
      const merge = container || presetRow?.merge;
      if (merge) choice.merge_output_format = merge;
    } else {
      choice.format_selector = selection.formatId;
      choice.format_ids = [selection.formatId];
      if (container) choice.merge_output_format = container;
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
                {PRESETS.map((p) => (
                  <button
                    key={p.id}
                    type="button"
                    className="preset-row"
                    data-selected={selection?.kind === "preset" && selection.preset === p.id}
                    aria-pressed={selection?.kind === "preset" && selection.preset === p.id}
                    onClick={() => setSelection({ kind: "preset", preset: p.id })}
                  >
                    <span className="preset-label">{p.label}</span>
                    <span className="preset-hint">{p.hint}</span>
                    <span className="preset-size num">
                      {(() => {
                        const s = estimateForPreset(p.id, probe.formats);
                        return s !== null ? formatBytes(s) : "unknown size";
                      })()}
                    </span>
                  </button>
                ))}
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
                <button
                  type="button"
                  className="preset-row"
                  data-selected={selection?.kind === "preset" && selection.preset === "audio"}
                  aria-pressed={selection?.kind === "preset" && selection.preset === "audio"}
                  onClick={() => setSelection({ kind: "preset", preset: "audio" })}
                >
                  <span className="preset-label">Audio M4A</span>
                  <span className="preset-hint">Audio only</span>
                  <span className="preset-size num">
                    {(() => {
                      const s = estimateForPreset("audio", probe.formats);
                      return s !== null ? formatBytes(s) : "unknown size";
                    })()}
                  </span>
                </button>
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
              <td className="num">{f.protocol ?? "unknown"}</td>
            </tr>
          );
        })}
      </tbody>
    </table>
  );
}
