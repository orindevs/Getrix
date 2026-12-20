export type PieceSnapshot = { count: number; verified: number[] };
export type PieceGroup = { first: number; last: number; verified: number; total: number };

/** Hash-verified pieces only. Aggregate large torrents into a bounded grid. */
export function groupVerifiedPieces(snapshot: PieceSnapshot): PieceGroup[] | null {
  const { count, verified } = snapshot;
  if (!Number.isSafeInteger(count) || count < 0 || !Array.isArray(verified) ||
      verified.length !== Math.ceil(count / 8) ||
      verified.some((byte) => !Number.isInteger(byte) || byte < 0 || byte > 255)) return null;
  const groups: PieceGroup[] = [];
  const width = Math.max(1, Math.ceil(count / 256));
  for (let first = 0; first < count; first += width) {
    const last = Math.min(first + width, count);
    let complete = 0;
    for (let i = first; i < last; i++) complete += ((verified[Math.floor(i / 8)] ?? 0) >> (7 - i % 8)) & 1;
    groups.push({ first, last: last - 1, verified: complete, total: last - first });
  }
  return groups;
}

export function PieceMap({ snapshot }: { snapshot: PieceSnapshot | null }) {
  if (snapshot === null) return <p className="muted-note">Verified piece information is not available yet.</p>;
  const groups = groupVerifiedPieces(snapshot);
  if (!groups) return <p role="alert">Invalid piece information received.</p>;
  const complete = groups.reduce((sum, group) => sum + group.verified, 0);
  return <div className="piece-map-wrap">
    <p>{complete} of {snapshot.count} pieces verified</p>
    {groups.length > 0 ? <div className="piece-map" role="img" aria-label={`${complete} of ${snapshot.count} pieces verified`}>
      {groups.map((group) => <span key={group.first} className={`piece-map-cell ${group.verified === group.total ? "is-complete" : group.verified ? "is-partial" : "is-missing"}`} title={`Pieces ${group.first + 1}–${group.last + 1}: ${group.verified} of ${group.total} verified`} />)}
    </div> : <p className="muted-note">No pieces to display.</p>}
    <p className="muted-note">Each square represents one or more pieces. A mixed square contains both verified and unverified pieces; in-flight blocks are not shown.</p>
  </div>;
}
