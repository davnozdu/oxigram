//! Local HTTP/1.1 Range streaming server for Telegram videos -> `xreal_miniplay`.
//!
//! Instead of downloading an entire video to eMMC before starting playback,
//! `oxigram-native` exposes a tiny loopback HTTP server on `127.0.0.1:<port>`
//! that translates HTTP `Range: bytes=start-end` requests directly into
//! Telegram 512 KiB chunk fetches (`StreamMedia::read_chunk`), with a small
//! 8 MiB in-memory LRU cache so MP4 moov-atom probing and seeking are instant.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use oxigram_core::chats::{self, StreamMedia};
use oxigram_core::tr;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const CACHE_CHUNKS: usize = 16; // 16 * 512 KiB = 8 MiB

/// Chunks requested beyond the one being sent.
const READ_AHEAD: usize = 2;

/// Requests in flight; dropped with the connection (a seek opens a new one).
struct Ahead(VecDeque<tokio::task::JoinHandle<Result<Arc<Vec<u8>>, String>>>);

impl Drop for Ahead {
    fn drop(&mut self) {
        for task in &self.0 {
            task.abort();
        }
    }
}

struct ActiveStream {
    token: u64,
    /// The chat and message it plays.
    source: (i64, i32),
    media: StreamMedia,
    cache: tokio::sync::Mutex<VecDeque<(i32, Arc<Vec<u8>>)>>,
}

impl ActiveStream {
    async fn chunk(&self, index: i32) -> Result<Arc<Vec<u8>>, String> {
        {
            let mut cache = self.cache.lock().await;
            if let Some(pos) = cache.iter().position(|(k, _)| *k == index) {
                let entry = cache.remove(pos).unwrap();
                let data = entry.1.clone();
                cache.push_back(entry);
                return Ok(data);
            }
        }
        let fetched = self
            .media
            .read_chunk(index)
            .await
            .map_err(|e| e.message)?;
        let data = Arc::new(fetched);
        {
            let mut cache = self.cache.lock().await;
            if !cache.iter().any(|(k, _)| *k == index) {
                if cache.len() >= CACHE_CHUNKS {
                    cache.pop_front();
                }
                cache.push_back((index, data.clone()));
            }
        }
        Ok(data)
    }
}

static PORT: OnceLock<u16> = OnceLock::new();
static ACTIVE: OnceLock<Mutex<Option<Arc<ActiveStream>>>> = OnceLock::new();
static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);

fn active_slot() -> &'static Mutex<Option<Arc<ActiveStream>>> {
    ACTIVE.get_or_init(|| Mutex::new(None))
}

