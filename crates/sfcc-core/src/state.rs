//! Where each tool keeps its state, and the files one tool writes for another to read.

use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

/// sfcc-upload's manifests, logs, daemons and watcher status. Moves `prost`'s over once.
pub fn uploader_dir() -> PathBuf {
    let root = state_root();
    let current = root.join("sfcc-upload");
    if !current.exists() {
        let old = root.join("prost");
        if old.is_dir() {
            let _ = std::fs::rename(&old, &current);
        }
    }
    current
}

pub fn log_diff_dir() -> PathBuf {
    config_root().join("log-diff")
}

pub fn debugger_dir() -> PathBuf {
    config_root().join("sfcc-dap")
}

fn state_root() -> PathBuf {
    if cfg!(windows)
        && let Ok(local) = std::env::var("LOCALAPPDATA")
    {
        return PathBuf::from(local);
    }
    match std::env::var("XDG_STATE_HOME") {
        Ok(state) if !state.is_empty() => PathBuf::from(state),
        _ => home().join(".local").join("state"),
    }
}

fn config_root() -> PathBuf {
    if cfg!(windows)
        && let Ok(appdata) = std::env::var("APPDATA")
    {
        return PathBuf::from(appdata);
    }
    match std::env::var("XDG_CONFIG_HOME") {
        Ok(config) if !config.is_empty() => PathBuf::from(config),
        _ => home().join(".config"),
    }
}

fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".to_string()))
}

/// How often a daemon beats.
pub const HEARTBEAT_EVERY: std::time::Duration = std::time::Duration::from_secs(20);
/// Past this with no beat, a daemon is gone rather than quiet.
pub const STALE_SECONDS: i64 = 90;

/// A tool's background process, by the files it is found and followed by.
#[derive(Debug, Clone, PartialEq)]
pub struct Daemon {
    pub pid: PathBuf,
    pub heartbeat: PathBuf,
    pub log: PathBuf,
}

impl Daemon {
    pub fn named(daemons: &Path, logs: &Path, identity: &str) -> Daemon {
        Daemon {
            pid: daemons.join(format!("{identity}.pid")),
            heartbeat: daemons.join(format!("{identity}.beat")),
            log: logs.join(format!("{identity}.log")),
        }
    }

    pub fn beat(&self) {
        if let Some(parent) = self.heartbeat.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(&self.heartbeat, now_seconds().to_string());
    }

    pub fn heartbeat_age(&self) -> Option<i64> {
        let stamp: i64 = std::fs::read_to_string(&self.heartbeat)
            .ok()?
            .trim()
            .parse()
            .ok()?;
        Some(now_seconds() - stamp)
    }

    pub fn is_beating(&self) -> bool {
        self.heartbeat_age().is_some_and(|age| age <= STALE_SECONDS)
    }

    pub fn tail(&self, lines: usize) -> Vec<String> {
        let text = std::fs::read_to_string(&self.log).unwrap_or_default();
        let all: Vec<&str> = text.lines().collect();
        all[all.len().saturating_sub(lines)..]
            .iter()
            .map(|line| line.to_string())
            .collect()
    }
}

/// The watcher's state, one file per sandbox and code version.
pub mod upload {
    use super::*;

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "lowercase")]
    pub enum State {
        Synced,
        Uploading,
        /// The changes could not reach the sandbox and are still queued.
        Failed,
        /// The upload went up but left files another writer changed since this checkout sent them.
        Held,
        Stopped,
    }

    /// A file left unsynced and shown for the user to resolve: either another writer changed it
    /// since this checkout last sent it (`reason` None - WebDAV names no author, so all we can show
    /// is when the sandbox copy was last written), or the sandbox refused the upload (`reason` set,
    /// e.g. a WAF HTTP 403).
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct Conflict {
        pub path: String,
        /// When the sandbox copy was last written (epoch seconds), from WebDAV; None if unknown.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub sandbox_at: Option<i64>,
        /// Why it was left, when it is not another writer's change (e.g. "sandbox refused it: HTTP 403").
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub reason: Option<String>,
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct Status {
        pub state: State,
        /// Absolute: how a workspace recognises its own watcher.
        pub cartridges: String,
        pub hostname: String,
        #[serde(default)]
        pub code_version: String,
        /// Files in the batch the state refers to.
        #[serde(default)]
        pub files: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub detail: Option<String>,
        /// Every file held unresolved, not just the last batch's: a later synced batch no longer
        /// hides a conflict left open.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        pub held: Vec<Conflict>,
        /// Why the sandbox did not answer the watcher's last probe.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub down: Option<String>,
        pub at: i64,
    }

    pub fn dir() -> PathBuf {
        uploader_dir().join("status")
    }

    pub fn path(identity: &str) -> PathBuf {
        dir().join(format!("{identity}.json"))
    }

    pub fn all() -> Vec<Status> {
        read_all(&dir())
    }

    /// With the identity each one's other files are named by.
    pub fn named() -> Vec<(String, Status)> {
        read_named(&dir())
    }

    pub fn daemons_dir() -> PathBuf {
        uploader_dir().join("daemons")
    }

    pub fn daemon(identity: &str) -> Daemon {
        Daemon::named(&daemons_dir(), &uploader_dir().join("logs"), identity)
    }

    pub fn manifest_path(identity: &str) -> PathBuf {
        uploader_dir()
            .join("manifests")
            .join(format!("{identity}.json"))
    }

    pub fn mark_path(identity: &str) -> PathBuf {
        uploader_dir()
            .join("marks")
            .join(format!("{identity}.json"))
    }

    pub fn lock_path(identity: &str) -> PathBuf {
        uploader_dir()
            .join("locks")
            .join(format!("{identity}.lock"))
    }

    pub fn owner_path(identity: &str) -> PathBuf {
        uploader_dir()
            .join("locks")
            .join(format!("{identity}.json"))
    }

    pub fn requests_dir(identity: &str) -> PathBuf {
        uploader_dir().join("requests").join(identity)
    }
}

