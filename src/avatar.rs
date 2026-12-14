//! Local portrait animation using the pinned audio.cpp TalkingHead runtime.
//! No inference is performed by the UI thread; speech and avatar jobs are exclusive.
use super::{panel, muted, section, primary, BACKGROUND, WARNING, ACCENT, PANEL, BORDER};
use eframe::egui::{self, RichText, Stroke};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, atomic::{AtomicBool, Ordering}, mpsc::{self, Receiver}},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
#[cfg(windows)]
use std::os::windows::process::CommandExt;

const ROOT: &str = "avatar-runtime";
const NATIVE_FPS: u32 = 25;
const DISK_RESERVE: u64 = 1 << 30;
const MAX_FRAME_COUNT: u64 = 1_000_000; // six-digit engine frame indices

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum InferenceMode { Offline, Streaming }
impl InferenceMode {
    fn key(self) -> &'static str { match self { Self::Offline => "offline", Self::Streaming => "streaming" } }
    fn gestures(self, requested: bool) -> bool { requested && self == Self::Offline }
}

fn storage_required(w: u32, h: u32, seconds: f64, format: Format) -> Result<u64, String> {
    let frames = (seconds * f64::from(NATIVE_FPS)).ceil() as u64 + 8;
    if frames > MAX_FRAME_COUNT { return Err("Narration exceeds the engine's six-digit frame sequence capacity.".into()); }
    let raw = frames * u64::from(w) * u64::from(h) * 3;
    // Account for encoded output, filesystem overhead, resampled audio and free-space reserve.
    let headroom = if format == Format::Gif { raw } else { raw / 4 };
    Ok(raw.saturating_add(headroom).saturating_add(DISK_RESERVE))
}

#[cfg(windows)]
fn disk_available(path: &Path) -> Result<u64, String> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    extern "system" {
        fn GetDiskFreeSpaceExW(directory: *const u16, available: *mut u64, total: *mut u64, free: *mut u64) -> i32;
    }
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let mut available = 0_u64;
    // SAFETY: the path is NUL-terminated and available points to writable u64 storage.
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut available, std::ptr::null_mut(), std::ptr::null_mut()) };
    if ok == 0 { return Err(format!("Could not query free disk space: {}", std::io::Error::last_os_error())); }
    Ok(available)
}

#[cfg(not(windows))]
fn disk_available(_path: &Path) -> Result<u64, String> {
    Err("Native avatar rendering is currently supported on Windows only.".into())
}

