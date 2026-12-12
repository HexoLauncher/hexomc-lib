use futures::stream::{self, StreamExt};
use reqwest::{header, Client, Response, StatusCode};
use sha1::{Digest, Sha1};
use sha2::Sha256;
use std::io::SeekFrom;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::Duration;
use tokio::fs;
use tokio::io::{AsyncSeekExt, AsyncWriteExt};

use crate::error::{HexoError, Result};

const MAX_RETRIES: u32 = 3;
const ASSETS_URL: &str = "https://resources.download.minecraft.net";
const SEGMENT_THRESHOLD: u64 = 4 * 1024 * 1024;
const SEGMENT_COUNT: u64 = 8;
static CLIENT: OnceLock<Client> = OnceLock::new();

#[derive(Debug, Clone)]
pub struct DownloadTask {
    pub url: String,
    pub path: PathBuf,
    pub sha1: Option<String>,
    pub sha256: Option<String>,
}

impl DownloadTask {
    pub fn new(url: impl Into<String>, path: impl Into<PathBuf>) -> Self {
        Self {
            url: url.into(),
            path: path.into(),
            sha1: None,
            sha256: None,
        }
    }

    pub fn with_sha1(mut self, sha1: impl Into<String>) -> Self {
        self.sha1 = Some(sha1.into());
        self
    }

    /// Require a matching SHA-256 checksum, in addition to any configured SHA1.
    pub fn with_sha256(mut self, sha256: impl Into<String>) -> Self {
        self.sha256 = Some(sha256.into());
        self
    }

    /// Build a download task for a Minecraft asset.
    pub fn asset(hash: &str, assets_dir: &Path) -> Self {
        let prefix = &hash[..2];
        let url = format!("{}/{}/{}", ASSETS_URL, prefix, hash);
        let path = assets_dir.join("objects").join(prefix).join(hash);
        Self::new(url, path).with_sha1(hash.to_string())
    }
}

/// Verify a local file's SHA1.
pub async fn verify_sha1(path: &Path, expected: &str) -> bool {
    let Ok(data) = fs::read(path).await else {
        return false;
    };
    let mut hasher = Sha1::new();
    hasher.update(&data);
    let result = hex::encode(hasher.finalize());
    result.eq_ignore_ascii_case(expected)
}

/// Verify a local file's SHA-256 checksum.
pub async fn verify_sha256(path: &Path, expected: &str) -> bool {
    let Ok(data) = fs::read(path).await else {
        return false;
    };
    hex::encode(Sha256::digest(&data)).eq_ignore_ascii_case(expected)
}

/// Check every checksum supplied by the caller.
pub(crate) async fn verify_task(task: &DownloadTask) -> bool {
    if task.sha1.is_none() && task.sha256.is_none() {
        return false;
    }
    if let Some(expected) = &task.sha1 {
        if !verify_sha1(&task.path, expected).await {
            return false;
        }
    }
    if let Some(expected) = &task.sha256 {
        if !verify_sha256(&task.path, expected).await {
            return false;
        }
    }
    true
}

/// Download a single file with optional SHA1 and SHA-256 verification, retrying on failure.
pub async fn download_file(task: &DownloadTask) -> Result<()> {
    download_file_with_progress(task, |_, _| {}).await
}

/// Download and verify a file, reporting downloaded bytes and total bytes.
/// Total is zero when the server omits the content length. Each retry resets the
/// downloaded count to zero. A valid cached file reports its size as both counts.
pub async fn download_file_with_progress<F>(task: &DownloadTask, progress: F) -> Result<()>
where
    F: Fn(usize, usize) + Send + Sync,
{
    if task.path.exists() && verify_task(task).await {
        let size = fs::metadata(&task.path).await?.len() as usize;
        progress(size, size);
        return Ok(());
    }

    if let Some(parent) = task.path.parent() {
        fs::create_dir_all(parent).await?;
    }

    let client = CLIENT.get_or_init(|| {
        Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(30))
            .http1_only()
            .build()
            .expect("failed to build download client")
    });
    let temp_path = temporary_sibling(&task.path, "download");
    let urls = super::mirror::candidate_urls(&task.url);
    let mut last_err = None;

    for attempt in 0..MAX_RETRIES.max(urls.len() as u32) {
        let url = &urls[(attempt as usize).min(urls.len() - 1)];
        match try_download(client, url, &temp_path, &progress).await {
            Ok(()) => {
                let mut temp_task = task.clone();
                temp_task.path = temp_path.clone();
                if !verify_task(&temp_task).await && (task.sha1.is_some() || task.sha256.is_some())
                {
                    last_err = Some(HexoError::ChecksumMismatch {
                        path: task.path.display().to_string(),
                    });
                    continue;
                }
                if let Err(error) = replace_file(&temp_path, &task.path).await {
                    last_err = Some(error);
                    continue;
                }
                return Ok(());
            }
            Err(e) => {
                last_err = Some(e);
            }
        }
    }

    let _ = fs::remove_file(&temp_path).await;

    Err(last_err.unwrap_or(HexoError::DownloadFailed {
        url: task.url.clone(),
    }))
}

