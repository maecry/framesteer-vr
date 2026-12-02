use crate::sendcmd::{InputLayout, Stereo};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VideoInfo {
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub duration: f64,
    pub has_audio: bool,
    pub video_start_offset: f64,
    #[serde(default)]
    pub gpu: GpuVideoInfo,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GpuVideoInfo {
    pub rate: String,
    pub pixel_format: Option<String>,
    pub colors: [Option<String>; 4],
    pub has_display_transform: bool,
    pub audio_stream_index: Option<u64>,
}

fn ratio(s: &str) -> Option<f64> {
    let (n, d) = s.split_once('/')?;
    let (n, d): (f64, f64) = (n.parse().ok()?, d.parse().ok()?);
    let r = n / d;
    (r.is_finite() && r > 0.0).then_some(r)
}

pub fn parse_ffprobe_json(json: &str) -> anyhow::Result<VideoInfo> {
    let v: serde_json::Value = serde_json::from_str(json)?;
    let streams = v["streams"].as_array().map(|a| a.as_slice()).unwrap_or(&[]);
    let kind = |k: &str| streams.iter().find(|s| s["codec_type"] == k);
    let vs = kind("video").ok_or_else(|| anyhow::anyhow!("no video stream"))?;
    let (rate, fps) = ["avg_frame_rate", "r_frame_rate"].iter()
        .find_map(|k| vs[*k].as_str().and_then(|rate| ratio(rate).map(|fps| (rate, fps))))
        .ok_or_else(|| anyhow::anyhow!("video stream has no valid frame rate"))?;
    let dim = |k: &str| vs[k].as_u64().map(|x| x as u32).ok_or_else(|| anyhow::anyhow!("missing {k}"));
    let duration = v["format"]["duration"].as_str().and_then(|d| d.parse::<f64>().ok())
        .or_else(|| vs["duration"].as_str().and_then(|d| d.parse().ok()))
        .ok_or_else(|| anyhow::anyhow!("missing duration"))?;
    // FFmpeg subtracts the container start time from timestamps before filtering.
    let start_time = |value: &serde_json::Value| value["start_time"].as_str()?.parse::<f64>().ok().filter(|t| t.is_finite());
    let video_start_offset = start_time(vs).zip(start_time(&v["format"]))
        .map_or(0.0, |(video, container)| (video - container).max(0.0));
    let gpu = GpuVideoInfo {
        rate: rate.into(),
        pixel_format: vs["pix_fmt"].as_str().map(str::to_owned),
        colors: ["color_range", "color_space", "color_primaries", "color_transfer"]
            .map(|key| vs[key].as_str().filter(|s| *s != "unknown").map(str::to_owned)),
        has_display_transform: vs["side_data_list"].as_array().is_some_and(|entries| {
            entries.iter().any(|entry| entry["side_data_type"] == "Display Matrix")
        }) || vs["tags"]["rotate"].as_str().is_some_and(|value| value != "0"),
        audio_stream_index: streams.iter().filter(|stream| stream["codec_type"] == "audio")
            .filter_map(|stream| Some((stream["channels"].as_u64().unwrap_or(0), std::cmp::Reverse(stream["index"].as_u64()?))))
            .max().map(|(_, index)| index.0),
    };
    Ok(VideoInfo { width: dim("width")?, height: dim("height")?, fps, duration, has_audio: kind("audio").is_some(), video_start_offset, gpu })
}

pub fn probe(file: &std::path::Path) -> anyhow::Result<VideoInfo> {
    let out = crate::settings::hidden_command(crate::settings::ffprobe_path())
        .args(["-v", "error", "-print_format", "json", "-show_streams", "-show_format"]).arg(file).output()?;
    if !out.status.success() {
        anyhow::bail!("ffprobe failed: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    parse_ffprobe_json(&String::from_utf8_lossy(&out.stdout))
}

pub fn guess_layout(w: u32, h: u32) -> (InputLayout, Stereo) {
    let a = w as f64 / h.max(1) as f64;
    if a >= 3.5 { (InputLayout::Equirect360, Stereo::SideBySide) }
    else if (1.8..=2.2).contains(&a) { (InputLayout::HalfEquirect180, Stereo::SideBySide) }
    else if (0.9..=1.1).contains(&a) { (InputLayout::Equirect360, Stereo::TopBottom) }
    else { (InputLayout::Equirect360, Stereo::Mono) }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn js(avg: &str, r: &str, video: bool) -> String {
        let v = if video { format!(r#"{{"codec_type":"video","width":5760,"height":2880,"avg_frame_rate":"{avg}","r_frame_rate":"{r}"}},"#) } else { String::new() };
        format!(r#"{{"streams":[{v}{{"codec_type":"audio"}}],"format":{{"duration":"123.456"}}}}"#)
    }
    #[test] fn parses_ratio_and_audio() {
        let i = parse_ffprobe_json(&js("60000/1001", "60/1", true)).unwrap();
        assert!((i.fps - 59.94006).abs() < 1e-5);
        assert_eq!((i.width, i.height, i.has_audio), (5760, 2880, true));
        assert!((i.duration - 123.456).abs() < 1e-9);
    }
    #[test] fn falls_back_to_r_frame_rate() {
        assert_eq!(parse_ffprobe_json(&js("0/0", "30/1", true)).unwrap().fps, 30.0);
    }
    #[test] fn measures_video_start_relative_to_container() {
        let mut json: serde_json::Value = serde_json::from_str(&js("30/1", "30/1", true)).unwrap();
        assert_eq!(parse_ffprobe_json(&json.to_string()).unwrap().video_start_offset, 0.0);
        json["streams"][0]["start_time"] = "4.021".into();
        json["format"]["start_time"] = "4.000".into();
        assert!((parse_ffprobe_json(&json.to_string()).unwrap().video_start_offset - 0.021).abs() < 1e-9);
    }
    #[test] fn rejects_bad_fps_and_no_video() {
        assert!(parse_ffprobe_json(&js("0/0", "0/0", true)).is_err());
        assert!(parse_ffprobe_json(&js("5/0", "5/0", true)).is_err());
        assert!(parse_ffprobe_json(&js("30/1", "30/1", false)).is_err());
    }
    #[test] fn guess_table() {
        assert_eq!(guess_layout(5760, 2880), (InputLayout::HalfEquirect180, Stereo::SideBySide));
        assert_eq!(guess_layout(4096, 4096), (InputLayout::Equirect360, Stereo::TopBottom));
        assert_eq!(guess_layout(7680, 2160), (InputLayout::Equirect360, Stereo::SideBySide));
        assert_eq!(guess_layout(1920, 1080), (InputLayout::Equirect360, Stereo::Mono));
    }
    #[test] fn probe_generated_file() {
        let ff = crate::settings::ffmpeg_path();
        if !ff.exists() || !crate::settings::ffprobe_path().exists() { eprintln!("skip: ffmpeg missing"); return; }
        let dir = std::env::temp_dir().join(format!("vr2n probe.{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("a b.mp4");
        let o = std::process::Command::new(&ff)
            .args(["-v", "error", "-f", "lavfi", "-i", "testsrc2=size=320x240:rate=30000/1001:duration=1", "-y"]).arg(&f).output().unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        let i = probe(&f);
        let _ = std::fs::remove_dir_all(&dir);
        let i = i.unwrap();
        assert!((i.fps - 29.97).abs() < 0.01, "{}", i.fps);
        assert_eq!((i.width, i.height, i.has_audio), (320, 240, false));
    }
}
