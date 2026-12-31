//! On-demand download of Ketab's optional reading fonts.
//!
//! The curated families are not embedded in the executable. Each family is
//! fetched only when the user asks for it, from the immutable public commit in
//! [`fonts::FONT_SOURCE_BASE`], verified against the catalogue's pinned byte
//! lengths and SHA-256 digests, and installed atomically under
//! `<data_dir>/fonts/optional/<key>/`. Once installed it works offline.
//!
//! The verification/installation core is transport-agnostic so tests inject
//! fake transports and never touch the network. Production downloads use the
//! operating system's WinHTTP stack on Windows (Schannel TLS, system proxy, no
//! vendored TLS library or heavyweight dependency); other platforms receive a
//! clear unsupported message and can still use imported custom fonts.
//!
//! Workers are plain detached threads that report through a channel. They never
//! borrow UI state or hold locks; dropping [`FontDownloads`] (for example when
//! the app exits) leaves any worker to finish its current socket call and exit
//! harmlessly when its next channel send fails. A family already downloading
//! cannot be started again until its worker reports completion.

use crate::fonts::{self, OptionalFont, FACE_ROLES, OPTIONAL_FONTS};
use std::collections::HashMap;
use std::path::Path;
use std::sync::mpsc::{self, Receiver, Sender};

/// WinHTTP timeouts, in milliseconds. DNS resolution, connect, send and receive
/// are bounded so a dead connection can never hang a worker or the UI.
#[cfg(windows)]
const RESOLVE_TIMEOUT_MS: i32 = 5_000;
#[cfg(windows)]
const CONNECT_TIMEOUT_MS: i32 = 8_000;
#[cfg(windows)]
const SEND_TIMEOUT_MS: i32 = 8_000;
#[cfg(windows)]
const RECEIVE_TIMEOUT_MS: i32 = 15_000;

/// Whole-family download progress in bytes. `total` is the sum of the four
/// expected face sizes from the static catalogue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DownloadProgress {
    pub received: u64,
    pub total: u64,
}

impl DownloadProgress {
    /// Whole percentage, clamped to 0..=100.
    pub fn percent(self) -> u8 {
        if self.total == 0 {
            return 0;
        }
        (((self.received.min(self.total) as f64) * 100.0) / self.total as f64).round() as u8
    }
}

/// Event sent from a detached download worker to the UI thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DownloadEvent {
    /// Cumulative bytes received for a family so far.
    Progress {
        key: String,
        received: u64,
        total: u64,
    },
    /// The worker finished; `result` is `Ok(())` only after a verified atomic install.
    Finished {
        key: String,
        result: Result<(), String>,
    },
}

/// Outcome of asking [`FontDownloads`] to start a family download.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StartOutcome {
    Started,
    AlreadyDownloading,
    AlreadyInstalled,
    UnknownFont,
    Failed(String),
}

/// Minimal HTTPS GET transport used by the downloader. Production uses WinHTTP;
/// tests inject fixture-serving implementations. Implementations must reject
/// non-HTTPS URLs, non-2xx HTTP statuses and transport failures, and must never
/// deliver more than `expected_bytes` of body data. Delivering fewer bytes than
/// expected is reported to the caller as a length mismatch.
pub trait FontTransport {
    fn get(
        &mut self,
        url: &str,
        expected_bytes: usize,
        on_chunk: &mut dyn FnMut(&[u8]),
    ) -> Result<(), String>;
}

/// Windows system HTTPS transport (WinHTTP with Schannel). No TLS crate or
/// statically linked crypto library is pulled into the executable.
#[cfg(windows)]
pub struct PlatformTransport;

#[cfg(not(windows))]
pub struct PlatformTransport;

#[cfg(not(windows))]
impl FontTransport for PlatformTransport {
    fn get(
        &mut self,
        _url: &str,
        _expected_bytes: usize,
        _on_chunk: &mut dyn FnMut(&[u8]),
    ) -> Result<(), String> {
        Err("Automatic font download is not available on this system. Use \"+ Add font…\" to install a .ttf or .otf file manually instead.".to_string())
    }
}

#[cfg(windows)]
impl FontTransport for PlatformTransport {
    fn get(
        &mut self,
        url: &str,
        expected_bytes: usize,
        on_chunk: &mut dyn FnMut(&[u8]),
    ) -> Result<(), String> {
        winhttp::get(url, expected_bytes, on_chunk)
    }
}

/// Download one whole family with `transport`, reporting cumulative progress and
/// installing only after all four faces pass size, SHA-256 and font decoding
/// checks. Errors are complete user-facing sentences beginning with
/// `Could not download <Family>`; nothing is installed on error.
pub fn download_optional_font<T: FontTransport + ?Sized>(
    index: usize,
    data_dir: &Path,
    transport: &mut T,
    on_progress: &mut dyn FnMut(u64, u64),
) -> Result<(), String> {
    let Some(entry) = OPTIONAL_FONTS.get(index) else {
        return Err("Could not download the requested font: unknown font.".to_string());
    };
    download_family_inner(entry, data_dir, transport, on_progress)
        .map_err(|e| format!("Could not download {}: {e}", entry.label))
}