fn temporary_sibling(path: &Path, kind: &str) -> PathBuf {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("file");
    path.with_file_name(format!(".{name}.{kind}-{}", uuid::Uuid::new_v4()))
}

async fn replace_file(source: &Path, destination: &Path) -> Result<()> {
    if !destination.exists() {
        fs::rename(source, destination).await?;
        return Ok(());
    }

    let backup = temporary_sibling(destination, "backup");
    fs::rename(destination, &backup).await?;
    if let Err(error) = fs::rename(source, destination).await {
        let _ = fs::rename(&backup, destination).await;
        return Err(error.into());
    }
    fs::remove_file(backup).await?;
    Ok(())
}

async fn try_download<F>(client: &Client, url: &str, path: &Path, progress: &F) -> Result<()>
where
    F: Fn(usize, usize) + Send + Sync,
{
    let response = client.get(url).send().await?.error_for_status()?;
    let total = response.content_length().unwrap_or(0);
    let ranged = response
        .headers()
        .get(header::ACCEPT_RANGES)
        .is_some_and(|value| value.as_bytes().eq_ignore_ascii_case(b"bytes"));
    if total < SEGMENT_THRESHOLD || !ranged {
        return download_stream(response, path, progress).await;
    }

    let final_url = response.url().as_str().to_owned();
    let segment_size = total / SEGMENT_COUNT;
    fs::File::create(path).await?.set_len(total).await?;
    progress(0, total as usize);
    let downloaded = AtomicU64::new(0);
    let report_chunk = |len| {
        let done = downloaded.fetch_add(len, Ordering::Relaxed) + len;
        progress(done as usize, total as usize);
    };
    let mut first = Some(response);
    let segments = (0..SEGMENT_COUNT).map(|index| {
        let start = index * segment_size;
        let end = if index == SEGMENT_COUNT - 1 {
            total
        } else {
            start + segment_size
        };
        download_segment(
            client,
            &final_url,
            first.take(),
            path,
            start..end,
            &report_chunk,
        )
    });

    futures::future::try_join_all(segments).await?;
    Ok(())
}

async fn request_range(client: &Client, url: &str, range: Range<u64>) -> Result<Response> {
    let response = client
        .get(url)
        .header(
            header::RANGE,
            format!("bytes={}-{}", range.start, range.end - 1),
        )
        .send()
        .await?
        .error_for_status()?;
    if response.status() != StatusCode::PARTIAL_CONTENT {
        return Err(HexoError::DownloadFailed {
            url: url.to_string(),
        });
    }
    Ok(response)
}

async fn download_segment(
    client: &Client,
    url: &str,
    mut response: Option<Response>,
    path: &Path,
    range: Range<u64>,
    report_chunk: &impl Fn(u64),
) -> Result<()> {
    let mut file = fs::OpenOptions::new().write(true).open(path).await?;
    let mut position = range.start;
    let mut failures = 0;
    while position < range.end {
        let result = async {
            let response = match response.take() {
                Some(response) => response,
                None => request_range(client, url, position..range.end).await?,
            };
            file.seek(SeekFrom::Start(position)).await?;
            let mut stream = response.bytes_stream();
            while position < range.end {
                let Some(chunk) = stream.next().await else {
                    break;
                };
                let chunk = chunk?;
                let len = chunk.len().min((range.end - position) as usize);
                file.write_all(&chunk[..len]).await?;
                position += len as u64;
                report_chunk(len as u64);
            }
            Result::Ok(())
        }
        .await;
        if let Err(error) = result {
            failures += 1;
            if failures == MAX_RETRIES {
                return Err(error);
            }
        }
    }
    file.flush().await?;
    Ok(())
}

