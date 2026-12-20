//! Bounded file-selection planning for v1 torrents. Planning does not itself
//! enforce allocation, priorities, download limits, or filesystem safety.
use crate::{metainfo::Metainfo, TorrentError};
const MAX_PIECES: usize = 500_000;
fn bad(message: &str) -> TorrentError {
    TorrentError::Rejected(message.into())
}
/// Marks each entire piece intersecting a selected nonempty file. Pieces
/// straddling selected and skipped files are required in full for verification.
/// Selected empty files require no pieces. All-unselected input is allowed.
pub fn required_pieces(meta: &Metainfo, selected: &[bool]) -> Result<Vec<bool>, TorrentError> {
    if selected.len() != meta.files.len()
        || meta.piece_length == 0
        || meta.pieces.len() > MAX_PIECES
        || meta.total_size.div_ceil(meta.piece_length) != meta.pieces.len() as u64
    {
        return Err(bad("invalid selection or piece layout"));
    }
    let mut result = vec![false; meta.pieces.len()];
    let mut offset = 0u64;
    for (file, chosen) in meta.files.iter().zip(selected) {
        let end = offset
            .checked_add(file.length)
            .filter(|e| *e <= meta.total_size)
            .ok_or_else(|| bad("invalid file layout"))?;
        if *chosen && end > offset {
            let first = usize::try_from(offset / meta.piece_length)
                .map_err(|_| bad("piece index overflow"))?;
            let last = usize::try_from((end - 1) / meta.piece_length)
                .map_err(|_| bad("piece index overflow"))?;
            result
                .get_mut(first..=last)
                .ok_or_else(|| bad("piece range outside layout"))?
                .fill(true);
        }
        offset = end;
    }
    if offset != meta.total_size {
        return Err(bad("file layout length mismatch"));
    }
    Ok(result)
}