fn download_family_inner<T: FontTransport + ?Sized>(
    entry: &OptionalFont,
    data_dir: &Path,
    transport: &mut T,
    on_progress: &mut dyn FnMut(u64, u64),
) -> Result<(), String> {
    let total = entry.download_bytes as u64;
    on_progress(0, total);
    let mut completed = 0u64;
    let mut assets: Vec<Vec<u8>> = Vec::with_capacity(FACE_ROLES.len());
    for (role, face) in entry.faces.iter().enumerate() {
        let url = fonts::optional_face_url(entry, role);
        let mut bytes: Vec<u8> = Vec::new();
        let mut face_read = 0u64;
        {
            let mut on_chunk = |chunk: &[u8]| {
                // Remember at most one chunk beyond the expected size: enough
                // to report the oversized response without letting a broken or
                // hostile transport grow memory without bound.
                if bytes.len() <= face.bytes {
                    bytes.extend_from_slice(chunk);
                }
                face_read = face_read.saturating_add(chunk.len() as u64);
                let shown = completed
                    .saturating_add(face_read.min(face.bytes as u64 + 1))
                    .min(total);
                on_progress(shown, total);
            };
            transport
                .get(&url, face.bytes, &mut on_chunk)
                .map_err(|e| format!("the {} face failed: {e}", FACE_ROLES[role]))?;
        }
        if bytes.len() != face.bytes {
            return Err(format!(
                "the {} face did not match the expected size (got {}, expected {} bytes).",
                FACE_ROLES[role],
                bytes.len(),
                face.bytes
            ));
        }
        fonts::verify_optional_digest(entry, role, &bytes).map_err(|e| format!("{e}."))?;
        completed += bytes.len() as u64;
        on_progress(completed, total);
        assets.push(bytes);
    }
    fonts::store_optional_family(data_dir, entry.key, &assets)
        .map_err(|e| format!("the downloaded files could not be installed: {e}"))?;
    on_progress(total, total);
    Ok(())
}

/// UI-thread handle for optional-font download workers. Keeps the channel
/// receiver, the set of in-flight families and their latest progress.
pub struct FontDownloads {
    tx: Sender<DownloadEvent>,
    rx: Receiver<DownloadEvent>,
    active: HashMap<String, DownloadProgress>,
}

impl Default for FontDownloads {
    fn default() -> Self {
        Self::new()
    }
}

impl FontDownloads {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            tx,
            rx,
            active: HashMap::new(),
        }
    }

    /// Latest progress for an in-flight family, or `None` when it is not
    /// currently downloading (not installed, finished or failed).
    pub fn progress(&self, key: &str) -> Option<DownloadProgress> {
        self.active.get(key).copied()
    }

    /// True while any worker is still running.
    pub fn is_active(&self) -> bool {
        !self.active.is_empty()
    }

    /// Number of families currently downloading (the UI never allows more than
    /// one worker per family).
    #[cfg(test)]
    pub fn active_count(&self) -> usize {
        self.active.len()
    }

    /// Start downloading `key` with the production OS transport.
    pub fn start(&mut self, key: &str, data_dir: &Path) -> StartOutcome {
        self.start_with(key, data_dir, PlatformTransport)
    }

    /// Start a download with an injected transport. Tests use this with local
    /// fixture bytes; production passes [`PlatformTransport`]. Duplicate and
    /// already-installed starts are rejected before any thread is spawned.
    pub fn start_with<T: FontTransport + Send + 'static>(
        &mut self,
        key: &str,
        data_dir: &Path,
        transport: T,
    ) -> StartOutcome {
        let Some(index) = fonts::optional_index(key) else {
            return StartOutcome::UnknownFont;
        };
        let entry = &OPTIONAL_FONTS[index];
        if self.active.contains_key(entry.key) {
            return StartOutcome::AlreadyDownloading;
        }
        if fonts::is_installed(data_dir, entry.key) {
            return StartOutcome::AlreadyInstalled;
        }
        self.active.insert(
            entry.key.to_string(),
            DownloadProgress {
                received: 0,
                total: entry.download_bytes as u64,
            },
        );
        let tx = self.tx.clone();
        let worker_dir = data_dir.to_path_buf();
        let progress_key = entry.key.to_string();
        let finished_key = progress_key.clone();
        let thread_name = format!("ketab-font-{}", entry.key);
        let spawned = std::thread::Builder::new()
            .name(thread_name)
            .spawn(move || {
                let mut transport = transport;
                let mut last_received = u64::MAX;
                let tx_progress = tx.clone();
                let result = download_optional_font(
                    index,
                    &worker_dir,
                    &mut transport,
                    &mut |received, total| {
                        if received != last_received {
                            last_received = received;
                            let _ = tx_progress.send(DownloadEvent::Progress {
                                key: progress_key.clone(),
                                received,
                                total,
                            });
                        }
                    },
                );
                let _ = tx.send(DownloadEvent::Finished {
                    key: finished_key,
                    result,
                });
            });
        match spawned {
            Ok(handle) => {
                // Detached worker: never joined or blocked on at exit.
                drop(handle);
                StartOutcome::Started
            }
            Err(e) => {
                self.active.remove(entry.key);
                StartOutcome::Failed(format!("could not start the download worker: {e}"))
            }
        }
    }

    /// Drain worker events without blocking, updating the active progress map
    /// and returning the events for the app to handle (status, selection, reflow).
    pub fn poll(&mut self) -> Vec<DownloadEvent> {
        let mut events = Vec::new();
        while let Ok(event) = self.rx.try_recv() {
            match &event {
                DownloadEvent::Progress {
                    key,
                    received,
                    total,
                } => {
                    if let Some(progress) = self.active.get_mut(key) {
                        progress.received = *received;
                        progress.total = *total;
                    }
                }
                DownloadEvent::Finished { key, .. } => {
                    self.active.remove(key);
                }
            }
            events.push(event);
        }
        events
    }

    /// Test helper: present a family as downloading at a chosen point without
    /// spawning a worker, so UI tests can render deterministic progress states.
    #[cfg(test)]
    #[allow(dead_code)] // used by selector/UI tests in prefs_ui and text_settings
    pub fn debug_set_progress(&mut self, key: &str, received: u64, total: u64) {
        if let Some(entry) = fonts::optional(key) {
            self.active.insert(
                entry.key.to_string(),
                DownloadProgress {
                    received: received.min(total),
                    total,
                },
            );
        }
    }
}

