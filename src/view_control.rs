use crate::project::git;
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
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(4);
const RESPONSE_POLL: Duration = Duration::from_millis(30);
const NO_GUI: &str = "当前工程没有正在运行的 PiNode 窗口";
const NO_RESPONSE: &str = "等待 PiNode 窗口确认画布命令超时";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Command {
    Inspect,
    Focus(i64),
    Fit,
    Expand(i64),
    Collapse(i64),
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub struct Card {
    pub id: i64,
    pub title: String,
    /// Screen-space bounds in logical points, relative to the canvas viewport.
    pub bounds: [f32; 4],
}

#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ViewState {
    pub page: String,
    pub scanning: bool,
    pub status: String,
    pub cards: Vec<Card>,
    pub links: Vec<(i64, i64)>,
    pub selected_source: Option<crate::bootstrap::Module>,
    pub selected_id: Option<i64>,
    pub issue_board: Option<Vec<crate::cycle::IssueGroup>>,
    pub focused_issue: Option<i64>,
    pub visible_ids: Vec<i64>,
    pub collapsed_ids: Vec<i64>,
    pub on_screen_ids: Vec<i64>,
    pub zoom: f32,
    pub pan: [f32; 2],
}

type Reply = std::result::Result<ViewState, String>;

fn bridge_dir(project: &Path) -> Result<PathBuf> {
    Ok(PathBuf::from(git(
        project,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?)
    .join("pinode-v1")
    .join("view-control"))
}

fn lock_file(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)
}

fn lock_is_held(path: &Path) -> io::Result<bool> {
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
            let read = file.take(1024).read_to_end(&mut bytes);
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
    let request = Builder::new()
        .prefix("request-")
        .tempdir_in(&session)
        .context(NO_GUI)?;
    let client = lock_file(&request.path().join("client.lock"))?;
    FileExt::try_lock_exclusive(&client)?;
    write_atomic(
        request.path(),
        "command.json",
        &serde_json::to_vec(&command)?,
    )?;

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
            let call =
                scope.spawn(|| request_in(temp.path(), Command::Focus(12), RESPONSE_TIMEOUT));
            let start = Instant::now();
            let pending = loop {
                if let Some(pending) = server.next() {
                    break pending;
                }
                assert!(start.elapsed() < RESPONSE_TIMEOUT);
                thread::sleep(RESPONSE_POLL);
            };
            assert_eq!(pending.command, Command::Focus(12));
            let state = ViewState {
                selected_id: Some(12),
                visible_ids: vec![1, 12],
                collapsed_ids: vec![],
                on_screen_ids: vec![12],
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
    fn active_headless_project_is_not_a_live_view() -> Result<()> {
        let repo = tempfile::tempdir()?;
        git(repo.path(), &["init"])?;
        crate::project::snapshot(repo.path())?;
        let _headless = crate::project::Project::open_cli(repo.path())?;
        let error = request(repo.path(), Command::Inspect).unwrap_err();
        assert_eq!(error.to_string(), NO_GUI);
        Ok(())
    }
}
