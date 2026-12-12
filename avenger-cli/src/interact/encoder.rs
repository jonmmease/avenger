//! A recording sends an ordered stream of RGBA buffers to exactly one writer.
use super::Video;
use std::{
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, Command, Stdio},
    thread::JoinHandle,
};

fn extension(path: &Path) -> String {
    path.extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase()
}

impl Video {
    pub fn native(&self, mac: bool) -> bool {
        mac && self.ffmpeg.is_none()
            && self.arguments.is_empty()
            && self
                .record
                .as_deref()
                .is_some_and(|p| matches!(extension(p).as_str(), "mov" | "mp4"))
    }

    fn ffmpeg_options(&self, w: u32, h: u32) -> Vec<String> {
        let mut args = "-hide_banner -loglevel error -y -f rawvideo -pix_fmt rgba -s"
            .split_whitespace()
            .map(String::from)
            .collect::<Vec<_>>();
        args.extend([
            format!("{w}x{h}"),
            "-framerate".into(),
            self.video_fps.to_string(),
            "-i".into(),
            "-".into(),
        ]);
        if self.arguments.is_empty() {
            match extension(self.record.as_ref().unwrap()).as_str() {
                "mp4" | "mov" => args.extend(
                    [
                        "-vf",
                        "pad=ceil(iw/2)*2:ceil(ih/2)*2",
                        "-pix_fmt",
                        "yuv420p",
                    ]
                    .map(String::from),
                ),
                "gif" => args.extend(
                    [
                        "-filter_complex",
                        "split[a][b];[a]palettegen[p];[b][p]paletteuse",
                    ]
                    .map(String::from),
                ),
                _ => {}
            }
        } else {
            args.extend_from_slice(&self.arguments);
        }
        args
    }
}

pub(super) enum Encoder {
    #[cfg(target_os = "macos")]
    Native(mac::Movie),
    Pipe(Child, JoinHandle<Option<String>>),
}

