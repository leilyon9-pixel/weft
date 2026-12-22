use anyhow::{Context, Result, bail, ensure};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};
use tempfile::{Builder, NamedTempFile, TempDir};

pub const POLL_INTERVAL: Duration = Duration::from_millis(150);
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(12);
/// Long enough for any text `type` is asked to enter.
const REQUEST_LIMIT: u64 = 1 << 20;
const RESPONSE_POLL: Duration = Duration::from_millis(30);
const NO_GUI: &str = "当前工程没有正在运行的 Weft 窗口";
const NO_RESPONSE: &str = "等待 Weft 窗口确认画布命令超时";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Command {
    Inspect,
    Focus(String),
    Fit,
    /// Lists what the window shows.
    Snapshot,
    /// A target is an element number from `snapshot`, its text, or `x,y`.
    Click {
        target: String,
        right: bool,
        double: bool,
    },
    Type(String),
    Key(String),
    /// Positive moves towards the end of the content.
    Scroll {
        target: String,
        by: [f32; 2],
    },
    /// `to` may also be `+dx,dy`, relative to `from`.
    Drag {
        from: String,
        to: String,
    },
    Screenshot(PathBuf),
}

/// One thing the window shows, placed in window points.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Element {
    pub id: usize,
    pub kind: String,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub disabled: bool,
    /// Left, top, width and height.
    pub rect: [i32; 4],
}

#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ViewState {
    pub page: String,
    pub workflow: Option<PathBuf>,
    pub run_id: Option<i64>,
    pub node_id: Option<String>,
    pub tab: Option<String>,
    /// The workflow panel: closed, docked beside the conversation or max.
    pub panel: Option<String>,
    /// The stored conversation on show.
    pub conversation: Option<i64>,
    pub nodes: Vec<String>,
    pub event_count: usize,
    pub status: String,
    pub zoom: f32,
    pub pan: [f32; 2],
    /// Filled in for `snapshot`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub elements: Vec<Element>,
}

type Reply = std::result::Result<ViewState, String>;

fn bridge_dir(project: &Path) -> Result<PathBuf> {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let root = crate::sys::git_root(project)?;
    let mut key = DefaultHasher::new();
    root.to_string_lossy().hash(&mut key);
    Ok(crate::sys::data_dir()?
        .join("view-control")
        .join(format!("{:016x}", key.finish())))
}

fn lock_file(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)
}

pub(crate) fn lock_is_held(path: &Path) -> io::Result<bool> {
    match FileExt::try_lock_shared(&File::open(path)?) {
        Ok(()) => Ok(false),
        Err(err) if err.raw_os_error() == fs2::lock_contended_error().raw_os_error() => Ok(true),
        Err(err) => Err(err),
    }
}

fn write_atomic(dir: &Path, name: &str, data: &[u8]) -> Result<()> {
    let mut file = NamedTempFile::new_in(dir)?;
    file.write_all(data)?;
    file.persist(dir.join(name))?;
    Ok(())
}

fn session_path(dir: &Path) -> io::Result<PathBuf> {
    let name = fs::read_to_string(dir.join("endpoint"))?;
    let valid = name.strip_prefix("session-").is_some_and(|suffix| {
        !suffix.is_empty() && suffix.bytes().all(|byte| byte.is_ascii_alphanumeric())
    });
    if !valid {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "无效的画布命令端点",
        ));
    }
    Ok(dir.join(name))
}

pub struct Server {
    dir: PathBuf,
    session: TempDir,
    _lease: File,
}

impl Server {
    pub fn start(project: &Path) -> Result<Self> {
        Self::start_in(bridge_dir(project)?)
    }

    fn start_in(dir: PathBuf) -> Result<Self> {
        fs::create_dir_all(&dir)?;
        let lease = lock_file(&dir.join("window.lock"))?;
        FileExt::try_lock_exclusive(&lease).context("此工程的画布命令端点已在运行")?;
        if let Ok(previous) = session_path(&dir) {
            let _ = fs::remove_dir_all(previous);
        }
        let session = Builder::new()
            .prefix("session-")
            .rand_bytes(16)
            .tempdir_in(&dir)?;
        let name = session
            .path()
            .file_name()
            .and_then(|name| name.to_str())
            .context("无法创建画布命令端点")?;
        write_atomic(&dir, "endpoint", name.as_bytes())?;
        Ok(Self {
            dir,
            session,
            _lease: lease,
        })
    }

