# FrameSteer VR

Reframe VR180 and 360° footage into flat video. Steer the camera while the video plays, refine the recorded moves on a keyframe timeline, and export the result.

- Preview equirectangular and 180° fisheye footage, with mono, side-by-side, and top/bottom input layouts.
- Record pan, tilt, roll, and field of view. Edit, retime, and undo keyframe changes on the timeline.
- Export up to 4K in H.264 or H.265, with optional audio copy, progress, ETA, and cancellation.
- Save the camera path and export settings in a `.vr2n.json` project for later editing or command-line export.

## Install on Windows

Use the 64-bit setup wizard from the repository’s **Releases** page. It installs both the editor and the CLI for your Windows account. Keep **Download FFmpeg and FFprobe** selected for a fresh setup.

The portable ZIP also contains both executables. For a portable or source build, use [FFmpeg 9.1 Essentials](https://github.com/GyanD/codexffmpeg/releases/tag/9.1), which includes the required `v360` filter and x264/x265 encoders. Put the extracted kit’s `bin` directory on `PATH` or set `VR2N_FFMPEG` and `VR2N_FFPROBE` to the full paths of the two executables.

## Edit and export

1. Open a video and check its projection and stereo layout.
2. Press **R** to arm recording and **Space** to play. Drag in the preview to steer. Pause or press **R** again to finish the pass.
3. Edit the resulting keyframes on the timeline, then save the project with **Ctrl+S**.
4. Open **Export**, choose the output path and encoding settings, and click **Start**.

Run this command in PowerShell from the installation or extracted ZIP folder.

```powershell
.\vr2normal-cli.exe "C:\Projects\camera-pass.vr2n.json" --output "C:\Renders\camera-pass.mkv"
```

The CLI uses the settings saved in the project. Without `--output`, it saves `<source stem>_VR2Normal.mkv` beside the source. Use `--overwrite` to replace an existing render or **Ctrl+C** to cancel.

## Build from source

Use the Windows MSVC Rust toolchain with Clippy and the Visual Studio C++ build tools. CI uses Rust 1.98.1.

```powershell
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
cargo build --locked --release --bins
```

The editor and CLI are built as `vr2normal.exe` and `vr2normal-cli.exe`. The installer build script requires [Inno Setup 6.7](https://jrsoftware.org/inno-setup/downloads).

```powershell
.\installer\build.ps1
```

The setup executable is written to `target\installer`. On GitHub, branch pushes and pull requests run the Windows checks and upload the installer and portable ZIP as Actions artifacts. Pushing a tag such as `v0.1.0` that matches the version in `Cargo.toml` publishes both files to a GitHub Release.

## License

[MIT](LICENSE) © 2026 maecry. FFmpeg and its dependencies use their own licenses.
