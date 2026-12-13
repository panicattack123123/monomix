//! Minimalist zero-dependency GitHub Releases update checker using native Win32 WinINet.
//! Checks `https://api.github.com/repos/<owner>/<repo>/releases/latest` silently in background.

use std::os::windows::process::CommandExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows_sys::Win32::Networking::WinInet::{
    InternetCloseHandle, InternetOpenUrlW, InternetOpenW, InternetReadFile,
    INTERNET_FLAG_NO_CACHE_WRITE, INTERNET_FLAG_RELOAD, INTERNET_FLAG_SECURE,
    INTERNET_OPEN_TYPE_PRECONFIG,
};

fn to_wide_local(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[derive(Debug, Clone, Default)]
pub struct UpdateInfo {
    pub latest_tag: String,
    pub release_url: String,
    pub is_newer: bool,
}

#[derive(Debug, Clone, Default)]
pub struct UpdateState {
    pub checking: bool,
    pub info: Option<UpdateInfo>,
    pub checked_once: bool,
    pub last_error: Option<String>,
}

pub struct UpdaterHandle {
    pub state: Arc<Mutex<UpdateState>>,
    repo: &'static str,
    current_version: &'static str,
    user_agent: String,
    trigger: Arc<AtomicBool>,
}

impl UpdaterHandle {
    pub fn spawn(
        repo: &'static str,
        current_version: &'static str,
        enabled_fn: impl Fn() -> bool + Send + 'static,
        stop_fn: impl Fn() -> bool + Send + 'static,
        on_update: impl Fn() + Send + 'static,
    ) -> Self {
        let state = Arc::new(Mutex::new(UpdateState::default()));
        let trigger = Arc::new(AtomicBool::new(false));
        let user_agent = format!("{}/{}", repo.split('/').last().unwrap_or("mono"), current_version);

        let st = state.clone();
        let trig = trigger.clone();
        let ua = user_agent.clone();

        std::thread::spawn(move || {
            // Brief startup delay so startup stays instant and zero-network if closed quickly
            let mut waited = 0u32;
            while waited < 60 && !stop_fn() {
                if trig.load(Ordering::Relaxed) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
                waited += 1;
            }

            let mut last_auto_check: Option<Instant> = None;

            while !stop_fn() {
                let manual = trig.swap(false, Ordering::Relaxed);
                let auto_due = enabled_fn()
                    && last_auto_check
                        .map(|t| t.elapsed() >= Duration::from_secs(6 * 3600))
                        .unwrap_or(true);

                if manual || auto_due {
                    if let Ok(mut g) = st.lock() {
                        g.checking = true;
                        g.last_error = None;
                    }
                    on_update();

                    match fetch_latest_release(repo, current_version, &ua) {
                        Ok(info) => {
                            if let Ok(mut g) = st.lock() {
                                g.checking = false;
                                g.checked_once = true;
                                g.info = Some(info);
                                g.last_error = None;
                            }
                        }
                        Err(err) => {
                            if let Ok(mut g) = st.lock() {
                                g.checking = false;
                                g.checked_once = true;
                                g.last_error = Some(err);
                            }
                        }
                    }
                    last_auto_check = Some(Instant::now());
                    on_update();
                }

                for _ in 0..20 {
                    if stop_fn() || trig.load(Ordering::Relaxed) {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(250));
                }
            }
        });

        Self {
            state,
            repo,
            current_version,
            user_agent,
            trigger,
        }
    }

    #[allow(dead_code)]
    pub fn disabled(repo: &'static str, current_version: &'static str) -> Self {
        Self {
            state: Arc::new(Mutex::new(UpdateState::default())),
            repo,
            current_version,
            user_agent: format!(
                "{}/{}",
                repo.split('/').last().unwrap_or("mono"),
                current_version
            ),
            trigger: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn check_now(&self) {
        self.trigger.store(true, Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> UpdateState {
        self.state.lock().map(|g| g.clone()).unwrap_or_default()
    }

    #[allow(dead_code)]
    pub fn repo(&self) -> &'static str {
        self.repo
    }

    #[allow(dead_code)]
    pub fn current_version(&self) -> &'static str {
        self.current_version
    }

    #[allow(dead_code)]
    pub fn user_agent(&self) -> &str {
        &self.user_agent
    }
}

pub fn open_url(url: &str) {
    let trimmed = url.trim();
    if !trimmed.starts_with("https://") {
        return;
    }
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let _ = std::process::Command::new("cmd")
        .args(["/C", "start", "", trimmed])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
}

fn fetch_latest_release(
    repo: &str,
    current_version: &str,
    user_agent: &str,
) -> Result<UpdateInfo, String> {
    let url = format!("https://api.github.com/repos/{}/releases/latest", repo);
    let body = wininet_get(&url, user_agent)?;
    let val: serde_json::Value =
        serde_json::from_str(&body).map_err(|e| format!("Invalid JSON: {}", e))?;

    let tag = val
        .get("tag_name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "No release tag found".to_string())?
        .trim()
        .to_string();

    let html_url = val
        .get("html_url")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .unwrap_or_else(|| format!("https://github.com/{}/releases/latest", repo));

    let is_newer = compare_semver(&tag, current_version) == std::cmp::Ordering::Greater;
    Ok(UpdateInfo {
        latest_tag: tag,
        release_url: html_url,
        is_newer,
    })
}

fn parse_semver(s: &str) -> (u32, u32, u32) {
    let clean = s.trim().trim_start_matches(['v', 'V']);
    let main = clean.split('-').next().unwrap_or(clean);
    let mut parts = main.split('.').map(|p| p.parse::<u32>().unwrap_or(0));
    let major = parts.next().unwrap_or(0);
    let minor = parts.next().unwrap_or(0);
    let patch = parts.next().unwrap_or(0);
    (major, minor, patch)
}

fn compare_semver(a: &str, b: &str) -> std::cmp::Ordering {
    parse_semver(a).cmp(&parse_semver(b))
}

fn wininet_get(url: &str, user_agent: &str) -> Result<String, String> {
    unsafe {
        let ua_w = to_wide_local(user_agent);
        let h_inet = InternetOpenW(
            ua_w.as_ptr(),
            INTERNET_OPEN_TYPE_PRECONFIG,
            std::ptr::null(),
            std::ptr::null(),
            0,
        );
        if h_inet.is_null() {
            return Err("InternetOpenW failed".to_string());
        }

        let headers = "Accept: application/vnd.github+json\r\n";
        let headers_w = to_wide_local(headers);
        let url_w = to_wide_local(url);
        let flags = INTERNET_FLAG_SECURE | INTERNET_FLAG_RELOAD | INTERNET_FLAG_NO_CACHE_WRITE;

        let h_url = InternetOpenUrlW(
            h_inet,
            url_w.as_ptr(),
            headers_w.as_ptr(),
            (headers_w.len().saturating_sub(1)) as u32,
            flags,
            0,
        );
        if h_url.is_null() {
            InternetCloseHandle(h_inet);
            return Err("Request failed".to_string());
        }

        let mut buf = Vec::with_capacity(8192);
        let mut chunk = [0u8; 4096];
        loop {
            let mut read: u32 = 0;
            let ok = InternetReadFile(
                h_url,
                chunk.as_mut_ptr() as *mut _,
                chunk.len() as u32,
                &mut read,
            );
            if ok == 0 || read == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..read as usize]);
            if buf.len() > 256 * 1024 {
                break;
            }
        }

        InternetCloseHandle(h_url);
        InternetCloseHandle(h_inet);

        String::from_utf8(buf).map_err(|_| "Non-UTF8 response".to_string())
    }
}
