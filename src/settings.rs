use std::path::PathBuf;

const INSTALLED_TOOLS: &str = "ffmpeg/ffmpeg-9.1-essentials_build/bin";

/// `ffmpegbin=` / `ffprobebin=` from the VR2Normal ini, with `\\` → `\`.
pub fn parse_vr2normal_ini(text: &str) -> (Option<PathBuf>, Option<PathBuf>) {
    let get = |key: &str| text.lines().find_map(|l| l.trim().strip_prefix(key)?.strip_prefix('=').map(|v| PathBuf::from(v.trim().replace(r"\\", r"\"))));
    (get("ffmpegbin"), get("ffprobebin"))
}

/// (ffmpeg, ffprobe) from the ini.
type IniPaths = (Option<PathBuf>, Option<PathBuf>);

/// env var -> app-local tools -> legacy settings -> bare name on PATH.
fn tool(env: &str, exe: &str, from_ini: fn(IniPaths) -> Option<PathBuf>) -> PathBuf {
    if let Some(p) = std::env::var_os(env) { return PathBuf::from(p); }
    if let Some(local) = std::env::current_exe().ok().and_then(|p| {
        let path = p.parent()?.join(INSTALLED_TOOLS).join(exe);
        path.is_file().then_some(path)
    }) {
        return local;
    }
    if let Some(profile) = std::env::var_os("USERPROFILE") {
        let legacy = PathBuf::from(profile).join("Apps/VR2Normal");
        let from_ini = std::fs::read_to_string(legacy.join("VR2Normal.ini")).ok()
            .and_then(|text| from_ini(parse_vr2normal_ini(&text)))
            .filter(|path| path.is_file());
        if let Some(path) = from_ini { return path; }
        let path = legacy.join(INSTALLED_TOOLS).join(exe);
        if path.is_file() { return path; }
    }
    PathBuf::from(exe.trim_end_matches(".exe"))
}

pub fn ffmpeg_path() -> PathBuf { tool("VR2N_FFMPEG", "ffmpeg.exe", |p| p.0) }
pub fn ffprobe_path() -> PathBuf { tool("VR2N_FFPROBE", "ffprobe.exe", |p| p.1) }

/// Command that doesn't flash a console window on Windows.
pub fn hidden_command(program: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    let mut c = std::process::Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    c
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn ini_parse() {
        let t = "[x]\r\nffmpegbin=C:\\Users\\m\\ffmpeg.exe\r\nffprobebin=D:\\p.exe\r\n";
        assert_eq!(parse_vr2normal_ini(t), (Some(PathBuf::from(r"C:\Users\m\ffmpeg.exe")), Some(PathBuf::from(r"D:\p.exe"))));
        assert_eq!(parse_vr2normal_ini("nothing"), (None, None));
    }
}
