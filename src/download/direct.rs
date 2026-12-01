
use super::progress::ProgressTracker;
use super::state::{DownloadState, SegmentState};
use super::{DownloadManager, human_bytes};
use crate::config::state_path;
use crate::http::headers_map;
use crate::model::DownloadJob;
use anyhow::{Result, bail};
use futures_util::StreamExt;
use reqwest::header::{ACCEPT_RANGES, CONTENT_LENGTH, CONTENT_RANGE, ETAG, RANGE};
use std::path::{Path, PathBuf};
use tokio::fs::OpenOptions;
use tokio::io::{AsyncSeekExt, AsyncWriteExt, BufWriter};

#[derive(Clone)]
struct Probe {
    total: Option<u64>,
    etag: Option<String>,
    ranges: bool,
}

/// Downloads into a single preallocated `.part` file. Each segment owns its own file
/// handle and writes at a fixed byte offset, so no second copy pass is needed.
pub async fn download(
    manager: &DownloadManager,
    job: &DownloadJob,
    tracker: &ProgressTracker,
) -> Result<PathBuf> {
    // googlevideo throttles or refuses plain and parallel transfers; a single
    // bounded-range GET is the reliable pattern. Probe with a 1-byte range and
    // force one segment so the request stays bounded end to end.
    let gvideo = job.format.url.contains("googlevideo.com");
    let probe = if gvideo {
        probe_bounded(manager, job).await?
    } else {
        probe(manager, job).await?
    };
    if !probe.ranges || probe.total.is_none() || probe.total == Some(0) {
        return stream_single(manager, job, tracker, probe.total).await;
    }
    let total = probe.total.unwrap();
    let segment_bytes = target_segment_bytes(manager, total, job);
    let count = if gvideo {
        1
    } else {
        manager
            .config
            .segments
            .min(total.div_ceil(segment_bytes).max(1) as usize)
            .clamp(1, 64)
    };
    let chunk = total.div_ceil(count as u64);
    let segments: Vec<SegmentState> = (0..count)
        .map(|index| {
            let start = index as u64 * chunk;
            let end = (start + chunk - 1).min(total - 1);
            SegmentState {
                index,
                start,
                end,
                done: 0,
            }
        })
        .collect();

    let state_file = state_path(&job.destination);
    let part = single_part_path(&job.destination);
    let mut state = DownloadState::load(&state_file, &job.format.url)
        .filter(|s| s.matches(Some(total), &probe.etag) && s.segments.len() == count)
        .unwrap_or_else(|| {
            DownloadState::new(
                &job.format.url,
                Some(total),
                probe.etag.clone(),
                segments.clone(),
            )
        });

    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&part)
        .await?;
    if file.metadata().await?.len() != total {
        file.set_len(total).await?;
    }
    drop(file);

    for segment in &mut state.segments {
        segment.done = segment.done.min(segment.end - segment.start + 1);
    }
    state.save(&state_file).ok();
    tracker.add(state.segments.iter().map(|s| s.done).sum());
    tracker.set_segment_count(count);
    for (index, segment) in state.segments.iter().enumerate() {
        if segment.done == segment.end - segment.start + 1 {
            tracker.mark_segment(index);
        }
    }

    let mut tasks = futures_util::stream::iter(state.segments.clone().into_iter().map(|segment| {
        let tracker = tracker.clone();
        let path = part.clone();
        async move {
            let index = segment.index;
            let result = super::segment::run(manager, job, &segment, &tracker, &path).await;
            (index, result)
        }
    }))
    .buffer_unordered(count);

    let mut failures = Vec::new();
    while let Some((index, result)) = tasks.next().await {
        match result {
            Ok(()) => {
                if let Some(segment) = state.segments.iter_mut().find(|s| s.index == index) {
                    segment.done = segment.end - segment.start + 1;
                }
                tracker.mark_segment(index);
                state.save(&state_file).ok();
            }
            Err(error) => failures.push(error.to_string()),
        }
    }
    if !failures.is_empty() {
        if count > 1 {
            // Some origins break under parallel ranges. Retry once as a single stream.
            tokio::fs::remove_file(&part).await.ok();
            tokio::fs::remove_file(&state_file).await.ok();
            tracker.reset();
            tracker.set_segment_count(1);
            let result = stream_single(manager, job, tracker, Some(total)).await;
            tracker.mark_segment(0);
            return result;
        }
        bail!("segment failures: {}", failures.join("; "));
    }
    let written = tokio::fs::metadata(&part).await?.len();
    if written != total {
        return Err(crate::error::RatataError::Incomplete(format!(
            "expected {}, got {}",
            human_bytes(total),
            human_bytes(written)
        ))
        .into());
    }
    tokio::fs::rename(&part, &job.destination).await?;
    tokio::fs::remove_file(&state_file).await.ok();
    Ok(job.destination.clone())
}

fn target_segment_bytes(manager: &DownloadManager, total: u64, job: &DownloadJob) -> u64 {
    let observed = manager
        .average_speed
        .load(std::sync::atomic::Ordering::Relaxed);
    if observed > 0 {
        // Aim for ~200 ms per segment: enough to keep sockets busy without
        // creating so many ranges that the origin throttles us.
        return (observed / 5)
            .clamp(manager.config.min_segment_size, 64 * 1024 * 1024)
            .min(total.max(1));
    }
    let size = job
        .format
        .size
        .unwrap_or(total)
        .div_ceil(manager.config.segments.clamp(1, 64) as u64);
    size.max(manager.config.min_segment_size)
        .max(1)
        .min(total.max(1))
}