async fn ensure_server() -> Result<u16, String> {
    if let Some(&port) = PORT.get() {
        return Ok(port);
    }
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| format!("stream bind: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("stream addr: {e}"))?
        .port();
    let _ = PORT.set(port);
    tokio::spawn(async move {
        loop {
            let Ok((socket, _)) = listener.accept().await else {
                continue;
            };
            tokio::spawn(async move {
                let _ = serve_conn(socket).await;
            });
        }
    });
    Ok(port)
}

async fn serve_conn(mut socket: TcpStream) -> std::io::Result<()> {
    let mut buf = [0u8; 4096];
    let mut used = 0usize;
    loop {
        if used >= buf.len() {
            return Ok(());
        }
        let n = socket.read(&mut buf[used..]).await?;
        if n == 0 {
            return Ok(());
        }
        used += n;
        if buf[..used].windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
    }

    let req = String::from_utf8_lossy(&buf[..used]);
    let mut lines = req.lines();
    let Some(first) = lines.next() else {
        return Ok(());
    };
    let mut parts = first.split_whitespace();
    let method = parts.next().unwrap_or("");
    let path = parts.next().unwrap_or("");
    if method != "GET" && method != "HEAD" {
        socket
            .write_all(b"HTTP/1.1 405 Method Not Allowed\r\nConnection: close\r\n\r\n")
            .await?;
        return Ok(());
    }

    let token: Option<u64> = path
        .strip_prefix("/video/")
        .and_then(|rest| rest.split('.').next())
        .and_then(|num| num.parse::<u64>().ok());

    let stream = active_slot()
        .lock()
        .ok()
        .and_then(|g| g.clone())
        .filter(|s| Some(s.token) == token);

    let Some(stream) = stream else {
        socket
            .write_all(b"HTTP/1.1 404 Not Found\r\nConnection: close\r\n\r\n")
            .await?;
        return Ok(());
    };

    let mut range_hdr: Option<&str> = None;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("range") {
                range_hdr = Some(v.trim());
                break;
            }
        }
    }

    let total = stream.media.size;
    if total == 0 {
        socket
            .write_all(b"HTTP/1.1 500 Internal Server Error\r\nConnection: close\r\n\r\n")
            .await?;
        return Ok(());
    }

    let (status, start, end) = match range_hdr.and_then(|h| parse_range(h, total)) {
        Some((s, e)) => ("206 Partial Content", s, e),
        None => ("200 OK", 0, total - 1),
    };
    let content_len = end - start + 1;

    let header = if status.starts_with("206") {
        format!(
            "HTTP/1.1 {status}\r\n\
             Content-Type: {}\r\n\
             Accept-Ranges: bytes\r\n\
             Content-Range: bytes {start}-{end}/{total}\r\n\
             Content-Length: {content_len}\r\n\
             Connection: close\r\n\r\n",
            stream.media.mime
        )
    } else {
        format!(
            "HTTP/1.1 {status}\r\n\
             Content-Type: {}\r\n\
             Accept-Ranges: bytes\r\n\
             Content-Length: {content_len}\r\n\
             Connection: close\r\n\r\n",
            stream.media.mime
        )
    };
    socket.write_all(header.as_bytes()).await?;
    if method == "HEAD" {
        return Ok(());
    }

    let mut pos = start;
    let last_idx = (end / StreamMedia::CHUNK) as i32;
    // The next chunks are asked for while this one is being sent: one request
    // at a time would stall the picture for a round trip every 512 KiB.
    let mut ahead = Ahead(VecDeque::with_capacity(READ_AHEAD));
    while pos <= end {
        let idx = (pos / StreamMedia::CHUNK) as i32;
        let offset = (pos % StreamMedia::CHUNK) as usize;
        while ahead.0.len() <= READ_AHEAD && idx + ahead.0.len() as i32 <= last_idx {
            let stream = stream.clone();
            let next = idx + ahead.0.len() as i32;
            ahead.0.push_back(tokio::spawn(async move { stream.chunk(next).await }));
        }
        let Some(task) = ahead.0.front_mut() else { break };
        let chunk = match task.await {
            Ok(Ok(chunk)) => chunk,
            Ok(Err(error)) => {
                eprintln!("xreal: chunk {idx}: {error}");
                break;
            }
            Err(_) => break,
        };
        ahead.0.pop_front();
        if offset >= chunk.len() {
            break;
        }
        let avail = chunk.len() - offset;
        let want = (end - pos + 1) as usize;
        let take = avail.min(want);
        if socket.write_all(&chunk[offset..offset + take]).await.is_err() {
            break;
        }
        pos += take as u64;
    }
    Ok(())
}

fn parse_range(header: &str, total: u64) -> Option<(u64, u64)> {
    let spec = header.strip_prefix("bytes=")?;
    let first = spec.split(',').next()?.trim();
    let (a, b) = first.split_once('-')?;
    if a.is_empty() {
        // Suffix range: bytes=-N
        let suffix: u64 = b.parse().ok()?;
        if suffix == 0 {
            return None;
        }
        let start = total.saturating_sub(suffix);
        return Some((start, total - 1));
    }
    let start: u64 = a.parse().ok()?;
    if start >= total {
        return None;
    }
    let end = if b.is_empty() {
        total - 1
    } else {
        b.parse::<u64>().ok()?.min(total - 1)
    };
    if end < start {
        return None;
    }
    Some((start, end))
}

/// Starts streaming a Telegram video message directly into `xreal_miniplay`
/// over loopback HTTP Range without downloading the whole file first.
pub fn start_video(peer_id: i64, message_id: i32) {
    crate::menus::toast("Открываю видео. Выход из плеера — долгий «Назад»".to_owned());
    let tg = crate::tg();
    crate::run(
        async move {
            let port = ensure_server().await?;
            let media = chats::prepare_stream(tg, peer_id, message_id)
                .await
                .map_err(|e| e.message)?;
            if media.size == 0 {
                return Err("unknown video size".to_owned());
            }
            let source = (peer_id, message_id);
            let mut slot = active_slot().lock().map_err(|e| e.to_string())?;
            // OK pressed twice: the player already has the first link, and it
            // must stay good for its next seek.
            let token = match slot.as_ref() {
                Some(playing) if playing.source == source => playing.token,
                _ => NEXT_TOKEN.fetch_add(1, Ordering::Relaxed),
            };
            *slot = Some(Arc::new(ActiveStream {
                token,
                source,
                media,
                cache: tokio::sync::Mutex::new(VecDeque::with_capacity(CACHE_CHUNKS)),
            }));
            drop(slot);
            Ok::<String, String>(format!("http://127.0.0.1:{port}/video/{token}.mp4"))
        },
        move |result| match result {
            Ok(url) => {
                if !super::keyboard::send_ctl(&format!("play {url}")) {
                    crate::menus::toast(tr!("Could not open the player"));
                }
            }
            Err(err) => {
                eprintln!("xreal: stream error: {err}");
                crate::menus::toast(tr!("Could not open the player"));
            }
        },
    );
}
