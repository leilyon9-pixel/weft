use pinode_runtime::{Rules, pinode_rules_v1};

pub fn rules(demo: bool, count: i64) -> Rules {
    #[cfg(windows)]
    if let Some(answer) = live::rules(demo, count) {
        return answer;
    }
    pinode_rules_v1(demo.into(), count)
}

#[cfg(windows)]
pub fn refresh() -> anyhow::Result<bool> {
    live::refresh()
}

#[cfg(windows)]
mod live {
    use super::Rules;
    use anyhow::{Context, Result, ensure};
    use libloading::Library;
    use std::{fs, path::Path, sync::Mutex, time::SystemTime};
    use tempfile::TempDir;

    type Evaluate = unsafe extern "C" fn(u32, i64) -> Rules;
    struct Loaded {
        evaluate: Evaluate,
        _library: Library,
        _directory: TempDir,
    }

    static ACTIVE: Mutex<Option<Loaded>> = Mutex::new(None);
    static SEEN: Mutex<Option<(SystemTime, u64)>> = Mutex::new(None);

    fn load(source: &Path) -> Result<Loaded> {
        let directory = tempfile::tempdir()?;
        let copy = directory.path().join("pinode_runtime.dll");
        fs::copy(source, &copy)?;
        // Load only the sibling runtime for this installation. The private copy
        // lets Cargo replace its output while this process is using the library.
        let library = unsafe { Library::new(&copy) }?;
        let evaluate: Evaluate = unsafe { *library.get(b"pinode_rules_v1\0")? };
        let probe = unsafe { evaluate(0, 0) };
        ensure!(probe.column_gap.is_finite() && probe.row_gap.is_finite()
            && probe.clearance.is_finite() && probe.row_gap > 0.0
            && probe.clearance >= 0.0 && probe.row_gap > probe.clearance,
            "invalid canvas spacing");
        Ok(Loaded { evaluate, _library: library, _directory: directory })
    }

    pub(super) fn refresh() -> Result<bool> {
        let source = std::env::current_exe()?.with_file_name("pinode_live.dll");
        let mut seen = SEEN.lock().unwrap();
        let metadata = match source.metadata() {
            Ok(metadata) => metadata,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e.into()),
        };
        let stamp = (metadata.modified()?, metadata.len());
        if *seen == Some(stamp) {
            return Ok(false);
        }
        let next = load(&source).context("无法加载 PiNode 运行时 DLL")?;
        *ACTIVE.lock().unwrap() = Some(next);
        *seen = Some(stamp);
        Ok(true)
    }

    pub(super) fn rules(demo: bool, count: i64) -> Option<Rules> {
        // Hold the lock until the call returns so the DLL cannot unload mid-call.
        ACTIVE.lock().unwrap().as_ref().map(|loaded| unsafe {
            (loaded.evaluate)(demo.into(), count)
        })
    }
}
