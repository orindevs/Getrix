// CSV cell escaping incl. spreadsheet formula injection (finding
// 23): attacker-controlled filenames/URLs starting with =, +, -,
// @, |, % or whitespace-then-formula are neutralised with a
// leading apostrophe, and quoting covers comma/quote/CR/LF/;.
export function csvCell(value: unknown): string {
  let s = String(value ?? "");
  const trimmed = s.replace(/^[\s\t\r]+/, "");
  if (/^[=+\-@|%]/.test(trimmed)) s = `'${s}`;
  return /[",\r\n;]/.test(s) ? `"${s.replace(/"/g, '""')}"` : s;
}