async fn download_stream<F>(response: Response, path: &Path, progress: &F) -> Result<()>
where
    F: Fn(usize, usize) + Send + Sync,
{
    let total = response.content_length().unwrap_or(0) as usize;
    let mut downloaded = 0usize;
    progress(0, total);
    let mut file = fs::File::create(path).await?;
    let mut stream = response.bytes_stream();

    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        file.write_all(&chunk).await?;
        downloaded = downloaded.saturating_add(chunk.len());
        progress(downloaded, total);
    }
    file.flush().await?;
    Ok(())
}

/// Download a batch of files concurrently.
///
/// `concurrency`: max simultaneous downloads
/// `progress`: callback (done, total)
pub async fn download_batch<F>(
    tasks: Vec<DownloadTask>,
    concurrency: usize,
    progress: F,
) -> Result<()>
where
    F: Fn(usize, usize) + Send + Sync + 'static,
{
    let total = tasks.len();
    let progress = std::sync::Arc::new(progress);
    let counter = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));

    let results: Vec<Result<()>> = stream::iter(tasks)
        .map(|task| {
            let progress = progress.clone();
            let counter = counter.clone();
            async move {
                let result = download_file(&task).await;
                let done = counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                progress(done, total);
                result
            }
        })
        .buffer_unordered(concurrency)
        .collect()
        .await;

    for r in results {
        r?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha1::{Digest, Sha1};
    use std::io::Write;
    use tempfile::NamedTempFile;

    const ABC_SHA256: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    #[tokio::test]
    async fn byte_progress_reports_retries_and_cached_completion() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("archive");
        let (url, server) = serve(vec![(200, "bad"), (200, "abc")]).await;
        let task = DownloadTask::new(url, &path).with_sha256(ABC_SHA256);
        let events = std::sync::Mutex::new(Vec::new());
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            download_file_with_progress(&task, |done, total| {
                events.lock().unwrap().push((done, total))
            }),
        )
        .await
        .unwrap()
        .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), server)
            .await
            .unwrap()
            .unwrap();
        {
            let events = events.lock().unwrap();
            assert_eq!(events.iter().filter(|event| **event == (0, 3)).count(), 2);
            assert_eq!(events.last(), Some(&(3, 3)));
            assert!(events.iter().all(|(done, total)| *total == 3 && *done <= 3));
        }
        events.lock().unwrap().clear();
        download_file_with_progress(&task, |done, total| {
            events.lock().unwrap().push((done, total))
        })
        .await
        .unwrap();
        assert_eq!(*events.lock().unwrap(), vec![(3, 3)]);
    }

    async fn serve(responses: Vec<(u16, &'static str)>) -> (String, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/archive", listener.local_addr().unwrap());
        let handle = tokio::spawn(async move {
            for (status, body) in responses {
                let (mut socket, _) = listener.accept().await.unwrap();
                assert_eq!(read_range(&mut socket).await, None);
                let response = format!("HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                socket.write_all(response.as_bytes()).await.unwrap();
            }
        });
        (url, handle)
    }

    async fn read_range(socket: &mut tokio::net::TcpStream) -> Option<Range<usize>> {
        use tokio::io::AsyncReadExt;

        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            request.push(socket.read_u8().await.unwrap());
        }
        let request = std::str::from_utf8(&request).unwrap();
        request
            .lines()
            .filter_map(|line| line.split_once(':'))
            .find_map(|(name, value)| {
                if !name.eq_ignore_ascii_case("range") {
                    return None;
                }
                let (start, end) = value
                    .trim()
                    .strip_prefix("bytes=")
                    .unwrap()
                    .split_once('-')
                    .unwrap();
                Some(start.parse::<usize>().unwrap()..end.parse::<usize>().unwrap() + 1)
            })
    }

    #[derive(Clone, Copy, PartialEq)]
    enum RangeMode {
        Unsupported,
        Supported,
        Interrupted,
    }

    fn partial_headers(range: &Range<usize>, total: usize) -> String {
        format!(
            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {}-{}/{total}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            range.start,
            range.end - 1,
            range.len()
        )
    }

    async fn serve_large(
        data: std::sync::Arc<[u8]>,
        mode: RangeMode,
    ) -> (String, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/archive", listener.local_addr().unwrap());
        let handle = tokio::spawn(async move {
            let (mut initial, _) = listener.accept().await.unwrap();
            assert_eq!(read_range(&mut initial).await, None);
            let total = data.len();
            let accept_ranges = if mode == RangeMode::Unsupported {
                ""
            } else {
                "Accept-Ranges: bytes\r\n"
            };
            let headers = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {total}\r\n{accept_ranges}Connection: close\r\n\r\n"
            );
            let body = data.clone();
            let initial = tokio::spawn(async move {
                initial.write_all(headers.as_bytes()).await.unwrap();
                let _ = initial.write_all(&body).await;
            });
            if mode == RangeMode::Unsupported {
                initial.await.unwrap();
                return;
            }

            let mut segments = Vec::new();
            for _ in 1..SEGMENT_COUNT {
                let (mut socket, _) = listener.accept().await.unwrap();
                let range = read_range(&mut socket).await.unwrap();
                socket
                    .write_all(partial_headers(&range, total).as_bytes())
                    .await
                    .unwrap();
                segments.push((socket, range));
            }
            let mut interrupted = None;
            for (mut socket, range) in segments.into_iter().rev() {
                if mode == RangeMode::Interrupted && range.end == total {
                    let half = range.start + range.len() / 2;
                    socket.write_all(&data[range.start..half]).await.unwrap();
                    interrupted = Some(half);
                } else {
                    socket.write_all(&data[range]).await.unwrap();
                }
            }
            if let Some(half) = interrupted {
                let (mut socket, _) = listener.accept().await.unwrap();
                let range = read_range(&mut socket).await.unwrap();
                assert_eq!(range, half..total);
                socket
                    .write_all(partial_headers(&range, total).as_bytes())
                    .await
                    .unwrap();
                socket.write_all(&data[range]).await.unwrap();
            }
            initial.await.unwrap();
        });
        (url, handle)
    }

    async fn assert_large_download(mode: RangeMode) {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("archive");
        let total = SEGMENT_THRESHOLD as usize + 13;
        let data: std::sync::Arc<[u8]> = (0..total).map(|index| (index % 251) as u8).collect();
        let (url, server) = serve_large(data.clone(), mode).await;
        let task = DownloadTask::new(url, &path)
            .with_sha1(sha1_of(&data))
            .with_sha256(hex::encode(Sha256::digest(&data)));
        let events = std::sync::Mutex::new(Vec::new());
        tokio::time::timeout(
            Duration::from_secs(10),
            download_file_with_progress(&task, |done, size| {
                events.lock().unwrap().push((done, size));
            }),
        )
        .await
        .unwrap()
        .unwrap();
        server.await.unwrap();
        assert_eq!(fs::read(path).await.unwrap(), &*data);
        let events = events.into_inner().unwrap();
        assert_eq!(events.first(), Some(&(0, total)));
        assert_eq!(events.last(), Some(&(total, total)));
        assert!(events
            .iter()
            .all(|(done, size)| *size == total && *done <= total));
        assert!(events.windows(2).all(|pair| pair[0].0 <= pair[1].0));
    }

    #[tokio::test]
    async fn large_download_uses_parallel_ranges() {
        assert_large_download(RangeMode::Supported).await;
    }

    #[tokio::test]
    async fn large_download_streams_when_ranges_are_not_advertised() {
        assert_large_download(RangeMode::Unsupported).await;
    }

    #[tokio::test]
    async fn interrupted_segment_resumes_from_its_offset() {
        assert_large_download(RangeMode::Interrupted).await;
    }

    #[tokio::test]
    async fn sha256_checks_missing_corrupt_and_uppercase_hashes() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("archive");
        assert!(!verify_sha256(&path, ABC_SHA256).await);
        fs::write(&path, b"abc").await.unwrap();
        assert!(verify_sha256(&path, ABC_SHA256).await);
        assert!(verify_sha256(&path, &ABC_SHA256.to_uppercase()).await);
        fs::write(&path, b"corrupt").await.unwrap();
        assert!(!verify_sha256(&path, ABC_SHA256).await);
    }

    #[tokio::test]
    async fn sha256_download_retries_and_replaces_invalid_cache() {
        for cached in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let path = temp.path().join("archive");
            if cached {
                fs::write(&path, b"stale").await.unwrap();
            }
            let (url, server) = serve(vec![(200, "corrupt"), (200, "abc")]).await;
            let task = DownloadTask::new(url, &path).with_sha256(ABC_SHA256);
            tokio::time::timeout(std::time::Duration::from_secs(5), download_file(&task))
                .await
                .unwrap()
                .unwrap();
            tokio::time::timeout(std::time::Duration::from_secs(5), server)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(fs::read(&path).await.unwrap(), b"abc");
        }
    }

    #[tokio::test]
    async fn sha256_download_rejects_corruption_after_retries() {
        let temp = tempfile::tempdir().unwrap();
        let (url, server) = serve(vec![(200, "corrupt"); MAX_RETRIES as usize]).await;
        let task = DownloadTask::new(url, temp.path().join("archive")).with_sha256(ABC_SHA256);
        let result = tokio::time::timeout(std::time::Duration::from_secs(5), download_file(&task))
            .await
            .unwrap();
        assert!(matches!(result, Err(HexoError::ChecksumMismatch { .. })));
        tokio::time::timeout(std::time::Duration::from_secs(5), server)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn all_configured_checksums_must_match() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("archive");
        fs::write(&path, b"abc").await.unwrap();
        let task = DownloadTask::new("http://127.0.0.1:0/archive", &path)
            .with_sha1(sha1_of(b"abc"))
            .with_sha256(ABC_SHA256);
        download_file(&task).await.unwrap();
        assert!(!verify_task(&task.clone().with_sha1(sha1_of(b"wrong"))).await);
        assert!(!verify_task(&task.with_sha256("0".repeat(64))).await);
    }

    #[tokio::test]
    async fn http_errors_do_not_overwrite_cached_file() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("archive");
        fs::write(&path, b"existing").await.unwrap();
        let (url, server) = serve(vec![(404, "not found"); MAX_RETRIES as usize]).await;
        let task = DownloadTask::new(url, &path).with_sha256(ABC_SHA256);
        let result = tokio::time::timeout(std::time::Duration::from_secs(5), download_file(&task))
            .await
            .unwrap();
        assert!(result.is_err());
        tokio::time::timeout(std::time::Duration::from_secs(5), server)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(fs::read(&path).await.unwrap(), b"existing");
    }

    fn sha1_of(data: &[u8]) -> String {
        let mut hasher = Sha1::new();
        hasher.update(data);
        hex::encode(hasher.finalize())
    }

    #[tokio::test]
    async fn verify_sha1_correct() {
        let data = b"hello hexomc-lib";
        let mut f = NamedTempFile::new().unwrap();
        f.write_all(data).unwrap();
        let expected = sha1_of(data);
        assert!(verify_sha1(f.path(), &expected).await);
    }

    #[tokio::test]
    async fn verify_sha1_wrong_hash() {
        let data = b"hello hexomc-lib";
        let mut f = NamedTempFile::new().unwrap();
        f.write_all(data).unwrap();
        assert!(!verify_sha1(f.path(), "0000000000000000000000000000000000000000").await);
    }

    #[tokio::test]
    async fn verify_sha1_missing_file() {
        assert!(!verify_sha1(std::path::Path::new("/nonexistent/file.bin"), "abc").await);
    }

    #[tokio::test]
    async fn download_skips_existing_valid_file() {
        let data = b"cached content";
        let mut f = NamedTempFile::new().unwrap();
        f.write_all(data).unwrap();
        let sha1 = sha1_of(data);

        // Unreachable URL, but the matching sha1 means the download is skipped.
        let task = DownloadTask::new("http://127.0.0.1:0/nonexistent", f.path()).with_sha1(sha1);

        assert!(download_file(&task).await.is_ok());
    }

    #[tokio::test]
    async fn download_without_checksum_replaces_existing_file() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("archive");
        fs::write(&path, b"old").await.unwrap();
        let (url, server) = serve(vec![(200, "new")]).await;
        download_file(&DownloadTask::new(url, &path)).await.unwrap();
        server.await.unwrap();
        assert_eq!(fs::read(path).await.unwrap(), b"new");
    }
}
