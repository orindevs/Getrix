//! Explicit restart-record helpers for managed torrent lifecycle commands.
//! Restores always begin paused and recheck files; no persisted bitmap is trusted.
use dm_core::DmError;
use dm_store::{DownloadRow, NewDownload, Store, TorrentResumeRecord};
use dm_torrent::{
    magnet,
    rqbit_backend::{GetrixDownloadBudget, RqbitBackend},
    AddOptions, FilePriority, ResolvedTorrent, TorrentLimits,
};

/// Capture the accepted metadata and caller-chosen priorities without creating
/// a job or starting transfer. A magnet preview may already have used the network.
pub fn make_record(
    preview: &ResolvedTorrent,
    priorities: &[FilePriority],
    limits: TorrentLimits,
) -> Result<TorrentResumeRecord, DmError> {
    make_record_sequential(preview, priorities, limits, false)
}

/// Capture restart inputs with an explicit sequential request preference.
pub fn make_record_sequential(
    preview: &ResolvedTorrent,
    priorities: &[FilePriority],
    limits: TorrentLimits,
    sequential: bool,
) -> Result<TorrentResumeRecord, DmError> {
    if priorities.len() != preview.metadata().files.len()
        || priorities.iter().all(|p| *p == FilePriority::Skip)
        || limits.download_bps > 1_000_000_000
        || limits.upload_bps > 1_000_000_000
    {
        return Err(DmError::new(
            "invalid_torrent_record",
            "Invalid torrent selection or limits",
        ));
    }
    Ok(TorrentResumeRecord {
        metainfo: preview.metainfo().to_vec(),
        expected_infohash: Some(preview.metadata().infohash_v1),
        sequential,
        magnet_trackers: preview.magnet_trackers().to_vec(),
        priorities: priorities
            .iter()
            .map(|p| match p {
                FilePriority::Skip => 0,
                FilePriority::Normal => 1,
                FilePriority::High => 2,
            })
            .collect(),
        download_limit_bps: limits.download_bps,
        upload_limit_bps: limits.upload_bps,
    })
}

/// Atomically stage a validated preview and download row with auto-start off.
/// This does not create payload files, start a backend, or join the queue.
/// The row is stored user-paused; the caller may explicitly start it afterward.
pub fn stage_record(
    store: &Store,
    input: &NewDownload,
    preview: &ResolvedTorrent,
    priorities: &[FilePriority],
    limits: TorrentLimits,
    sequential: bool,
) -> Result<DownloadRow, DmError> {
    if input.source != "torrent" {
        return Err(DmError::new(
            "invalid_torrent_record",
            "Download is not a torrent",
        ));
    }
    let record = make_record_sequential(preview, priorities, limits, sequential)?;
    validate_magnet_identity(&input.url, preview.metadata().infohash_v1)?;
    store
        .insert_torrent_download(input, &record)
        .map_err(|e| e.to_dm_error())
}

fn validate_magnet_identity(url: &str, expected: [u8; 20]) -> Result<(), DmError> {
    if url
        .split_once(':')
        .is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case("magnet"))
    {
        let actual = magnet::v1_infohash(url)
            .map_err(|_| DmError::new("invalid_torrent_record", "Stored magnet is invalid"))?;
        if actual != expected {
            return Err(DmError::new(
                "invalid_torrent_record",
                "Stored magnet infohash differs from the restart record",
            ));
        }
    }
    Ok(())
}

/// Explicitly reopen a stored job in paused/checking state. This does not
/// update download state, join the queue, resume automatically, or recover
/// deletion intent. The caller must serialize job lifecycle changes.
pub fn restore_paused(store: &Store, backend: &RqbitBackend, id: &str) -> Result<String, DmError> {
    restore_paused_with_budget(store, backend, id, None)
}

/// Restore a paused job with a caller-supplied queue budget installed before
/// it can start. The caller remains responsible for lifecycle serialization.
pub fn restore_paused_with_budget(
    store: &Store,
    backend: &RqbitBackend,
    id: &str,
    budget: Option<std::sync::Arc<dyn GetrixDownloadBudget>>,
) -> Result<String, DmError> {
    let (row, record) = store
        .torrent_resume_snapshot(id)
        .map_err(|e| e.to_dm_error())?
        .ok_or_else(|| DmError::new("not_found", "Torrent download not found"))?;
    if row.source != "torrent" {
        return Err(DmError::new(
            "invalid_torrent_record",
            "Download is not a torrent",
        ));
    }
    let record = record.ok_or_else(|| {
        DmError::new(
            "invalid_torrent_record",
            "Torrent restart record is missing",
        )
    })?;
    let expected = record.expected_infohash.ok_or_else(|| {
        DmError::new(
            "invalid_torrent_record",
            "Legacy torrent record requires re-import",
        )
    })?;
    validate_magnet_identity(&row.url, expected)?;
    let priorities = record
        .priorities
        .iter()
        .map(|p| match p {
            0 => Ok(FilePriority::Skip),
            1 => Ok(FilePriority::Normal),
            2 => Ok(FilePriority::High),
            _ => Err(DmError::new(
                "invalid_torrent_record",
                "Invalid stored torrent priority",
            )),
        })
        .collect::<Result<Vec<_>, _>>()?;
    backend
        .restore_verified_with_budget(
            record.metainfo,
            expected,
            &record.magnet_trackers,
            AddOptions {
                save_path: row.save_path.into(),
                paused: true,
            },
            &priorities,
            record.sequential,
            TorrentLimits {
                download_bps: record.download_limit_bps,
                upload_bps: record.upload_limit_bps,
            },
            budget,
        )
        .map_err(|error| DmError::new("torrent_restore_failed", error.to_string()))
}