#[cfg(windows)]
mod winhttp {
    use super::{CONNECT_TIMEOUT_MS, RECEIVE_TIMEOUT_MS, RESOLVE_TIMEOUT_MS, SEND_TIMEOUT_MS};
    use std::ffi::c_void;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::GetLastError;
    use windows::Win32::Networking::WinHttp::*;

    /// RAII wrapper for a WinHTTP HINTERNET handle.
    struct Handle(*mut c_void);

    impl Drop for Handle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    let _ = WinHttpCloseHandle(self.0);
                }
            }
        }
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn api_error(stage: &str, error: windows::core::Error) -> String {
        format!("{stage} (WinHTTP error 0x{:08X}).", error.code().0 as u32)
    }

    fn last_error(stage: &str) -> String {
        format!("{stage} (WinHTTP error {}).", unsafe { GetLastError().0 })
    }

    /// Accept only absolute `https://host/path` URLs without embedded
    /// credentials, control characters or an explicit port. The downloader
    /// always passes the pinned constant base URL; rejecting everything else
    /// here guarantees no downgrade to plain HTTP and no request splitting.
    fn parse_https(url: &str) -> Result<(&str, &str), String> {
        let rest = url
            .strip_prefix("https://")
            .ok_or_else(|| "only HTTPS font downloads are allowed.".to_string())?;
        if url.contains(['\r', '\n', '\0']) || rest.is_empty() {
            return Err("the font URL is malformed.".to_string());
        }
        let (host, path_with_slash) = rest
            .split_once('/')
            .ok_or_else(|| "the font URL is malformed.".to_string())?;
        if host.is_empty()
            || host.contains(['@', ':', '\\', '?', '#', ' '])
            || path_with_slash.is_empty()
            || path_with_slash.contains(['\\', ' ', '#'])
        {
            return Err("the font URL is malformed.".to_string());
        }
        let path_len = path_with_slash.len() + 1;
        let path = &rest[host.len()..];
        debug_assert_eq!(path.len(), path_len);
        Ok((host, path))
    }

    pub fn get(
        url: &str,
        expected_bytes: usize,
        on_chunk: &mut dyn FnMut(&[u8]),
    ) -> Result<(), String> {
        let (host, path) = parse_https(url)?;
        let agent = wide(concat!(
            "Ketab/",
            env!("CARGO_PKG_VERSION"),
            " (optional fonts)"
        ));
        unsafe {
            let mut session_ptr = WinHttpOpen(
                PCWSTR(agent.as_ptr()),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            );
            if session_ptr.is_null() {
                // Automatic proxy discovery needs Windows 8.1+; fall back to
                // the default proxy configuration on older systems.
                session_ptr = WinHttpOpen(
                    PCWSTR(agent.as_ptr()),
                    WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
                    PCWSTR::null(),
                    PCWSTR::null(),
                    0,
                );
            }
            if session_ptr.is_null() {
                return Err(last_error("could not start WinHTTP"));
            }
            let session = Handle(session_ptr);
            WinHttpSetTimeouts(
                session.0,
                RESOLVE_TIMEOUT_MS,
                CONNECT_TIMEOUT_MS,
                SEND_TIMEOUT_MS,
                RECEIVE_TIMEOUT_MS,
            )
            .map_err(|e| api_error("could not configure download timeouts", e))?;

            let host_w = wide(host);
            let connect_ptr = WinHttpConnect(session.0, PCWSTR(host_w.as_ptr()), 443u16, 0);
            if connect_ptr.is_null() {
                return Err(last_error("could not connect to the font server"));
            }
            let connect = Handle(connect_ptr);
            let verb = wide("GET");
            let object = wide(path);
            let request_ptr = WinHttpOpenRequest(
                connect.0,
                PCWSTR(verb.as_ptr()),
                PCWSTR(object.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                WINHTTP_FLAG_SECURE,
            );
            if request_ptr.is_null() {
                return Err(last_error("could not create the HTTPS request"));
            }
            let request = Handle(request_ptr);

            // Follow redirects only while they stay on HTTPS (never downgrade),
            // and never more than a handful. Best-effort: defaults are already
            // safe on supported Windows versions.
            let policy: u32 = WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP;
            let _ = WinHttpSetOption(
                Some(request.0 as *const c_void),
                WINHTTP_OPTION_REDIRECT_POLICY,
                Some(&policy.to_ne_bytes()),
            );
            let max_redirects: u32 = 5;
            let _ = WinHttpSetOption(
                Some(request.0 as *const c_void),
                WINHTTP_OPTION_MAX_HTTP_AUTOMATIC_REDIRECTS,
                Some(&max_redirects.to_ne_bytes()),
            );

            let headers = wide("Accept: application/octet-stream\r\nCache-Control: no-cache\r\n");
            WinHttpSendRequest(
                request.0,
                Some(&headers[..headers.len() - 1]),
                None,
                0,
                0,
                0,
            )
            .map_err(|e| api_error("could not send the font request", e))?;
            WinHttpReceiveResponse(request.0, std::ptr::null_mut()).map_err(|e| {
                api_error(
                    "the font server did not respond or the connection was interrupted",
                    e,
                )
            })?;

            let mut status: u32 = 0;
            let mut status_size = std::mem::size_of::<u32>() as u32;
            WinHttpQueryHeaders(
                request.0,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                PCWSTR::null(),
                Some(&mut status as *mut u32 as *mut c_void),
                &mut status_size,
                std::ptr::null_mut(),
            )
            .map_err(|e| api_error("could not read the font server's response", e))?;
            if status != 200 {
                return Err(format!("the font server returned HTTP {status}."));
            }

            // If the server declares a length, reject a mismatch before
            // reading any body bytes. Missing Content-Length is fine (for
            // example chunked responses); the streaming cap below still applies.
            let mut content_length: u32 = 0;
            let mut content_length_size = std::mem::size_of::<u32>() as u32;
            let has_length = WinHttpQueryHeaders(
                request.0,
                WINHTTP_QUERY_CONTENT_LENGTH | WINHTTP_QUERY_FLAG_NUMBER,
                PCWSTR::null(),
                Some(&mut content_length as *mut u32 as *mut c_void),
                &mut content_length_size,
                std::ptr::null_mut(),
            )
            .is_ok();
            if has_length && content_length as usize != expected_bytes {
                return Err(format!(
                    "the font server announced {content_length} bytes; expected {expected_bytes}."
                ));
            }

            let mut buffer = vec![0u8; 64 * 1024];
            let mut total = 0usize;
            loop {
                let mut available: u32 = 0;
                WinHttpQueryDataAvailable(request.0, &mut available)
                    .map_err(|e| api_error("the download was interrupted", e))?;
                if available == 0 {
                    break;
                }
                let to_read = available.min(buffer.len() as u32);
                let mut read: u32 = 0;
                WinHttpReadData(
                    request.0,
                    buffer.as_mut_ptr() as *mut c_void,
                    to_read,
                    &mut read,
                )
                .map_err(|e| api_error("could not read the downloaded font", e))?;
                if read == 0 {
                    break;
                }
                total = total.saturating_add(read as usize);
                if total > expected_bytes {
                    return Err(format!(
                        "the font server sent more than the expected {expected_bytes} bytes."
                    ));
                }
                on_chunk(&buffer[..read as usize]);
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::FontSettings;
    use ab_glyph::Font;
    use std::path::PathBuf;
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::{Duration, Instant};

    static NEXT_TEMP: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let n = NEXT_TEMP.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "ketab-font-download-{tag}-{}-{n}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn repo_assets(key: &str) -> Vec<Vec<u8>> {
        FACE_ROLES
            .iter()
            .map(|role| {
                let path = Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join(format!("assets/fonts/{key}/{role}.deflate"));
                std::fs::read(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
            })
            .collect()
    }

    type Script = Box<dyn FnMut(&str, usize, &mut dyn FnMut(&[u8])) -> Result<(), String> + Send>;

    struct FixtureTransport {
        script: Script,
        calls: Arc<Mutex<Vec<String>>>,
    }

    impl FixtureTransport {
        fn new(
            mut script: impl FnMut(&str, usize, &mut dyn FnMut(&[u8])) -> Result<(), String>
                + Send
                + 'static,
        ) -> Self {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let recorded = calls.clone();
            Self {
                script: Box::new(move |url, expected, on_chunk| {
                    recorded.lock().unwrap().push(url.to_string());
                    script(url, expected, on_chunk)
                }),
                calls,
            }
        }

        /// Serve the repository's asset files in small chunks, like a real socket.
        fn serving(key: &'static str, chunk_size: usize) -> Self {
            let assets = repo_assets(key);
            Self::new(move |url, expected, on_chunk| {
                let role = FACE_ROLES
                    .iter()
                    .position(|role| url.ends_with(&format!("/{key}/{role}.deflate")))
                    .ok_or_else(|| "unexpected URL in fixture transport".to_string())?;
                let data = &assets[role];
                if data.len() != expected {
                    return Err(
                        "fixture transport received an unexpected expected-length".to_string()
                    );
                }
                for chunk in data.chunks(chunk_size.max(1)) {
                    on_chunk(chunk);
                }
                Ok(())
            })
        }

        fn calls(&self) -> Arc<Mutex<Vec<String>>> {
            self.calls.clone()
        }
    }

    impl FontTransport for FixtureTransport {
        fn get(
            &mut self,
            url: &str,
            expected_bytes: usize,
            on_chunk: &mut dyn FnMut(&[u8]),
        ) -> Result<(), String> {
            (self.script)(url, expected_bytes, on_chunk)
        }
    }

    fn assert_no_staging(data_dir: &Path) {
        let root = data_dir.join("fonts").join("optional");
        if let Ok(entries) = std::fs::read_dir(&root) {
            let leftovers: Vec<String> = entries
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .filter(|name| name.starts_with(".staging-"))
                .collect();
            assert!(
                leftovers.is_empty(),
                "staging folders must be cleaned up: {leftovers:?}"
            );
        }
    }

    #[test]
    fn download_success_reports_progress_and_installs_verified_files() {
        let dir = TempDir::new("success");
        let data = dir.path().join("data");
        let entry = fonts::optional("lora").unwrap();
        let index = fonts::optional_index("lora").unwrap();
        let mut transport = FixtureTransport::serving("lora", 4096);
        let calls = transport.calls();
        let mut progress = Vec::new();
        download_optional_font(index, &data, &mut transport, &mut |received, total| {
            progress.push((received, total))
        })
        .expect("fixture download succeeds");
        let total = entry.download_bytes as u64;
        assert_eq!(progress.first(), Some(&(0, total)));
        assert_eq!(progress.last(), Some(&(total, total)));
        assert!(
            progress.windows(2).all(|pair| pair[0].0 <= pair[1].0),
            "progress must be monotonic: {progress:?}"
        );
        assert!(
            progress
                .iter()
                .filter(|(received, _)| *received > 0 && *received < total)
                .count()
                >= 4,
            "progress should update during faces"
        );
        assert!(progress.iter().all(|(_, announced)| *announced == total));
        let urls = calls.lock().unwrap().clone();
        assert_eq!(
            urls,
            vec![
                "https://raw.githubusercontent.com/SmileM8/ketab/dfd7dd4d2551efd9bc9ecb652f75bce7b787c144/assets/fonts/lora/regular.deflate".to_string(),
                "https://raw.githubusercontent.com/SmileM8/ketab/dfd7dd4d2551efd9bc9ecb652f75bce7b787c144/assets/fonts/lora/bold.deflate".to_string(),
                "https://raw.githubusercontent.com/SmileM8/ketab/dfd7dd4d2551efd9bc9ecb652f75bce7b787c144/assets/fonts/lora/italic.deflate".to_string(),
                "https://raw.githubusercontent.com/SmileM8/ketab/dfd7dd4d2551efd9bc9ecb652f75bce7b787c144/assets/fonts/lora/bold-italic.deflate".to_string(),
            ]
        );
        assert!(fonts::is_installed(&data, "lora"));
        for (role, expected) in repo_assets("lora").iter().enumerate() {
            let path = fonts::optional_face_path(&data, "lora", role).unwrap();
            assert_eq!(std::fs::read(&path).unwrap(), *expected);
        }
        assert_no_staging(&data);
        let mut settings = FontSettings::default();
        settings.family = "lora".into();
        let resolved = fonts::resolve(&settings, &data);
        assert_eq!(resolved.family_label, "Lora");
        assert!(resolved.body.units_per_em().is_some());
        drop(transport);
    }

    #[test]
    fn download_rejects_wrong_digest_truncation_and_oversized_responses() {
        let entry = fonts::optional("atkinson").unwrap();
        let index = fonts::optional_index("atkinson").unwrap();
        let assets = repo_assets("atkinson");
        let data_dir = TempDir::new("reject");
        let data = data_dir.path().join("data");

        // Same length, one flipped byte: SHA-256 rejects it and nothing is cached.
        let mut tampered = assets.clone();
        let last = tampered[1].len() - 1;
        tampered[1][last] ^= 0xFF;
        let tampered_clone = tampered.clone();
        let mut transport = FixtureTransport::new(move |url, _expected, on_chunk| {
            let role = FACE_ROLES
                .iter()
                .position(|role| url.ends_with(&format!("/atkinson/{role}.deflate")))
                .unwrap();
            for chunk in tampered_clone[role].chunks(8192) {
                on_chunk(chunk);
            }
            Ok(())
        });
        let mut progress = Vec::new();
        let err = download_optional_font(index, &data, &mut transport, &mut |r, t| {
            progress.push((r, t))
        })
        .unwrap_err();
        assert!(
            err.contains("Atkinson Hyperlegible") && err.contains("integrity check"),
            "unexpected error: {err}"
        );
        let last = *progress.last().expect("progress was reported");
        assert_eq!(last.1, entry.download_bytes as u64);
        assert!(
            last.0 < last.1,
            "a rejected face must not be reported as completed: {last:?}"
        );
        assert!(!fonts::is_installed(&data, "atkinson"));
        assert!(
            !data.join("fonts").exists(),
            "failed integrity validation must not create install folders"
        );
        assert_no_staging(&data);

        // Truncated body: exact-length check rejects it.
        let mut transport = FixtureTransport::new(move |url, _expected, on_chunk| {
            let role = FACE_ROLES
                .iter()
                .position(|role| url.ends_with(&format!("/atkinson/{role}.deflate")))
                .unwrap();
            let bytes = &assets[role];
            let cut = if role == 2 {
                bytes.len() - 17
            } else {
                bytes.len()
            };
            for chunk in bytes[..cut].chunks(8192) {
                on_chunk(chunk);
            }
            Ok(())
        });
        let err = download_optional_font(index, &data, &mut transport, &mut |_, _| {}).unwrap_err();
        assert!(
            err.contains("expected size") && err.contains("italic"),
            "unexpected error: {err}"
        );
        assert!(!fonts::is_installed(&data, "atkinson"));
        assert_no_staging(&data);

        // Oversized body: the transport itself respects the expected cap and
        // extra bytes delivered by a faulty transport are also rejected.
        let assets = repo_assets("atkinson");
        let mut transport = FixtureTransport::new(move |url, expected, on_chunk| {
            let role = FACE_ROLES
                .iter()
                .position(|role| url.ends_with(&format!("/atkinson/{role}.deflate")))
                .unwrap();
            let bytes = &assets[role];
            let extra = if role == 0 {
                &[0xAAu8; 64][..]
            } else {
                &[][..]
            };
            if bytes.len() + extra.len() > expected {
                for chunk in bytes.chunks(4096) {
                    on_chunk(chunk);
                }
                on_chunk(extra);
            }
            Ok(())
        });
        let err = download_optional_font(index, &data, &mut transport, &mut |_, _| {}).unwrap_err();
        assert!(
            err.contains("expected size")
                && err.contains(&format!("expected {} bytes", entry.faces[0].bytes)),
            "unexpected error: {err}"
        );
        assert!(!fonts::is_installed(&data, "atkinson"));
        assert_no_staging(&data);
    }

    #[test]
    fn download_transport_errors_and_unknown_fonts_leave_nothing_installed() {
        let dir = TempDir::new("transport-error");
        let data = dir.path().join("data");
        let assets = repo_assets("opensans");
        let index = fonts::optional_index("opensans").unwrap();

        // First face arrives, second fails like an HTTP 404 or dropped socket.
        let mut transport = FixtureTransport::new(move |url, _expected, on_chunk| {
            let role = FACE_ROLES
                .iter()
                .position(|role| url.ends_with(&format!("/opensans/{role}.deflate")))
                .unwrap();
            if role == 1 {
                return Err("the font server returned HTTP 404.".to_string());
            }
            for chunk in assets[role].chunks(4096) {
                on_chunk(chunk);
            }
            Ok(())
        });
        let err = download_optional_font(index, &data, &mut transport, &mut |_, _| {}).unwrap_err();
        assert!(
            err.contains("Open Sans") && err.contains("bold face") && err.contains("HTTP 404"),
            "unexpected error: {err}"
        );
        assert!(!fonts::is_installed(&data, "opensans"));
        assert!(!data.join("fonts").exists());
        assert_no_staging(&data);

        let err =
            download_optional_font(OPTIONAL_FONTS.len(), &data, &mut transport, &mut |_, _| {})
                .unwrap_err();
        assert!(err.contains("unknown font"), "unexpected error: {err}");
    }

    #[test]
    fn concurrent_starts_are_rejected_and_worker_events_are_polled() {
        let dir = TempDir::new("manager");
        let data = dir.path().join("data");
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let worker_gate = gate.clone();
        let assets = Arc::new(repo_assets("atkinson"));
        let worker_assets = assets.clone();
        let transport = FixtureTransport::new(move |url, _expected, on_chunk| {
            let (lock, ready) = &*worker_gate;
            let mut open = lock.lock().unwrap();
            while !*open {
                open = ready.wait(open).unwrap();
            }
            drop(open);
            let role = FACE_ROLES
                .iter()
                .position(|role| url.ends_with(&format!("/atkinson/{role}.deflate")))
                .unwrap();
            for chunk in worker_assets[role].chunks(4096) {
                on_chunk(chunk);
            }
            Ok(())
        });
        let calls = transport.calls();
        let mut downloads = FontDownloads::new();
        assert_eq!(
            downloads.start_with(
                "not-a-family",
                &data,
                FixtureTransport::serving("atkinson", 4096)
            ),
            StartOutcome::UnknownFont
        );
        assert_eq!(
            downloads.start_with("atkinson", &data, transport),
            StartOutcome::Started
        );
        assert_eq!(downloads.active_count(), 1);
        assert_eq!(
            downloads.progress("atkinson"),
            Some(DownloadProgress {
                received: 0,
                total: fonts::optional("atkinson").unwrap().download_bytes as u64
            })
        );
        // A second request while the first worker is still running must not
        // spawn another worker or make any extra request.
        assert_eq!(
            downloads.start_with(
                "atkinson",
                &data,
                FixtureTransport::serving("atkinson", 4096)
            ),
            StartOutcome::AlreadyDownloading
        );
        assert_eq!(downloads.active_count(), 1);
        assert!(
            calls.lock().unwrap().len() <= 1,
            "only the gated first request may have been recorded"
        );

        let (lock, ready) = &*gate;
        *lock.lock().unwrap() = true;
        ready.notify_all();
        let mut finished = None;
        let mut seen_progress = false;
        let deadline = Instant::now() + Duration::from_secs(15);
        while finished.is_none() && Instant::now() < deadline {
            for event in downloads.poll() {
                match event {
                    DownloadEvent::Progress {
                        key,
                        received,
                        total,
                    } => {
                        assert_eq!(key, "atkinson");
                        assert_eq!(
                            total,
                            fonts::optional("atkinson").unwrap().download_bytes as u64
                        );
                        assert!(received <= total);
                        seen_progress = true;
                    }
                    DownloadEvent::Finished { key, result } => {
                        assert_eq!(key, "atkinson");
                        finished = Some(result);
                    }
                }
            }
            if finished.is_none() {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        finished
            .expect("worker must finish before the timeout")
            .expect("fixture download succeeds");
        assert!(seen_progress);
        assert!(!downloads.is_active());
        assert_eq!(downloads.active_count(), 0);
        assert_eq!(downloads.progress("atkinson"), None);
        assert_eq!(
            calls.lock().unwrap().len(),
            4,
            "exactly one worker downloaded the four faces once"
        );
        assert!(fonts::is_installed(&data, "atkinson"));
        assert_eq!(
            downloads.start_with(
                "atkinson",
                &data,
                FixtureTransport::serving("atkinson", 4096)
            ),
            StartOutcome::AlreadyInstalled
        );
        assert!(downloads.poll().is_empty());
        assert_no_staging(&data);
    }

    #[test]
    fn progress_percentage_is_clamped_and_exact() {
        assert_eq!(
            DownloadProgress {
                received: 0,
                total: 0
            }
            .percent(),
            0
        );
        assert_eq!(
            DownloadProgress {
                received: 0,
                total: 200
            }
            .percent(),
            0
        );
        assert_eq!(
            DownloadProgress {
                received: 1,
                total: 3
            }
            .percent(),
            33
        );
        assert_eq!(
            DownloadProgress {
                received: 100,
                total: 200
            }
            .percent(),
            50
        );
        assert_eq!(
            DownloadProgress {
                received: 250,
                total: 200
            }
            .percent(),
            100
        );
        assert_eq!(
            DownloadProgress {
                received: 123_456,
                total: 123_456
            }
            .percent(),
            100
        );
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "real network: downloads all seven families from the pinned public commit through WinHTTP"]
    fn real_network_downloads_pinned_fonts_into_temp_dir_and_resolves() {
        use crate::fonts::ResolvedFonts;
        fn signature(face: &ab_glyph::FontArc, text: &str) -> Vec<u32> {
            use ab_glyph::OutlineCurve;
            let mut out = Vec::new();
            for ch in text.chars() {
                let glyph = face.glyph_id(ch);
                out.push(u32::from(glyph.0));
                out.push(face.h_advance_unscaled(glyph).to_bits());
                if let Some(outline) = face.outline(glyph) {
                    for curve in outline.curves {
                        let mut push = |p: ab_glyph::Point| {
                            out.push(p.x.to_bits());
                            out.push(p.y.to_bits());
                        };
                        match curve {
                            OutlineCurve::Line(a, b) => {
                                push(a);
                                push(b);
                            }
                            OutlineCurve::Quad(a, b, c) => {
                                push(a);
                                push(b);
                                push(c);
                            }
                            OutlineCurve::Cubic(a, b, c, d) => {
                                push(a);
                                push(b);
                                push(c);
                                push(d);
                            }
                        }
                    }
                }
            }
            out
        }
        fn check_usable(r: &ResolvedFonts, key: &str) {
            assert_eq!(r.family_label, fonts::optional(key).unwrap().label);
            assert!(
                r.body.outline(r.body.glyph_id('A')).is_some(),
                "{key} body has a renderable glyph outline"
            );
            let sigs = [&r.body, &r.bold, &r.italic, &r.bold_italic]
                .map(|face| signature(face, "Hamburgefonstiv — “Bold Italic”"));
            for a in 0..sigs.len() {
                for b in a + 1..sigs.len() {
                    assert_ne!(
                        sigs[a], sigs[b],
                        "{key}: roles {a} and {b} must resolve to distinct real faces"
                    );
                }
            }
        }

        let dir = TempDir::new("real-network");
        let data = dir.path().join("data");
        let mut downloads = FontDownloads::new();
        for (index, entry) in OPTIONAL_FONTS.iter().enumerate() {
            let outcome = downloads.start(entry.key, &data);
            assert_eq!(outcome, StartOutcome::Started, "{} should start", entry.key);
            let mut finished = None;
            let mut last_printed = 255u8;
            let deadline = Instant::now() + Duration::from_secs(90);
            while finished.is_none() && Instant::now() < deadline {
                for event in downloads.poll() {
                    match event {
                        DownloadEvent::Progress {
                            key,
                            received,
                            total,
                        } if key == entry.key => {
                            let pct = DownloadProgress { received, total }.percent();
                            if pct == 100 || pct >= last_printed.saturating_add(25) {
                                println!(
                                    "{:<16} {:>3}%  {:>9} / {:>9} bytes",
                                    entry.key, pct, received, total
                                );
                                last_printed = pct;
                            }
                        }
                        DownloadEvent::Finished { key, result } if key == entry.key => {
                            finished = Some(result)
                        }
                        _ => {}
                    }
                }
                if finished.is_none() {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            let result = finished.unwrap_or_else(|| panic!("{} download timed out", entry.key));
            result.unwrap_or_else(|e| panic!("{}", e));
            assert!(
                fonts::is_installed(&data, entry.key),
                "{} must be installed after its worker finishes",
                entry.key
            );
            assert_eq!(fonts::optional_index(entry.key), Some(index));
            let mut settings = FontSettings::default();
            settings.family = entry.key.to_string();
            let started = Instant::now();
            let resolved = fonts::resolve(&settings, &data);
            let resolve_ms = started.elapsed().as_secs_f64() * 1000.0;
            check_usable(&resolved, entry.key);
            println!(
                "{:<16} installed {} bytes, resolved {} faces locally in {resolve_ms:.2} ms (verify + decode)",
                entry.key, entry.download_bytes, FACE_ROLES.len()
            );
        }
        assert!(!downloads.is_active());
        // Every family works locally after the downloads; no further network is needed.
        let warm_started = Instant::now();
        for entry in &OPTIONAL_FONTS {
            let mut settings = FontSettings::default();
            settings.family = entry.key.to_string();
            check_usable(&fonts::resolve(&settings, &data), entry.key);
        }
        println!(
            "warm re-resolve of all {} families from the local cache: {:.3} ms",
            OPTIONAL_FONTS.len(),
            warm_started.elapsed().as_secs_f64() * 1000.0
        );
        println!(
            "real-network smoke test: all {} families downloaded, verified and resolved",
            OPTIONAL_FONTS.len()
        );
    }
}