/// 1-byte range probe for hosts that reject HEAD: total length comes from
/// Content-Range.
async fn probe_bounded(manager: &DownloadManager, job: &DownloadJob) -> Result<Probe> {
    let headers = headers_map(&job.format.headers)?;
    let timeout = std::time::Duration::from_secs(manager.config.timeout_secs.max(1));
    let response = tokio::time::timeout(
        timeout,
        manager
            .client
            .get(&job.format.url)
            .headers(headers)
            .header(RANGE, "bytes=0-0")
            .send(),
    )
    .await??;
    if !response.status().is_success() {
        bail!("range probe returned {}", response.status());
    }
    let total = response
        .headers()
        .get(CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.rsplit('/').next())
        .and_then(|v| v.parse().ok());
    Ok(Probe {
        total,
        etag: None,
        ranges: total.is_some(),
    })
}

async fn probe(manager: &DownloadManager, job: &DownloadJob) -> Result<Probe> {
    let headers = headers_map(&job.format.headers)?;
    let timeout = std::time::Duration::from_secs(manager.config.timeout_secs.max(1));
    let head = tokio::time::timeout(
        timeout,
        manager
            .client
            .head(&job.format.url)
            .headers(headers.clone())
            .send(),
    )
    .await;
    if let Ok(Ok(response)) = head
        && response.status().is_success()
    {
        let total = response
            .headers()
            .get(CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse().ok());
        let etag = response
            .headers()
            .get(ETAG)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let ranges = response
            .headers()
            .get(ACCEPT_RANGES)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| !v.eq_ignore_ascii_case("none"));
        return Ok(Probe {
            total,
            etag,
            ranges,
        });
    }

    // Some hosts reject HEAD or byte ranges. Probe briefly, then fall back to a
    // normal streaming GET rather than failing before any bytes are requested.
    let probed = tokio::time::timeout(
        timeout,
        manager
            .client
            .get(&job.format.url)
            .headers(headers)
            .header(RANGE, "bytes=0-0")
            .send(),
    )
    .await;
    let Ok(Ok(response)) = probed else {
        return Ok(Probe {
            total: job.format.size,
            etag: None,
            ranges: false,
        });
    };
    let total = response
        .headers()
        .get(CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.rsplit('/').next())
        .and_then(|v| v.parse().ok())
        .or_else(|| {
            response
                .headers()
                .get(CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse().ok())
        })
        .or(job.format.size);
    let etag = response
        .headers()
        .get(ETAG)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let ranges = response.status().as_u16() == 206;
    Ok(Probe {
        total,
        etag,
        ranges,
    })
}

async fn stream_single(
    manager: &DownloadManager,
    job: &DownloadJob,
    tracker: &ProgressTracker,
    total: Option<u64>,
) -> Result<PathBuf> {
    let part = job
        .destination
        .with_file_name(format!("{}.stream.part", file_name(&job.destination)));
    let mut start = tokio::fs::metadata(&part)
        .await
        .map(|m| m.len())
        .unwrap_or(0);
    let headers = headers_map(&job.format.headers)?;
    let request_timeout = std::time::Duration::from_secs(manager.config.timeout_secs.max(1));
    let mut response = tokio::time::timeout(
        request_timeout,
        manager
            .client
            .get(&job.format.url)
            .headers(headers.clone())
            .header(RANGE, format!("bytes={start}-"))
            .send(),
    )
    .await
    .map_err(|_| anyhow::anyhow!("download stalled while connecting"))??;
    if response.status().as_u16() != 206 {
        start = 0;
        response = tokio::time::timeout(
            request_timeout,
            manager.client.get(&job.format.url).headers(headers).send(),
        )
        .await
        .map_err(|_| anyhow::anyhow!("download stalled while connecting"))??;
    }
    response.error_for_status_ref()?;
    let file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(start == 0)
        .open(&part)
        .await?;
    let mut writer = BufWriter::with_capacity(256 * 1024, file);
    if start > 0 {
        writer.seek(std::io::SeekFrom::Start(start)).await?;
    }
    tracker.add(start);
    let mut stream = response.bytes_stream();
    let stall = std::time::Duration::from_secs(manager.config.timeout_secs.clamp(1, 20));
    loop {
        let next = tokio::time::timeout(stall, stream.next()).await;
        let Some(chunk) = next.map_err(|_| anyhow::anyhow!("download stalled"))? else {
            break;
        };
        manager.gate().await?;
        let chunk = chunk?;
        writer.write_all(&chunk).await?;
        tracker.add(chunk.len() as u64);
    }
    writer.flush().await?;
    tokio::fs::rename(&part, &job.destination).await?;
    let _ = total;
    Ok(job.destination.clone())
}

pub fn single_part_path(destination: &Path) -> PathBuf {
    destination.with_file_name(format!("{}.part", file_name(destination)))
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "ratata".into())
}

pub fn ensure_parent(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    Ok(())
}