/// What log-diff last found pending on a sandbox.
pub mod errors {
    use super::*;

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct Status {
        pub cartridges: String,
        pub hostname: String,
        pub pending: usize,
        /// Of `pending`, what the last pass turned up.
        #[serde(default)]
        pub new: usize,
        pub at: i64,
    }

    /// A check a day old says nothing about now; `watch` writes every few seconds.
    pub const STALE_SECONDS: i64 = 24 * 60 * 60;

    pub fn dir() -> PathBuf {
        log_diff_dir().join("status")
    }

    pub fn path(identity: &str) -> PathBuf {
        dir().join(format!("{identity}.json"))
    }

    pub fn all() -> Vec<Status> {
        read_all(&dir())
    }

    /// With the identity its daemon's files are named by.
    pub fn named() -> Vec<(String, Status)> {
        read_named(&dir())
    }

    pub fn daemons_dir() -> PathBuf {
        log_diff_dir().join("daemons")
    }

    /// `log-diff start`'s watcher.
    pub fn daemon(identity: &str) -> Daemon {
        Daemon::named(&daemons_dir(), &log_diff_dir().join("logs"), identity)
    }
}

/// What the Sandbox API last said about a checkout's sandbox, one file per sandbox label.
pub mod sandbox {
    use super::*;

    /// A settled state is asked for again after this long.
    pub const SETTLED_SECONDS: i64 = 60;
    /// One that will change on its own, sooner.
    pub const MOVING_SECONDS: i64 = 10;
    /// One that could not be read: asking every minute would not change why.
    pub const UNKNOWN_SECONDS: i64 = 5 * 60;

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct Status {
        /// `zzzz-001`: the hostname's first label.
        pub label: String,
        /// As ODS reports it: `started`, `stopped`, `starting`…, or `unknown`.
        pub state: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub eol: Option<String>,
        /// Why the state is unknown.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub detail: Option<String>,
        pub at: i64,
    }

    impl Status {
        pub fn is_known(&self) -> bool {
            self.detail.is_none() && self.state != "unknown"
        }

        /// Whether it is old enough to ask ODS again.
        pub fn is_due(&self) -> bool {
            let after = match (self.is_known(), crate::ods::is_transition(&self.state)) {
                (false, _) => UNKNOWN_SECONDS,
                (true, true) => MOVING_SECONDS,
                (true, false) => SETTLED_SECONDS,
            };
            now_seconds() - self.at >= after
        }
    }

    pub fn dir() -> PathBuf {
        uploader_dir().join("sandboxes")
    }

    pub fn path(label: &str) -> PathBuf {
        dir().join(format!("{label}.json"))
    }

    pub fn of(label: &str) -> Option<Status> {
        read(&path(label))
    }
}

/// A debug session isml-lsp can ask for values on localhost.
pub mod sessions {
    use super::*;

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct Session {
        pub cartridges: String,
        pub port: u16,
        pub token: String,
    }

    pub fn dir() -> PathBuf {
        debugger_dir().join("sessions")
    }

    pub fn path(pid: u32) -> PathBuf {
        dir().join(format!("{pid}.json"))
    }

    pub fn all() -> Vec<Session> {
        read_all(&dir())
    }
}

