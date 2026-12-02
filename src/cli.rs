use crate::export::{default_output, export_timing, ExportJob, ExportStatus};
use crate::probe::probe;
use crate::project::Project;
use anyhow::{bail, Context, Result};
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const USAGE: &str = "\
Usage: vr2normal-cli [--output PATH] [--overwrite] PROJECT.json

Export a saved FrameSteer VR project using its camera path and export settings.
  -o, --output PATH  Output video path (default: <source stem>_VR2Normal.mkv).
  --overwrite        Replace an existing output after a successful export.
  -h, --help         Show this help.
";

struct Args {
    project: PathBuf,
    output: Option<PathBuf>,
    overwrite: bool,
}

impl Args {
    fn parse(mut args: impl Iterator<Item = OsString>) -> Result<Option<Self>> {
        let mut project = None;
        let mut output = None;
        let mut overwrite = false;
        let mut options = true;
        while let Some(arg) = args.next() {
            match (options, arg.to_str()) {
                (true, Some("-h" | "--help")) => return Ok(None),
                (true, Some("--")) => options = false,
                (true, Some("-o" | "--output")) => {
                    anyhow::ensure!(output.is_none(), "--output may only be specified once");
                    let value = args.next().filter(|v| !v.is_empty() && !v.as_encoded_bytes().starts_with(b"-"))
                        .context("--output requires a path")?;
                    output = Some(PathBuf::from(value));
                }
                (true, Some("--overwrite")) => overwrite = true,
                (true, Some(flag)) if flag.starts_with('-') => bail!("Unknown option {flag}"),
                _ => {
                    anyhow::ensure!(project.is_none(), "Expected a single project path");
                    project = Some(PathBuf::from(arg));
                }
            }
        }
        Ok(Some(Self { project: project.context("Expected a project JSON path")?, output, overwrite }))
    }
}

pub fn run() -> ExitCode {
    let args = match Args::parse(std::env::args_os().skip(1)) {
        Ok(Some(args)) => args,
        Ok(None) => {
            print!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            eprintln!("{e}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    match export(args) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("Export failed: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn export(args: Args) -> Result<ExitCode> {
    let project_file = std::path::absolute(&args.project)?;
    let mut project = Project::load(&project_file)
        .with_context(|| format!("Can't read project {}", project_file.display()))?;
    if project.video.is_relative() {
        project.video = project_file.with_file_name(&project.video);
    }
    let output = args.output.unwrap_or_else(|| default_output(&project.video));
    if !args.overwrite && output.symlink_metadata().is_ok() {
        bail!("Output already exists. Pass --overwrite to replace {}", output.display());
    }
    let interrupted = Arc::new(AtomicBool::new(false));
    let signal = interrupted.clone();
    ctrlc::set_handler(move || signal.store(true, Ordering::Relaxed))
        .context("Can't register Ctrl+C handler")?;
    let info = probe(&project.video)
        .with_context(|| format!("Can't open source video {}", project.video.display()))?;
    if interrupted.load(Ordering::Relaxed) {
        eprintln!("Cancelled");
        return Ok(ExitCode::from(130));
    }
    let mut job = ExportJob::from_project(&project, &info, &output)?;
    if !args.overwrite {
        job.require_new_output();
    }
    let started = Instant::now();
    let mut last_report_second = None;
    loop {
        if interrupted.load(Ordering::Relaxed) {
            job.cancel();
        }
        match job.poll() {
            ExportStatus::Running(progress) => {
                let elapsed = started.elapsed();
                if last_report_second != Some(elapsed.as_secs()) {
                    eprintln!("{:6.2}%   {}", progress.fraction * 100.0, export_timing(progress, elapsed.as_secs_f64()));
                    last_report_second = Some(elapsed.as_secs());
                }
            }
            ExportStatus::Done => {
                println!("{}", output.display());
                return Ok(ExitCode::SUCCESS);
            }
            ExportStatus::Failed(message) => bail!("{message}"),
            ExportStatus::Cancelled => {
                eprintln!("Cancelled");
                return Ok(ExitCode::from(130));
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}
