// P2/P11: shared file-type tile ("thumb") for download rows and
// torrent/media cards, so every list speaks the same density language.
// Rim muted, no-glow: hairline square, paper-2 fill, restrained ink —
// the kind is told by glyph + extension caption, never by a glow or a
// saturated field. No real thumbnail bytes exist for a row (no poster
// asset is fetched), so this tile is the honest stand-in.
import { useState, type ReactNode } from "react";
import { FileIcon, FilmIcon, MagnetIcon } from "./icons";

export type FileKind =
  | "video" | "audio" | "image" | "archive" | "document"
  | "code" | "app" | "torrent" | "file";

const KIND_EXTS: Record<Exclude<FileKind, "file" | "torrent">, string[]> = {
  video: ["mp4", "mkv", "webm", "mov", "avi", "m4v", "ts", "wmv", "flv", "mpg", "mpeg", "3gp"],
  audio: ["mp3", "flac", "wav", "ogg", "m4a", "opus", "aac", "wma", "aiff", "alac"],
  image: ["png", "jpg", "jpeg", "gif", "webp", "avif", "svg", "bmp", "tif", "tiff", "heic", "ico"],
  archive: ["zip", "rar", "7z", "tar", "gz", "bz2", "xz", "zst", "iso", "dmg", "img"],
  document: ["pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "odt", "ods", "txt", "md", "rtf", "epub", "csv"],
  code: ["js", "ts", "tsx", "jsx", "py", "rs", "go", "c", "h", "cpp", "java", "json", "html", "css", "sh", "toml", "yaml", "yml"],
  app: ["exe", "msi", "apk", "appimage", "deb", "rpm", "pkg", "bin", "run"],
};

export function fileExtension(name: string | null | undefined): string {
  if (!name) return "";
  const base = name.split(/[\\/]/).pop() ?? "";
  const dot = base.lastIndexOf(".");
  if (dot <= 0 || dot === base.length - 1) return "";
  const ext = base.slice(dot + 1).toLowerCase();
  return /^[a-z0-9]{1,8}$/.test(ext) ? ext : "";
}

export function fileKind(name: string | null | undefined, source?: string | null): FileKind {
  if (source === "torrent") return "torrent";
  const ext = fileExtension(name);
  if (ext === "torrent") return "torrent";
  for (const [kind, exts] of Object.entries(KIND_EXTS) as [FileKind, string[]][]) {
    if (exts.includes(ext)) return kind;
  }
  return "file";
}

const KIND_LABEL: Record<FileKind, string> = {
  video: "Video", audio: "Audio", image: "Image", archive: "Archive",
  document: "Document", code: "Code", app: "Installer", torrent: "Torrent", file: "File",
};

// Local glyphs in the same 24-viewBox square-cap stroke language as
// icons.tsx, for kinds that set does not cover yet.
function Glyph({ children }: { children: ReactNode }) {
  return (
    <svg aria-hidden="true" viewBox="0 0 24 24" fill="none" stroke="currentColor"
      width={18} height={18} strokeWidth={1.9} strokeLinecap="square" strokeLinejoin="miter">
      {children}
    </svg>
  );
}

function kindGlyph(kind: FileKind): ReactNode {
  switch (kind) {
    case "video": return <FilmIcon />;
    case "torrent": return <MagnetIcon />;
    case "audio": return <Glyph><path d="M9 18V5l10-2v13" /><circle cx="6.5" cy="18" r="2.5" /><circle cx="16.5" cy="16" r="2.5" /></Glyph>;
    case "image": return <Glyph><rect x="3" y="4" width="18" height="16" /><circle cx="8.5" cy="9.5" r="1.8" /><path d="M3 17l5.5-5 4 3.5L17 11l4 4" /></Glyph>;
    case "archive": return <Glyph><path d="M4 4h16v4H4zM5 8v12h14V8" /><path d="M10 12h4" /></Glyph>;
    case "document": return <Glyph><path d="M6 3h8l4 4v14H6z" /><path d="M14 3v4h4" /><path d="M9 12h6M9 16h6" /></Glyph>;
    case "code": return <Glyph><path d="M8 7l-4.5 5L8 17M16 7l4.5 5L16 17" /></Glyph>;
    case "app": return <Glyph><path d="M12 3l8 4.5v9L12 21l-8-4.5v-9z" /><path d="M4 7.5l8 4.5 8-4.5M12 12v9" /></Glyph>;
    default: return <FileIcon />;
  }
}

/** Square rim tile: glyph over a mono extension caption. Decorative —
 *  the row/card already names the file, so it stays out of the a11y tree
 *  except for a title tooltip naming the kind. */
export function FileTypeIcon({ name, source, kind: kindProp }: {
  name?: string | null;
  source?: string | null;
  kind?: FileKind;
}) {
  const kind = kindProp ?? fileKind(name, source);
  const ext = kind === "torrent" ? "torrent" : fileExtension(name);
  const caption = ext ? ext.slice(0, 4) : KIND_LABEL[kind].slice(0, 4).toLowerCase();
  return (
    <span className="file-tile" data-kind={kind} aria-hidden="true" title={KIND_LABEL[kind]}>
      <span className="file-tile-glyph">{kindGlyph(kind)}</span>
      <span className="file-tile-ext">{caption}</span>
    </span>
  );
}

/** Real thumbnail where available (saved media probe thumb, or the
 *  image download itself), honest type tile fallback on absence/error. */
export function RowThumb({ name, source, url }: { name?: string | null; source?: string | null; url?: string | null }) {
  const [failed, setFailed] = useState(false);
  let src: string | null = null;
  try {
    const m = JSON.parse(localStorage.getItem("getrix-thumbs") ?? "{}");
    if (url && m[url]) src = m[url];
  } catch { /* ignore */ }
  if (!src && url && /\.(png|jpe?g|gif|webp|avif|bmp|ico)(\?|#|$)/i.test(url)) src = url;
  if (!src || failed) return <FileTypeIcon name={name} source={source} />;
  return (
    <span className="row-thumb" aria-hidden="true">
      <img src={src} alt="" loading="lazy" onError={() => setFailed(true)} />
    </span>
  );
}