impl Encoder {
    pub fn open(options: &Video, w: u32, h: u32) -> Result<Self, String> {
        let path = options.record.as_ref().unwrap();
        #[cfg(target_os = "macos")]
        if options.native(true) {
            return mac::Movie::open(path, w, h, options.video_fps).map(Self::Native);
        }
        let executable = options.ffmpeg.as_deref().unwrap_or(Path::new("ffmpeg"));
        let mut child = Command::new(executable)
            .args(options.ffmpeg_options(w,h))
            .arg(path)
            .stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped())
            .spawn().map_err(|e| format!("{}: {e}. Install ffmpeg or set --ffmpeg PATH. On macOS, plain MP4 and MOV use AVFoundation.",executable.display()))?;
        let stderr = child.stderr.take().unwrap();
        // Drain stderr concurrently so a full pipe cannot stall a frame write.
        let errors =
            std::thread::spawn(move || BufReader::new(stderr).lines().map_while(Result::ok).last());
        Ok(Self::Pipe(child, errors))
    }
    pub fn write(&mut self, pixels: &[u8]) -> Result<(), String> {
        match self {
            #[cfg(target_os = "macos")]
            Self::Native(movie) => movie.write(pixels),
            Self::Pipe(child, _) => child
                .stdin
                .as_mut()
                .unwrap()
                .write_all(pixels)
                .map_err(|e| format!("ffmpeg: {e}")),
        }
    }
    pub fn finish(self) -> Result<(), String> {
        match self {
            #[cfg(target_os = "macos")]
            Self::Native(movie) => movie.finish(),
            Self::Pipe(mut child, errors) => {
                let status = child.wait().map_err(|e| format!("ffmpeg: {e}"))?;
                let last = errors.join().unwrap_or_default();
                if status.success() {
                    Ok(())
                } else {
                    Err(format!(
                        "ffmpeg: {}",
                        last.unwrap_or_else(|| status.to_string())
                    ))
                }
            }
        }
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use std::{
        ffi::{c_char, c_void, CStr, CString},
        path::{Path, PathBuf},
        ptr::NonNull,
    };
    type Error = [c_char; 1024];
    extern "C" {
        fn av_movie_open(
            path: *const c_char,
            mov: bool,
            w: i32,
            h: i32,
            rate: i32,
            error: *mut c_char,
        ) -> *mut c_void;
        fn av_movie_write(handle: *mut c_void, rgba: *const u8, error: *mut c_char) -> bool;
        fn av_movie_close(handle: *mut c_void, finish: bool, error: *mut c_char) -> bool;
    }
    fn failure(error: &Error) -> String {
        let message = unsafe { CStr::from_ptr(error.as_ptr()) }.to_string_lossy();
        format!("AVFoundation: {message}. Try --ffmpeg ffmpeg")
    }
    pub(crate) struct Movie {
        handle: Option<NonNull<c_void>>,
        bytes: usize,
        path: PathBuf,
        temporary: PathBuf,
    }
    impl Movie {
        pub fn open(path: &Path, w: u32, h: u32, rate: u32) -> Result<Self, String> {
            // AVAssetWriter requires a new file. Replace the destination only after
            // the encoder has successfully finished writing the movie.
            let temporary = path.with_file_name(format!(
                ".avenger-{}-{}.{}",
                std::process::id(),
                chrono::Utc::now().timestamp_micros(),
                super::extension(path)
            ));
            let name = CString::new(temporary.as_os_str().as_encoded_bytes())
                .map_err(|e| e.to_string())?;
            let mut error = [0; 1024];
            let handle = unsafe {
                av_movie_open(
                    name.as_ptr(),
                    super::extension(path) == "mov",
                    w as i32,
                    h as i32,
                    rate as i32,
                    error.as_mut_ptr(),
                )
            };
            let handle = NonNull::new(handle).ok_or_else(|| failure(&error))?;
            Ok(Self {
                handle: Some(handle),
                bytes: w as usize * h as usize * 4,
                path: path.into(),
                temporary,
            })
        }
        pub fn write(&mut self, pixels: &[u8]) -> Result<(), String> {
            assert_eq!(pixels.len(), self.bytes);
            let mut error = [0; 1024];
            // Each call synchronously copies exactly width * height RGBA pixels.
            if unsafe {
                av_movie_write(
                    self.handle.unwrap().as_ptr(),
                    pixels.as_ptr(),
                    error.as_mut_ptr(),
                )
            } {
                Ok(())
            } else {
                Err(failure(&error))
            }
        }
        pub fn finish(mut self) -> Result<(), String> {
            let mut error = [0; 1024];
            let handle = self.handle.take().unwrap();
            if !unsafe { av_movie_close(handle.as_ptr(), true, error.as_mut_ptr()) } {
                return Err(failure(&error));
            }
            std::fs::rename(&self.temporary, &self.path)
                .map_err(|e| format!("{}: {e}", self.path.display()))
        }
    }
    impl Drop for Movie {
        fn drop(&mut self) {
            if let Some(handle) = self.handle.take() {
                unsafe {
                    av_movie_close(handle.as_ptr(), false, [0; 1024].as_mut_ptr());
                }
            }
            let _ = std::fs::remove_file(&self.temporary);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn explicit_options_replace_the_defaults_and_force_ffmpeg() {
        let mut video = Video {
            record: Some("example.mov".into()),
            video_fps: 30,
            video_scale: 1.,
            ffmpeg: None,
            arguments: Vec::new(),
        };
        assert!(video.native(true));
        assert!(!video.native(false));
        assert!(video
            .ffmpeg_options(101, 50)
            .join(" ")
            .contains("101x50 -framerate 30 -i - -vf pad="));
        video.ffmpeg = Some("custom".into());
        assert!(!video.native(true));
        video.ffmpeg = None;
        video.arguments = vec!["-crf".into(), "17".into()];
        assert!(!video.native(true));
        assert!(video
            .ffmpeg_options(10, 10)
            .join(" ")
            .ends_with("-i - -crf 17"));
        video.arguments.clear();
        video.record = Some("a.gif".into());
        assert!(!video.native(true));
        assert!(video
            .ffmpeg_options(10, 10)
            .join(" ")
            .contains("palettegen"));
    }
    #[cfg(unix)]
    #[test]
    fn a_pipe_receives_every_frame_and_reports_the_last_error_line() {
        use std::{fs, os::unix::fs::PermissionsExt};
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("writer");
        fs::write(&program,"#!/bin/sh\nfor path do :; done\ncat > \"$path\"\necho first >&2\necho final >&2\nexit 1\n").unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
        let output = dir.path().join("test.mp4");
        let video = Video {
            record: Some(output.clone()),
            video_fps: 30,
            video_scale: 1.,
            ffmpeg: Some(program),
            arguments: vec![],
        };
        let mut writer = Encoder::open(&video, 1, 1).unwrap();
        for _ in 0..3 {
            writer.write(&[1, 2, 3, 255]).unwrap();
        }
        assert_eq!(writer.finish().unwrap_err(), "ffmpeg: final");
        assert_eq!(fs::read(output).unwrap(), [1, 2, 3, 255].repeat(3));
    }
}