    pub fn next(&self) -> Option<Pending> {
        for entry in fs::read_dir(self.session.path()).ok()?.flatten() {
            let dir = entry.path();
            if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            let command_path = dir.join("command.json");
            let Ok(file) = File::open(&command_path) else {
                continue;
            };
            let mut bytes = Vec::new();
            let read = file.take(REQUEST_LIMIT).read_to_end(&mut bytes);
            if fs::remove_file(command_path).is_err() {
                continue;
            }
            if !lock_is_held(&dir.join("client.lock")).unwrap_or(false) {
                let _ = fs::remove_dir_all(dir);
                continue;
            }
            if let Ok(command) =
                read.and_then(|_| serde_json::from_slice(&bytes).map_err(io::Error::from))
            {
                return Some(Pending { command, dir });
            }
            let reply: Reply = Err("无效的画布命令".into());
            let _ = write_atomic(
                &dir,
                "reply.json",
                &serde_json::to_vec(&reply).expect("string reply"),
            );
        }
        None
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.dir.join("endpoint"));
    }
}

pub struct Pending {
    pub command: Command,
    dir: PathBuf,
}

impl Pending {
    pub fn reply(self, reply: Reply) {
        if let Ok(bytes) = serde_json::to_vec(&reply) {
            let _ = write_atomic(&self.dir, "reply.json", &bytes);
        }
    }
}

pub fn request(project: &Path, command: Command) -> Result<ViewState> {
    request_in(&bridge_dir(project)?, command, RESPONSE_TIMEOUT)
}

fn request_in(dir: &Path, command: Command, timeout: Duration) -> Result<ViewState> {
    let is_live = || lock_is_held(&dir.join("window.lock")).unwrap_or(false);
    ensure!(is_live(), "{NO_GUI}");
    let session = session_path(dir).context(NO_GUI)?;
    let body = serde_json::to_vec(&command)?;
    ensure!(body.len() as u64 <= REQUEST_LIMIT, "命令内容过长");
    let request = Builder::new()
        .prefix("request-")
        .tempdir_in(&session)
        .context(NO_GUI)?;
    let client = lock_file(&request.path().join("client.lock"))?;
    FileExt::try_lock_exclusive(&client)?;
    write_atomic(request.path(), "command.json", &body)?;

    let start = Instant::now();
    loop {
        match fs::read(request.path().join("reply.json")) {
            Ok(bytes) => {
                return serde_json::from_slice::<Reply>(&bytes)?.map_err(anyhow::Error::msg);
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err).context("无法读取画布命令结果"),
        }
        ensure!(
            is_live() && session_path(dir).is_ok_and(|active| active == session),
            "{NO_GUI}"
        );
        let elapsed = start.elapsed();
        if elapsed >= timeout {
            bail!("{NO_RESPONSE}");
        }
        thread::sleep(RESPONSE_POLL.min(timeout - elapsed));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn acknowledges_live_updates_and_rejects_stale_endpoint() {
        let temp = tempfile::tempdir().unwrap();
        let server = Server::start_in(temp.path().into()).unwrap();
        let endpoint = fs::read(temp.path().join("endpoint")).unwrap();
        assert!(Server::start_in(temp.path().into()).is_err());
        thread::scope(|scope| {
            let call = scope.spawn(|| {
                request_in(
                    temp.path(),
                    Command::Focus("check".into()),
                    RESPONSE_TIMEOUT,
                )
            });
            let start = Instant::now();
            let pending = loop {
                if let Some(pending) = server.next() {
                    break pending;
                }
                assert!(start.elapsed() < RESPONSE_TIMEOUT);
                thread::sleep(RESPONSE_POLL);
            };
            assert_eq!(pending.command, Command::Focus("check".into()));
            let state = ViewState {
                page: "graph".into(),
                zoom: 0.67,
                pan: [10., -40.],
                ..Default::default()
            };
            let expected = serde_json::to_value(&state).unwrap();
            pending.reply(Ok(state));
            let actual = serde_json::to_value(call.join().unwrap().unwrap()).unwrap();
            assert_eq!(actual, expected);
            assert!(server.next().is_none());
        });
        drop(server);
        fs::write(temp.path().join("endpoint"), endpoint).unwrap();
        let error = request_in(temp.path(), Command::Inspect, RESPONSE_TIMEOUT).unwrap_err();
        assert_eq!(error.to_string(), NO_GUI);
    }

    #[test]
    fn times_out_and_clears_an_unacknowledged_request() {
        let temp = tempfile::tempdir().unwrap();
        let server = Server::start_in(temp.path().into()).unwrap();
        let error = request_in(temp.path(), Command::Fit, Duration::from_millis(60)).unwrap_err();
        assert_eq!(error.to_string(), NO_RESPONSE);
        assert!(server.next().is_none());
    }

    #[test]
    fn repository_without_a_window_is_not_a_live_view() -> Result<()> {
        let repo = tempfile::tempdir()?;
        crate::sys::git(repo.path(), &["init"])?;
        let error = request(repo.path(), Command::Inspect).unwrap_err();
        assert_eq!(error.to_string(), NO_GUI);
        Ok(())
    }
}
