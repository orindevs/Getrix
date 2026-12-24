// P2/P11: shared file-type tile ("thumb") for download rows and
// torrent/media cards, so every list speaks the same density language.
// Rim muted, no-glow: hairline square, paper-2 fill, restrained ink —
// the kind is told by glyph + extension caption, never by a glow or a
// saturated field. No real thumbnail bytes exist for a row (no poster
// asset is fetched), so this tile is the honest stand-in.
import { useState, type ReactNode } from "react";
import { cachedThumbnail } from "../lib/thumbCache";
import { hasSensitiveQuery, safeThumbnailUrl } from "../lib/urlPrivacy";
import { ArchiveIcon, CodeIcon, FileIcon, FileTextIcon, FilmIcon, ImageIcon, MagnetIcon, MusicIcon, PackageIcon } from "./icons";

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

function kindGlyph(kind: FileKind): ReactNode {
  switch (kind) {
    case "video": return <FilmIcon />;
    case "torrent": return <MagnetIcon />;
    case "audio": return <MusicIcon />;
    case "image": return <ImageIcon />;
    case "archive": return <ArchiveIcon />;
    case "document": return <FileTextIcon />;
    case "code": return <CodeIcon />;
    case "app": return <PackageIcon />;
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
  let src: string | null = cachedThumbnail(url, name);
  // Direct image URL only when unsigned https public: rendering a
  // row must not consume a signed link or probe a LAN host.
  if (!src && url && /\.(png|jpe?g|gif|webp|avif|bmp|ico)$/i.test(url.split(/[?#]/)[0] ?? "")
      && !url.includes("?") && !hasSensitiveQuery(url)) {
    src = safeThumbnailUrl(url);
  }
  if (!src || failed) return <FileTypeIcon name={name} source={source} />;
  return (
    <span className="row-thumb" aria-hidden="true">
      <img src={src} alt="" loading="lazy" referrerPolicy="no-referrer" onError={() => setFailed(true)} />
    </span>
  );
}
