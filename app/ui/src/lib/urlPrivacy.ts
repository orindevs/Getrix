/** Display the network origin without userinfo, path, query or fragment.
 * Full addresses may contain credentials or signed tokens in any of those parts.
 * This is presentation-only: requests and explicit copy actions use the original.
 */
export function privateUrlSummary(raw: string): string {
  try {
    const url = new URL(raw);
    if (["http:", "https:", "ftp:"].includes(url.protocol) && url.host) {
      return `${url.protocol}//${url.host} — address details hidden`;
    }
  } catch {
    // An unparseable value may itself contain secrets; do not display it.
  }
  return "Address hidden";
}