fn require_disk(path: &Path, required: u64) -> Result<(), String> {
    let available = disk_available(path)?;
    if available < required {
        return Err(format!("Insufficient free disk space for this render: {:.1} GiB required (including reserve), {:.1} GiB available. Choose a lower resolution or free disk space.", required as f64 / (1u64 << 30) as f64, available as f64 / (1u64 << 30) as f64));
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Backend { Cuda, Vulkan, Cpu }
impl Backend {
    fn name(self) -> &'static str { match self { Self::Cuda => "CUDA", Self::Vulkan => "Vulkan", Self::Cpu => "CPU" } }
    fn key(self) -> &'static str { match self { Self::Cuda => "cuda", Self::Vulkan => "vulkan", Self::Cpu => "cpu" } }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Quality { Full, Realtime }
impl Quality {
    fn key(self) -> &'static str { match self { Self::Full => "full", Self::Realtime => "realtime" } }
    fn label(self) -> &'static str { match self { Self::Full => "Full quality", Self::Realtime => "Fast renderer" } }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Format { Mp4, Webm, Gif }
impl Format {
    fn ext(self) -> &'static str { match self { Self::Mp4 => "mp4", Self::Webm => "webm", Self::Gif => "gif" } }
}
const EMOTIONS: &[&str] = &["neutral", "happy", "sad", "angry", "surprise", "fear", "disgust", "contempt"];

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct AvatarSettings {
    image: String,
    audio: String,
    use_take: bool,
    backend: Backend,
    quality: Quality,
    emotion: String,
    head_motion: f32,
    eyes: bool,
    gestures: bool,
    mode: InferenceMode,
    fade: f32,
    resolution: u32,
    fps: u32,
    format: Format,
    green_screen: bool,
    key_similarity: f32,
    seed: u32,
}
impl Default for AvatarSettings {
    fn default() -> Self {
        Self {
            image: String::new(), audio: String::new(), use_take: true,
            backend: Backend::Vulkan, quality: Quality::Full,
            emotion: "neutral".into(), head_motion: 0.45, eyes: true,
            gestures: false, mode: InferenceMode::Offline, fade: 0.2, resolution: 768, fps: 30, format: Format::Mp4,
            green_screen: false, key_similarity: 0.16, seed: 1,
        }
    }
}
impl AvatarSettings {
    fn engine(&self) -> PathBuf { Path::new(ROOT).join(self.backend.key()).join("audiocpp_cli.exe") }
    fn model(&self) -> PathBuf { Path::new(ROOT).join("models").join(format!("talkinghead-{}-f32.gguf", self.quality.key())) }
    fn ready(&self) -> bool {
        self.engine().is_file() && self.model().is_file()
            && self.model().with_extension("gguf.lock.json").is_file()
            && ffmpeg("ffmpeg").is_file() && ffmpeg("ffprobe").is_file() && ffmpeg("ffplay").is_file()
    }
    fn check(&self) -> Result<(), String> {
        if ![512, 768, 1024].contains(&self.resolution) || ![25, 30, 60].contains(&self.fps)
            || !EMOTIONS.contains(&self.emotion.as_str())
            || !self.head_motion.is_finite() || !(0.0..=1.0).contains(&self.head_motion)
            || !self.fade.is_finite() || !(0.0..=1.0).contains(&self.fade)
            || !self.key_similarity.is_finite() || !(0.01..=0.4).contains(&self.key_similarity)
            || self.seed > i32::MAX as u32
        { return Err("Invalid avatar settings.".into()); }
        if self.green_screen && self.format == Format::Mp4 {
            return Err("MP4 has no alpha channel. Select WebM or GIF to key a green background.".into());
        }
        Ok(())
    }
}
fn ffmpeg(name: &str) -> PathBuf { Path::new(ROOT).join("ffmpeg").join(format!("{name}.exe")) }
fn absolute(path: &Path) -> Result<PathBuf, String> {
    std::path::absolute(path).map_err(|e| format!("Cannot resolve {}: {e}", path.display()))
}
fn cancelled(flag: &AtomicBool) -> Result<(), String> {
    if flag.load(Ordering::Relaxed) { Err("Cancelled.".into()) } else { Ok(()) }
}
fn quiet(command: &mut Command) {
    #[cfg(windows)]
    command.creation_flags(0x08000000);
    command.stdin(Stdio::null());
}
fn terminate(child: &mut Child, tree: bool) {
    #[cfg(windows)]
    if tree {
        let mut kill = Command::new("taskkill.exe");
        quiet(&mut kill);
        let _ = kill.args(["/PID", &child.id().to_string(), "/T", "/F"]).stdout(Stdio::null()).stderr(Stdio::null()).status();
    }
    #[cfg(not(windows))]
    let _ = tree;
    let _ = child.kill();
    let _ = child.wait();
}
fn run(command: &mut Command, work: &Path, stage: &str, flag: &AtomicBool, tree: bool) -> Result<PathBuf, String> {
    cancelled(flag)?;
    let stdout = work.join(format!("{stage}.stdout.log"));
    let stderr = work.join(format!("{stage}.stderr.log"));
    quiet(command);
    command.stdout(File::create(&stdout).map_err(|e| e.to_string())?)
        .stderr(File::create(&stderr).map_err(|e| e.to_string())?);
    let mut child = command.spawn().map_err(|e| format!("{stage}: {e}"))?;
    let monitor_disk = matches!(stage, "inference" | "encode" | "palette");
    let mut last_disk_check = Instant::now();
    loop {
        if flag.load(Ordering::Relaxed) {
            terminate(&mut child, tree);
            return Err("Cancelled.".into());
        }
        if monitor_disk && last_disk_check.elapsed() >= Duration::from_secs(1) {
            if let Err(e) = require_disk(work, DISK_RESERVE) {
                terminate(&mut child, tree);
                return Err(e);
            }
            last_disk_check = Instant::now();
        }
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(stdout),
            Ok(Some(status)) => {
                let detail = tail(&stderr);
                return Err(format!("{stage} failed ({status}). {detail}"));
            }
            Ok(None) => thread::sleep(Duration::from_millis(80)),
            Err(e) => { terminate(&mut child, tree); return Err(format!("{stage}: {e}")); }
        }
    }
}
fn tail(path: &Path) -> String {
    let Ok(mut file) = File::open(path) else { return String::new(); };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let _ = file.seek(SeekFrom::Start(len.saturating_sub(4096)));
    let mut bytes = Vec::new();
    let _ = file.take(4096).read_to_end(&mut bytes);
    String::from_utf8_lossy(&bytes).trim().chars().take(800).collect()
}
fn audio_duration(path: &Path) -> Result<f64, String> {
    let wav = hound::WavReader::open(path).map_err(|e| format!("Invalid WAV: {e}"))?;
    let spec = wav.spec();
    if spec.sample_rate == 0 || spec.channels == 0 || spec.channels > 2 || wav.duration() == 0 {
        return Err("Use a nonempty mono or stereo WAV.".into());
    }
    let seconds = f64::from(wav.duration()) / f64::from(spec.sample_rate);
    if seconds < 0.20 { return Err("Use at least 200 ms of audio.".into()); }
    Ok(seconds)
}
fn input_path(path: &str, kind: &str) -> Result<PathBuf, String> {
    if path.trim().is_empty() { return Err(format!("Choose {kind}.")); }
    let path = absolute(Path::new(path))?;
    if !path.is_file() { return Err(format!("{kind} not found: {}", path.display())); }
    Ok(path)
}
fn read_dimensions(path: &Path) -> Result<(u32, u32), String> {
    let value: serde_json::Value = serde_json::from_slice(&fs::read(path).map_err(|e| e.to_string())?)
        .map_err(|e| format!("Invalid probe metadata: {e}"))?;
    let stream = &value["streams"][0];
    let w = stream["width"].as_u64().ok_or("Missing video width.")?;
    let h = stream["height"].as_u64().ok_or("Missing video height.")?;
    if w < 2 || h < 2 || w > 1024 || h > 1024 || w % 2 != 0 || h % 2 != 0 {
        return Err(format!("Unexpected frame dimensions: {w}x{h}."));
    }
    Ok((w as u32, h as u32))
}
fn probe(exe: &Path, input: &Path, work: &Path, name: &str, flag: &AtomicBool) -> Result<PathBuf, String> {
    run(Command::new(exe).args(["-v", "error", "-select_streams", "v:0", "-show_entries", "stream=width,height,avg_frame_rate,nb_frames:format=duration", "-of", "json"]).arg(input), work, name, flag, false)
}
fn raw_frames(dir: &Path, w: u32, h: u32, seconds: f64) -> Result<usize, String> {
    let size = u64::from(w) * u64::from(h) * 3;
    let mut frames = Vec::new();
    for item in fs::read_dir(dir).map_err(|e| e.to_string())? {
        let item = item.map_err(|e| e.to_string())?;
        let name = item.file_name();
        let Some(name) = name.to_str() else { continue; };
        let Some(index) = name.strip_prefix("talkinghead_video_").and_then(|n| n.strip_suffix(".rgb")) else { continue; };
        if index.len() != 6 { return Err(format!("Invalid frame filename: {name}")); }
        let index: usize = index.parse().map_err(|_| "Invalid frame index.")?;
        if !item.file_type().map_err(|e| e.to_string())?.is_file()
            || item.metadata().map_err(|e| e.to_string())?.len() != size {
            return Err(format!("Frame {index} does not match {w}x{h} RGB24. Inspect the engine log."));
        }
        frames.push(index);
    }
    frames.sort_unstable();
    if frames.is_empty() || frames.iter().enumerate().any(|(i, &n)| i != n) {
        return Err("The engine returned no frames or a non-contiguous frame sequence.".into());
    }
    if (frames.len() as f64 / f64::from(NATIVE_FPS) - seconds).abs() > 0.25 {
        return Err(format!("Engine returned {} frames for {seconds:.2}s audio; refusing a desynchronized export.", frames.len()));
    }
    Ok(frames.len())
}
fn gif_filter(settings: &AvatarSettings) -> String {
    let fps = format!("fps={}", settings.fps);
    if settings.green_screen { format!("{fps},format=rgba,colorkey=0x00ff00:{:.3}:0.04", settings.key_similarity) }
    else { fps }
}

fn raw_input(command: &mut Command, frames: &Path, w: u32, h: u32) {
    command.args(["-nostdin", "-v", "error", "-y", "-f", "image2", "-c:v", "rawvideo", "-pixel_format", "rgb24", "-video_size"])
        .arg(format!("{w}x{h}")).args(["-framerate", "25", "-start_number", "0", "-i"])
        .arg(frames.join("talkinghead_video_%06d.rgb"));
}

fn codec_args(settings: &AvatarSettings) -> Vec<String> {
    let fps = format!("fps={}", settings.fps);
    let mut args = Vec::new();
    if settings.format == Format::Gif {
        args.extend(["-filter_complex".into(), format!("[0:v]{}[v];[v][1:v]paletteuse=dither=sierra2_4a:alpha_threshold=128", gif_filter(settings)), "-an".into(), "-loop".into(), "0".into()]);
        return args;
    }
    args.extend(["-map".into(), "0:v:0".into(), "-map".into(), "1:a:0".into()]);
    match settings.format {
        Format::Mp4 => args.extend(["-vf".into(), fps, "-c:v".into(), "libx264".into(), "-preset".into(), "fast".into(), "-crf".into(), "18".into(), "-pix_fmt".into(), "yuv420p".into(), "-c:a".into(), "aac".into(), "-b:a".into(), "192k".into(), "-movflags".into(), "+faststart".into()]),
        Format::Webm => {
            let filter = if settings.green_screen {
                format!("{fps},format=rgba,colorkey=0x00ff00:{:.3}:0.04,format=yuva420p", settings.key_similarity)
            } else { fps };
            args.extend(["-vf".into(), filter, "-c:v".into(), "libvpx-vp9".into(), "-crf".into(), "20".into(), "-b:v".into(), "0".into(), "-deadline".into(), "good".into(), "-cpu-used".into(), "3".into(), "-pix_fmt".into(), if settings.green_screen { "yuva420p".into() } else { "yuv420p".into() }, "-auto-alt-ref".into(), "0".into(), "-c:a".into(), "libopus".into(), "-b:a".into(), "128k".into()]);
        }
        Format::Gif => unreachable!(),
    }
    args.extend(["-shortest".into()]);
    args
}

#[derive(Debug)]
struct Video {
    path: PathBuf,
    format: Format,
    frames: usize,
    elapsed: f32,
}
enum Event { Stage(String), Done(Result<Option<Video>, String>) }
struct Work {
    rx: Receiver<Event>,
    cancel: Arc<AtomicBool>,
    started: Instant,
    thread: Option<thread::JoinHandle<()>>,
}
impl Drop for Work {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        if let Some(handle) = self.thread.take() { let _ = handle.join(); }
    }
}
fn render(settings: &AvatarSettings, image: &Path, audio: &Path, work: &Path, flag: &AtomicBool, tx: &mpsc::Sender<Event>) -> Result<Video, String> {
    let started = Instant::now();
    let seconds = audio_duration(audio)?;
    let mode = settings.mode.key();
    let engine = absolute(&settings.engine())?;
    let model = absolute(&settings.model())?;
    let encoder = absolute(&ffmpeg("ffmpeg"))?;
    let prober = absolute(&ffmpeg("ffprobe"))?;
    let portrait = work.join("portrait.png");
    let frames = work.join("frames");
    fs::create_dir(&frames).map_err(|e| e.to_string())?;
    let _ = tx.send(Event::Stage("Preparing portrait".into()));
    let scale = format!("scale={0}:{0}:force_original_aspect_ratio=decrease:force_divisible_by=2", settings.resolution);
    let mut prepare = Command::new(&encoder);
    prepare.args(["-nostdin", "-v", "error", "-y", "-i"]).arg(image);
    if settings.green_screen {
        // Flatten existing PNG alpha over green before inference; an opaque source is unchanged.
        let graph = format!("[0:v]{scale},format=rgba,split[fg][base];[base]format=rgb24,drawbox=x=0:y=0:w=iw:h=ih:color=0x00ff00:t=fill[bg];[bg][fg]overlay=format=rgb,format=rgb24");
        prepare.args(["-filter_complex", &graph]);
    } else { prepare.args(["-vf", &scale]); }
    prepare.args(["-frames:v", "1", "-pix_fmt", "rgb24"]).arg(&portrait);
    run(&mut prepare, work, "portrait", flag, false)?;
    let dimensions = probe(&prober, &portrait, work, "portrait-probe", flag)?;
    let (w, h) = read_dimensions(&dimensions)?;
    let required = storage_required(w, h, seconds, settings.format)?;
    require_disk(work, required)?;
    let speech = work.join("speech.wav");
    run(Command::new(&encoder).args(["-nostdin", "-v", "error", "-y", "-i"]).arg(audio)
        .args(["-vn", "-ac", "1", "-ar", "16000", "-c:a", "pcm_s16le"]).arg(&speech),
        work, "audio", flag, false)?;
    let _ = tx.send(Event::Stage(format!("Animating portrait ({mode}, 25 native FPS)")));
    let mut cmd = Command::new(&engine);
    // Keep model/runtime separate from the pinned TTS engine; use GGML rather than
    // the optional cuDNN F16 renderer on Pascal. No cloud services are involved.
    cmd.current_dir(work).args(["--family", "talkinghead", "--task", "gen", "--mode", mode, "--backend", settings.backend.key(), "--threads", "4", "--model"])
        .arg(model).arg("--audio").arg(&speech)
        .arg("--request-option").arg(format!("reference_image_file={}", portrait.display()))
        .args(["--request-option", "paste_back=true", "--request-option", "relative_motion=true"])
        .arg("--request-option").arg(format!("emotion={}", settings.emotion))
        .arg("--request-option").arg(format!("head_motion={}", settings.head_motion))
        .arg("--request-option").arg(format!("drive_eyes={}", settings.eyes))
        .arg("--request-option").arg(format!("seed={}", settings.seed))
        .arg("--request-option").arg(format!("fade_in_duration_sec={}", settings.fade))
        .arg("--request-option").arg(format!("fade_out_duration_sec={}", settings.fade))
        .args(["--session-option", r#"talkinghead.exec_plan={"renderer":{"impl":"ggml"}}"#, "--out-dir"]).arg(&frames)
        .arg("--log").arg("--log-file").arg(work.join("engine.log"));
    if settings.mode.gestures(settings.gestures) { cmd.args(["--request-option", "gestures=auto"]); }
    run(&mut cmd, work, "inference", flag, false)?;
    let count = raw_frames(&frames, w, h, seconds)?;
    let _ = tx.send(Event::Stage(format!("Encoding {} FPS {}", settings.fps, settings.format.ext().to_uppercase())));
    let output = work.join(format!("animation.{}", settings.format.ext()));
    let mut encode = Command::new(&encoder);
    raw_input(&mut encode, &frames, w, h);
    if settings.format == Format::Gif {
        // Two passes prevent the split/palettegen graph from buffering the whole clip.
        let palette = work.join("palette.png");
        let mut cmd = Command::new(&encoder);
        raw_input(&mut cmd, &frames, w, h);
        cmd.arg("-vf").arg(format!("{},palettegen=reserve_transparent=1", gif_filter(settings)))
            .args(["-frames:v", "1", "-update", "1"]).arg(&palette);
        run(&mut cmd, work, "palette", flag, false)?;
        encode.arg("-i").arg(&palette);
    } else { encode.arg("-i").arg(audio); }
    encode.args(codec_args(settings)).arg(&output);
    run(&mut encode, work, "encode", flag, false)?;
    let metadata = probe(&prober, &output, work, "video-probe", flag)?;
    if read_dimensions(&metadata)? != (w, h) || fs::metadata(&output).map_err(|e| e.to_string())?.len() == 0 {
        return Err("Encoded video failed validation.".into());
    }
    // Probe timestamps and decode the complete video once, not merely its header.
    let data: serde_json::Value = serde_json::from_slice(&fs::read(&metadata).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    let actual = data["format"]["duration"].as_str().and_then(|s| s.parse::<f64>().ok()).ok_or("Video duration unavailable.")?;
    if !actual.is_finite() || (actual - seconds).abs() > 0.3 { return Err(format!("Encoded duration {actual:.2}s differs from narration {seconds:.2}s.")); }
    run(Command::new(&encoder).args(["-nostdin", "-v", "error", "-xerror", "-i"]).arg(&output)
        .args(["-f", "null", "-"]), work, "decode-check", flag, false)?;
    // Keep only the validated animation and useful diagnostics.
    fs::remove_dir_all(&frames).map_err(|e| format!("Video encoded, but temporary frames could not be removed: {e}"))?;
    let _ = fs::remove_file(portrait);
    let _ = fs::remove_file(speech);
    let _ = fs::remove_file(work.join("palette.png"));
    Ok(Video { path: output, format: settings.format, frames: count, elapsed: started.elapsed().as_secs_f32() })
}
fn start(settings: AvatarSettings, input: Option<(PathBuf, PathBuf)>) -> Work {
    let (tx, rx) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&cancel);
    let handle = thread::spawn(move || {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
        let directory = Path::new("avatars").join(format!("job-{now}"));
        let result = (|| -> Result<Option<Video>, String> {
            let work = absolute(&directory)?;
            fs::create_dir_all(&work).map_err(|e| e.to_string())?;
            if let Some((image, audio)) = input {
                render(&settings, &image, &audio, &work, &flag, &tx).map(Some)
            } else {
                let _ = tx.send(Event::Stage("Installing verified local runtime".into()));
                let script = absolute(Path::new("setup-avatar.ps1"))?;
                run(Command::new("powershell.exe").args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"]).arg(script)
                    .args(["-Backend", settings.backend.name(), "-Quality", settings.quality.key()]), &work, "setup", &flag, true)?;
                if !settings.ready() { return Err("Installer did not produce all required files.".into()); }
                Ok(None)
            }
        })();
        let result = result.map_err(|e| format!("{e} Diagnostics: {}", directory.display()));
        // Never retain gigabytes of raw frames from an interrupted render.
        let _ = fs::remove_dir_all(directory.join("frames"));
        let _ = tx.send(Event::Done(result));
    });
    Work { rx, cancel, started: Instant::now(), thread: Some(handle) }
}

pub(super) struct AvatarState {
    pub(super) settings: AvatarSettings,
    job: Option<Work>,
    result: Option<Video>,
    preview: Option<Child>,
    message: String,
    stage: String,
}
impl AvatarState {
    pub(super) fn new(settings: AvatarSettings) -> Self {
        Self { settings, job: None, result: None, preview: None, message: String::new(), stage: String::new() }
    }
    pub(super) fn busy(&self) -> bool { self.job.is_some() }
    pub(super) fn poll(&mut self) {
        if let Some(child) = &mut self.preview {
            if child.try_wait().is_ok_and(|status| status.is_some()) { self.preview = None; }
        }
        let Some(work) = &self.job else { return; };
        loop {
            match work.rx.try_recv() {
                Ok(Event::Stage(stage)) => self.stage = stage,
                Ok(Event::Done(result)) => {
                    match result {
                        Ok(Some(video)) => {
                            self.message = format!("Video validated and saved: {}", video.path.display());
                            self.result = Some(video);
                        }
                        Ok(None) => self.message = "Avatar runtime installed. Ready to animate.".into(),
                        Err(e) => self.message = e,
                    }
                    self.job = None;
                    break;
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.message = "Avatar worker terminated unexpectedly.".into();
                    self.job = None;
                    break;
                }
            }
        }
    }
    fn launch(&mut self, take: Option<&Path>) {
        let inputs = (|| -> Result<_, String> {
            self.settings.check()?;
            let image = input_path(&self.settings.image, "reference portrait")?;
            let audio = if self.settings.use_take {
                absolute(take.ok_or("Select a narration take or import a WAV.")?)?
            } else { input_path(&self.settings.audio, "narration WAV")? };
            audio_duration(&audio)?;
            if !self.settings.ready() { return Err("Install the selected avatar runtime first.".into()); }
            Ok((image, audio))
        })();
        match inputs {
            Ok(inputs) => { self.stop_preview(); self.job = Some(start(self.settings.clone(), Some(inputs))); self.message.clear(); self.stage = "Starting".into(); }
            Err(e) => self.message = e,
        }
    }
    fn stop_preview(&mut self) {
        if let Some(mut child) = self.preview.take() { terminate(&mut child, false); }
    }
    fn preview(&mut self) {
        let Some(video) = &self.result else { return; };
        let path = video.path.clone();
        self.stop_preview();
        let mut command = Command::new(ffmpeg("ffplay"));
        quiet(&mut command);
        match command.args(["-autoexit", "-window_title", "Phonthera Avatar Preview", "-loglevel", "error"]).arg(path).stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
            Ok(child) => self.preview = Some(child),
            Err(e) => self.message = format!("Could not open preview: {e}"),
        }
    }
    fn export(&mut self) {
        let Some(video) = &self.result else { return; };
        let ext = video.format.ext();
        if let Some(dest) = rfd::FileDialog::new().add_filter(ext.to_uppercase(), &[ext]).set_file_name(format!("avatar.{ext}")).save_file() {
            if fs::canonicalize(&dest).ok().zip(fs::canonicalize(&video.path).ok()).is_some_and(|(a,b)| a == b) {
                self.message = "Already saved at that location.".into();
                return;
            }
            self.message = match fs::copy(&video.path, &dest) {
                Ok(_) => format!("Exported {}", dest.display()),
                Err(e) => format!("Export failed: {e}"),
            };
        }
    }
    pub(super) fn ui(&mut self, ctx: &egui::Context, speech_busy: bool, take: Option<&Path>) {
        let busy = self.busy();
        egui::CentralPanel::default().frame(panel(BACKGROUND, 22)).show(ctx, |ui| {
            egui::ScrollArea::vertical().id_salt("avatar_scroll").show(ui, |ui| {
                ui.label(RichText::new("Avatar animation").size(24.0).strong());
                muted(ui, "Local TalkingHead · reference portrait + narration");
                if speech_busy { ui.label(RichText::new("Finish the speech job before starting animation.").color(WARNING)); }
                ui.add_enabled_ui(!busy && !speech_busy, |ui| {
                    section(ui, "Source");
                    file_picker(ui, "Reference portrait", &mut self.settings.image, &["jpg", "jpeg", "png", "webp"]);
                    muted(ui, "Use a single frontal face with a closed mouth. For transparency, use a solid green backdrop or transparent PNG.");
                    ui.checkbox(&mut self.settings.use_take, "Use selected Phonthera take");
                    if self.settings.use_take {
                        muted(ui, take.map(|p| p.file_name().unwrap_or_default().to_string_lossy().into_owned()).unwrap_or_else(|| "No take selected in Narration.".into()));
                    } else { file_picker(ui, "Narration WAV", &mut self.settings.audio, &["wav"]); }
                    ui.separator();
                    section(ui, "Motion");
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Expression");
                        egui::ComboBox::from_id_salt("avatar_emotion").selected_text(&self.settings.emotion).show_ui(ui, |ui| {
                            for &emotion in EMOTIONS { ui.selectable_value(&mut self.settings.emotion, emotion.to_owned(), emotion); }
                        });
                    });
                    ui.add(egui::Slider::new(&mut self.settings.head_motion, 0.0..=1.0).text("Head movement"));
                    ui.add(egui::Slider::new(&mut self.settings.fade, 0.0..=1.0).text("Expression fade (s)"));
                    ui.checkbox(&mut self.settings.eyes, "Animate blinking and gaze");
                    ui.add_enabled_ui(self.settings.mode == InferenceMode::Offline, |ui| {
                        ui.checkbox(&mut self.settings.gestures, "Automatic prosody gestures").on_hover_text("Requires offline inference and whole-clip statistics.");
                    });
                    ui.horizontal(|ui| { ui.label("Motion seed"); ui.add(egui::DragValue::new(&mut self.settings.seed).range(0..=i32::MAX as u32)); });
                    ui.separator();
                    section(ui, "Renderer & export");
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Inference");
                        ui.selectable_value(&mut self.settings.mode, InferenceMode::Offline, "Offline");
                        ui.selectable_value(&mut self.settings.mode, InferenceMode::Streaming, "Streaming");
                    });
                    muted(ui, match self.settings.mode {
                        InferenceMode::Offline => "Full audio context; memory use increases with clip length.",
                        InferenceMode::Streaming => "Bounded audio context; automatic prosody gestures are disabled.",
                    });
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Backend");
                        for backend in [Backend::Cuda, Backend::Vulkan, Backend::Cpu] { ui.selectable_value(&mut self.settings.backend, backend, backend.name()); }
                    });
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Quality");
                        for quality in [Quality::Full, Quality::Realtime] { ui.selectable_value(&mut self.settings.quality, quality, quality.label()); }
                    });
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Long edge");
                        for size in [512, 768, 1024] { ui.selectable_value(&mut self.settings.resolution, size, format!("{size}px")); }
                        ui.separator();
                        for fps in [25, 30, 60] { ui.selectable_value(&mut self.settings.fps, fps, format!("{fps} FPS")); }
                    });
                    muted(ui, "Native motion is 25 FPS. Higher export rates resample frames; no invented motion.");
                    ui.horizontal(|ui| {
                        for format in [Format::Mp4, Format::Webm, Format::Gif] { ui.selectable_value(&mut self.settings.format, format, format.ext().to_uppercase()); }
                    });
                    if self.settings.format == Format::Gif { muted(ui, "GIF has no audio."); }
                    ui.add_enabled_ui(self.settings.format != Format::Mp4, |ui| {
                        ui.checkbox(&mut self.settings.green_screen, "Key background (transparent WebM/GIF)");
                        if self.settings.green_screen { ui.add(egui::Slider::new(&mut self.settings.key_similarity, 0.01..=0.4).text("Key tolerance")); }
                    });
                    if self.settings.format == Format::Mp4 && self.settings.green_screen { self.settings.green_screen = false; }
                    muted(ui, "No fixed duration cap in either mode. Available disk space and inference resources determine practical limits.");
                    if self.settings.ready() {
                        ui.horizontal_wrapped(|ui| {
                            if ui.add(primary("Generate animation")).clicked() { self.launch(take); }
                            if ui.button("Verify / repair runtime").clicked() { self.job = Some(start(self.settings.clone(), None)); self.message.clear(); self.stage = "Starting setup".into(); }
                        });
                    } else if ui.add(primary("Install avatar runtime")).clicked() {
                        self.job = Some(start(self.settings.clone(), None));
                        self.message.clear();
                        self.stage = "Starting setup".into();
                    }
                });
                if let Some(work) = &self.job {
                    ui.horizontal_wrapped(|ui| {
                        ui.spinner();
                        ui.label(format!("{} / {:.1}s", self.stage, work.started.elapsed().as_secs_f32()));
                        if ui.add_enabled(!work.cancel.load(Ordering::Relaxed), egui::Button::new("Cancel")).clicked() { work.cancel.store(true, Ordering::Relaxed); }
                    });
                }
                if !self.message.is_empty() { ui.label(RichText::new(&self.message).color(if self.message.contains("validated") || self.message.contains("installed") || self.message.starts_with("Exported") { ACCENT } else { WARNING })); }
                ui.separator();
                section(ui, "Preview");
                panel(PANEL, 12).stroke(Stroke::new(1.0_f32, BORDER)).show(ui, |ui| {
                    if let Some(video) = &self.result {
                        muted(ui, format!("{} native frames · {:.1}s render · {}", video.frames, video.elapsed, video.format.ext().to_uppercase()));
                        ui.horizontal_wrapped(|ui| {
                            if ui.button("Play video").clicked() { self.preview(); }
                            if ui.button("Stop preview").clicked() { self.stop_preview(); }
                            if ui.button("Export").clicked() { self.export(); }
                        });
                    } else { muted(ui, "Generate an animation to preview it in a local player."); }
                });
            });
        });
    }
}
impl Drop for AvatarState {
    fn drop(&mut self) { self.stop_preview(); }
}
fn file_picker(ui: &mut egui::Ui, label: &str, value: &mut String, extensions: &[&str]) {
    muted(ui, label);
    ui.horizontal(|ui| {
        let width = (ui.available_width() - 90.0).max(40.0);
        ui.add_sized([width, 30.0], egui::TextEdit::singleline(value));
        if ui.button("Browse").clicked() {
            if let Some(path) = rfd::FileDialog::new().add_filter(label, extensions).pick_file() { *value = path.to_string_lossy().into_owned(); }
        }
    });
}
#[cfg(test)]
mod tests {
    use super::*;
    fn temp() -> PathBuf {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!("phonthera-avatar-{}-{now}", std::process::id()));
        fs::create_dir(&path).unwrap();
        path
    }
    #[test]
    fn sane_defaults_and_alpha_constraints() {
        let mut s: AvatarSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(s.fps, 30);
        assert!(s.check().is_ok());
        s.green_screen = true;
        assert!(s.check().is_err());
        s.format = Format::Webm;
        assert!(s.check().is_ok());
        let args = codec_args(&s).join(" ");
        assert!(args.contains("colorkey") && args.contains("yuva420p"));
        assert!(args.contains("libopus"));
        s.format = Format::Gif;
        assert!(codec_args(&s).join(" ").contains("paletteuse"));
        s.head_motion = f32::NAN;
        assert!(s.check().is_err());
    }
    #[test]
    fn validates_raw_frame_sequence_and_timing() {
        let dir = temp();
        for i in 0..25 {
            fs::write(dir.join(format!("talkinghead_video_{i:06}.rgb")), [0u8; 12]).unwrap();
        }
        assert_eq!(raw_frames(&dir, 2, 2, 1.0).unwrap(), 25);
        assert!(raw_frames(&dir, 4, 2, 1.0).is_err());
        assert!(raw_frames(&dir, 2, 2, 3.0).is_err());
        fs::remove_file(dir.join("talkinghead_video_000010.rgb")).unwrap();
        assert!(raw_frames(&dir, 2, 2, 1.0).is_err());
        fs::remove_dir_all(dir).unwrap();
    }
    // Explicit, opt-in integration test; downloads are handled by setup-avatar.ps1.
    // The ordinary test suite remains offline and fast.
    #[test]
    #[ignore = "requires installed native TalkingHead runtime and licensed sample media"]
    fn native_avatar_smoke() {
        let image = absolute(Path::new(&std::env::var("PHONTHERA_AVATAR_SMOKE_IMAGE").expect("portrait fixture"))).unwrap();
        let audio = absolute(Path::new(&std::env::var("PHONTHERA_AVATAR_SMOKE_AUDIO").expect("WAV fixture"))).unwrap();
        let work = absolute(Path::new("avatars/smoke")).unwrap();
        fs::create_dir_all(&work).unwrap();
        let settings = AvatarSettings {
            backend: Backend::Cpu, quality: Quality::Realtime, resolution: 512,
            use_take: false, format: Format::Mp4, mode: InferenceMode::Streaming, ..AvatarSettings::default()
        };
        assert!(settings.ready(), "install CPU/realtime avatar runtime");
        let (tx, _rx) = mpsc::channel();
        let video = render(&settings, &image, &audio, &work, &AtomicBool::new(false), &tx)
            .expect("native portrait-to-video inference and encoding");
        assert!(video.frames > 1 && video.path.is_file());
        // Decode the rendered animation and check that at least two frames differ.
        // This catches a static placeholder but does not certify lip-sync fidelity.
        let encoder = absolute(&ffmpeg("ffmpeg")).unwrap();
        let hash = run(Command::new(encoder).args(["-nostdin", "-v", "error", "-i"])
            .arg(&video.path).args(["-map", "0:v:0", "-f", "framemd5", "-"]),
            &work, "motion-check", &AtomicBool::new(false), false).unwrap();
        let hashes: std::collections::HashSet<_> = fs::read_to_string(hash).unwrap()
            .lines().filter(|line| !line.starts_with('#')).filter_map(|line| line.rsplit(',').next().map(str::trim))
            .map(str::to_owned).collect();
        assert!(hashes.len() > 1, "animation contains no decoded pixel motion");
        println!("Native avatar smoke: {} frames, {} distinct decoded frame hashes, {:.2}s processing", video.frames, hashes.len(), video.elapsed);
    }
    #[test]
    fn long_form_mode_and_storage_budget() {
        let defaults: AvatarSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(defaults.mode, InferenceMode::Offline);
        assert_eq!(InferenceMode::Offline.key(), "offline");
        assert_eq!(InferenceMode::Streaming.key(), "streaming");
        assert!(InferenceMode::Offline.gestures(true));
        assert!(!InferenceMode::Offline.gestures(false));
        assert!(!InferenceMode::Streaming.gestures(true));
        let mut settings = defaults;
        settings.mode = InferenceMode::Streaming;
        settings.gestures = true;
        let restored: AvatarSettings = serde_json::from_str(&serde_json::to_string(&settings).unwrap()).unwrap();
        assert_eq!(restored.mode, InferenceMode::Streaming);
        assert!(restored.gestures);
        let short = storage_required(768, 432, 30.0, Format::Mp4).unwrap();
        let long = storage_required(768, 432, 180.0, Format::Mp4).unwrap();
        assert!(long > short && long > 3_000_000_000);
        assert!(storage_required(512, 288, 180.0, Format::Mp4).unwrap() < long);
        assert!(storage_required(768, 432, 180.0, Format::Gif).unwrap() > long);
        assert!(storage_required(768, 432, 50_000.0, Format::Mp4).is_err());
    }
    #[test]
    fn wav_duration_gate() {
        let dir = temp();
        let path = dir.join("audio.wav");
        let spec = hound::WavSpec { channels: 1, sample_rate: 16000, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
        let mut writer = hound::WavWriter::create(&path, spec).unwrap();
        for _ in 0..16000 { writer.write_sample(1000i16).unwrap(); }
        writer.finalize().unwrap();
        assert_eq!(audio_duration(&path).unwrap(), 1.0);
        let mut writer = hound::WavWriter::create(&path, spec).unwrap();
        for _ in 0..(16000 * 31) { writer.write_sample(1000i16).unwrap(); }
        writer.finalize().unwrap();
        assert_eq!(audio_duration(&path).unwrap(), 31.0);
        fs::remove_dir_all(dir).unwrap();
    }
}