/// Never fails what it reports on: an unwritable status is no reason to stop.
pub fn write<T: Serialize>(path: &Path, value: &T) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let Ok(body) = serde_json::to_string(value) else {
        return;
    };
    // Rename over the target so a concurrent reader sees one whole file, never a half-written one.
    let temp = temp_path(path);
    if std::fs::write(&temp, body).is_ok() && std::fs::rename(&temp, path).is_err() {
        let _ = std::fs::remove_file(&temp);
    }
}

fn temp_path(path: &Path) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NONCE: AtomicU64 = AtomicU64::new(0);
    let nonce = NONCE.fetch_add(1, Ordering::Relaxed);
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".{}.{nonce}.tmp", std::process::id()));
    path.with_file_name(name)
}

pub fn read<T: DeserializeOwned>(path: &Path) -> Option<T> {
    if path.extension().is_none_or(|extension| extension != "json") {
        return None;
    }
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

fn read_all<T: DeserializeOwned>(dir: &Path) -> Vec<T> {
    read_named(dir)
        .into_iter()
        .map(|(_, value)| value)
        .collect()
}

fn read_named<T: DeserializeOwned>(dir: &Path) -> Vec<(String, T)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found: Vec<(String, T)> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let name = path.file_stem()?.to_str()?.to_string();
            Some((name, read(&path)?))
        })
        .collect();
    found.sort_by(|left, right| left.0.cmp(&right.0));
    found
}

/// Separators, and on Windows case, aside: `dw.json` and an editor rarely spell a path alike.
pub fn is_within(inner: &Path, outer: &Path) -> bool {
    let normal = |path: &Path| {
        let text = path.to_string_lossy().replace('\\', "/");
        let text = text.trim_end_matches('/').to_string();
        match cfg!(windows) {
            true => text.to_lowercase(),
            false => text,
        }
    };
    let (inner, outer) = (normal(inner), normal(outer));
    !outer.is_empty() && (inner == outer || inner.starts_with(&format!("{outer}/")))
}

pub fn now_seconds() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_status_round_trips_through_the_json_another_tool_reads() {
        let status = upload::Status {
            state: upload::State::Uploading,
            cartridges: "C:/repo/cartridges".into(),
            hostname: "sbx-001.dx.commercecloud.salesforce.com".into(),
            code_version: "version1".into(),
            files: 7,
            detail: None,
            held: Vec::new(),
            down: None,
            at: 1_700_000_000,
        };
        let body = serde_json::to_string(&status).unwrap();
        assert!(body.contains(r#""state":"uploading""#));
        assert!(!body.contains("detail"));
        assert!(!body.contains("held"));
        assert!(!body.contains("down"));
        assert_eq!(
            serde_json::from_str::<upload::Status>(&body).unwrap(),
            status
        );
    }

    #[test]
    fn reads_every_json_file_in_a_folder_and_skips_the_rest() {
        let dir = std::env::temp_dir().join(format!("sfcc-core-state-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let session = sessions::Session {
            cartridges: "/repo/cartridges".into(),
            port: 4000,
            token: "t".into(),
        };
        write(&dir.join("1.json"), &session);
        std::fs::write(dir.join("2.json"), "not json").unwrap();
        std::fs::write(dir.join("3.txt"), "{}").unwrap();
        assert_eq!(read_all::<sessions::Session>(&dir), vec![session]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_write_overwrites_cleanly_and_leaves_no_temp_behind() {
        let dir = std::env::temp_dir().join(format!("sfcc-core-write-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("status.json");
        write(&path, &"first");
        write(&path, &"second");
        assert_eq!(read::<String>(&path), Some("second".to_string()));
        let files: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().collect();
        assert_eq!(files.len(), 1, "a leftover temp file was not renamed away");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn each_temp_name_is_distinct_and_names_the_writing_process() {
        let path = Path::new("/tmp/status.json");
        let first = temp_path(path);
        let second = temp_path(path);
        assert_ne!(first, second);
        let pid = std::process::id().to_string();
        assert!(first.to_string_lossy().contains(&pid));
    }

    #[test]
    fn a_path_is_within_a_folder_however_it_is_spelled() {
        let file = Path::new(r"C:\Dev\shop\cartridges\app\cartridge\a.js");
        assert!(is_within(file, Path::new(r"C:\Dev\shop\cartridges\")));
        assert!(is_within(file, Path::new("C:/Dev/shop/cartridges")));
        assert!(!is_within(file, Path::new(r"C:\Dev\shop\cartridges-old")));
        assert!(!is_within(file, Path::new("")));
        if cfg!(windows) {
            assert!(is_within(file, Path::new("c:/dev/shop/cartridges")));
        }
    }
}
