use crate::export::ExportOptions;
use crate::path::Path as CamPath;
use crate::sendcmd::{InputLayout, Stereo};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Project {
    pub version: u32,
    pub video: PathBuf,
    pub layout: InputLayout,
    pub stereo: Stereo,
    /// Stored only; right-eye rendering arrives in stage 2.
    pub right_eye: bool,
    pub path: CamPath,
    pub export: ExportOptions,
}

/// `<video dir>/<video file name>.vr2n.json`
pub fn default_project_path(video: &Path) -> PathBuf {
    let mut n = video.file_name().unwrap_or_default().to_os_string();
    n.push(".vr2n.json");
    video.with_file_name(n)
}

impl Project {
    /// Writes a fresh, synced `.<name>.<pid>-<nanos>.tmp` next to `file`, then renames it over `file`,
    /// so neither a crash nor a second instance saving at the same time corrupts the project.
    pub fn save(&self, file: &Path) -> anyhow::Result<()> {
        let json = serde_json::to_vec_pretty(self)?;
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let mut name = std::ffi::OsString::from(".");
        name.push(file.file_name().unwrap_or_default());
        name.push(format!(".{}-{nanos}.tmp", std::process::id()));
        let t = file.with_file_name(name);
        let r = (|| -> std::io::Result<()> {
            let mut f = std::fs::File::create_new(&t)?;
            f.write_all(&json)?;
            f.sync_all()?;
            drop(f); // closed before the rename (Windows can't rename an open file)
            std::fs::rename(&t, file)
        })();
        if r.is_err() { let _ = std::fs::remove_file(&t); }
        Ok(r?)
    }
    pub fn load(file: &Path) -> anyhow::Result<Project> {
        let p: Project = serde_json::from_slice(&std::fs::read(file)?)?;
        anyhow::ensure!(p.version <= 1, "project version {} is newer than supported (1)", p.version);
        Ok(p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::camera::Camera;
    use crate::path::{Ease, Keyframe};

    fn sample() -> Project {
        let mut path = CamPath::default();
        path.insert(Keyframe { t: 1.0, cam: Camera { yaw: 12.0, ..Default::default() }, ease: Ease::Linear });
        Project { version: 1, video: r"C:\v\a.mp4".into(), layout: InputLayout::HalfEquirect180, stereo: Stereo::Mono, right_eye: false, path, export: ExportOptions::default() }
    }
    fn tmp(name: &str) -> PathBuf { std::env::temp_dir().join(format!("vr2n-proj-{}-{name}", std::process::id())) }

    #[test] fn round_trip() {
        let (f, p) = (tmp("a.vr2n.json"), sample());
        p.save(&f).unwrap();
        std::fs::write(f.with_extension("json.tmp"), "stale").ok(); // a leftover tmp must not matter
        let q = Project::load(&f).unwrap();
        let _ = std::fs::remove_file(&f);
        let _ = std::fs::remove_file(f.with_extension("json.tmp"));
        assert_eq!(serde_json::to_value(&p).unwrap(), serde_json::to_value(&q).unwrap());
    }
    /// A fresh directory with a space and a dot in its name.
    fn tmp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("vr2n proj.{tag}{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }
    #[test] fn save_ignores_a_busy_shared_tmp_name_and_leaves_nothing_behind() {
        let d = tmp_dir("s");
        let f = d.join("a.vr2n.json");
        std::fs::create_dir(d.join("a.vr2n.json.tmp")).unwrap(); // what another instance's save could be holding
        let r = sample().save(&f);
        let names: Vec<_> = std::fs::read_dir(&d).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        let loaded = Project::load(&f).map(|p| p.path.keys.len());
        let _ = std::fs::remove_dir_all(&d);
        r.unwrap();
        assert_eq!(loaded.unwrap(), 1);
        let mut names = names;
        names.sort();
        assert_eq!(names, ["a.vr2n.json", "a.vr2n.json.tmp"]);
    }
    #[test] fn failed_save_removes_its_tmp() {
        let d = tmp_dir("f");
        let f = d.join("b.vr2n.json");
        std::fs::create_dir(&f).unwrap(); // the rename onto a directory fails
        let r = sample().save(&f);
        let n = std::fs::read_dir(&d).unwrap().count();
        let _ = std::fs::remove_dir_all(&d);
        assert!(r.is_err());
        assert_eq!(n, 1);
    }
    #[test] fn rejects_newer_version() {
        let (f, mut p) = (tmp("b.vr2n.json"), sample());
        p.version = 2;
        std::fs::write(&f, serde_json::to_string(&p).unwrap()).unwrap();
        let r = Project::load(&f);
        let _ = std::fs::remove_file(&f);
        assert!(r.is_err());
    }
    #[test] fn default_path() {
        assert_eq!(default_project_path(Path::new(r"C:\v\a b.mp4")), PathBuf::from(r"C:\v\a b.mp4.vr2n.json"));
    }
}
