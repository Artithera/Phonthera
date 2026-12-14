#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use eframe::egui::{self, Color32, RichText, Stroke, Vec2};
use rodio::{Decoder, OutputStream, Sink};
use serde::{Deserialize, Serialize};
use std::{fs::{self, File}, io::{BufRead, BufReader}, path::{Path, PathBuf}, process::{Child, Command, Stdio}, sync::mpsc::{self, Receiver, Sender}, thread, time::{Duration, Instant, SystemTime, UNIX_EPOCH}};
#[cfg(windows)]
use std::os::windows::process::CommandExt;

const SCRIPT: &str = "Anime fans when you ask them for recommendations:\n\nAttack on Titan.\nOne Piece.\nDemon Slayer.\nJujutsu Kaisen.\n\nPlease stop recommending anime to people.";
const VOICE: &str = "Young American woman in her early twenties, slightly husky mid-low voice, natural conversational delivery, subtle vocal fry, dry sarcasm and restrained irritation, increasingly unimpressed, deadpan punchline, casual smartphone narration.";
const ACCENT: Color32 = Color32::from_rgb(104, 205, 175);

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
struct Settings {
    engine: String, base: String, text: String, voice: String,
    reference: String, reference_text: String, cpu: bool, steps: u32, cfg: f32,
    seed: u32, random_seed: bool, max_steps: u32,
}
impl Default for Settings {
    fn default() -> Self {
        Self { engine: "backend/audiocpp_cli.exe".into(), base: "models/voxcpm2-q8_0.gguf".into(), text: SCRIPT.into(), voice: VOICE.into(), reference: String::new(), reference_text: String::new(), cpu: false, steps: 16, cfg: 2.0, seed: 42, random_seed: true, max_steps: 0 }
    }
}
impl Settings {
    fn validate(&self) -> Result<(), String> {
        if self.text.trim().is_empty() { return Err("Enter narration text.".into()); }
        for (name, path) in [("Inference executable", &self.engine), ("VoxCPM2 GGUF", &self.base)] {
            if !Path::new(path).is_file() { return Err(format!("{name} not found: {path}")); }
        }
        if !self.reference.trim().is_empty() { if !Path::new(&self.reference).is_file() { return Err("Reference WAV not found.".into()); } if self.reference_text.trim().is_empty() { return Err("Enter the exact transcript of the reference WAV.".into()); } }
        if self.voice.contains('(') || self.voice.contains(')') { return Err("Remove parentheses from the voice description; they are reserved by VoxCPM2.".into()); }
        Ok(())
    }
    fn prompt(&self) -> String {
        let voice = self.voice.trim();
        if voice.is_empty() { self.text.trim().to_owned() } else { format!("({voice}){}", self.text.trim()) }
    }
    fn backend(&self) -> &'static str {
        if self.cpu { return "cpu"; }
        if fs::read_to_string(Path::new(&self.engine).parent().unwrap_or(Path::new("backend")).join("backend-kind.txt")).is_ok_and(|s| s.trim() == "vulkan") { "vulkan" } else { "cuda" }
    }
    fn request(&self, seed: u32) -> serde_json::Value {
        let text = self.prompt();
        let limit = if self.max_steps == 0 { (80 + text.chars().count() * 12 / 10).min(2000) as u32 } else { self.max_steps };
        let mut request = serde_json::json!({"id":"speech","text":text,"seed":seed,"num_inference_steps":self.steps,"guidance_scale":self.cfg,"text_chunk_size":200,"max_tokens":limit});
        if !self.reference.trim().is_empty() {
            request["audio"] = serde_json::json!(self.reference);
            request["voice_ref"] = serde_json::json!(self.reference);
            request["reference_text"] = serde_json::json!(self.reference_text.trim());
        }
        serde_json::json!({"requests":[request]})
    }
    fn args(&self, work: &Path) -> Vec<String> {
        vec!["--model".into(),self.base.clone(),"--task".into(),"tts".into(),"--backend".into(),self.backend().into(),"--threads".into(),"4".into(),"--request-sequence".into(),work.join("request.json").to_string_lossy().into_owned(),"--session-option".into(),"voxcpm2.audiovae_encoder_sample_capacity=576000".into(),"--out-dir".into(),work.join("out").to_string_lossy().into_owned(),"--batch-manifest-out".into(),work.join("manifest.json").to_string_lossy().into_owned(),"--log".into(),"--log-file".into(),work.join("engine.log").to_string_lossy().into_owned(),"--metrics".into()]
    }
}

struct Take { path: PathBuf, seed: u32, duration: f32, sample_rate: u32, peaks: Vec<f32>, elapsed: f32 }
impl Take {
    fn read(path: PathBuf, seed: u32, elapsed: f32) -> Result<Self, String> {
        let mut wav = hound::WavReader::open(&path).map_err(|e| format!("Invalid WAV: {e}"))?;
        let spec = wav.spec();
        let samples = wav.len() as usize;
        if samples == 0 || spec.sample_rate == 0 || spec.channels == 0 { return Err("Empty WAV output.".into()); }
        let width = 320usize; let mut peaks = vec![0.0_f32; width];
        let mut accumulate = |i: usize, v: f32| { let index = (i.saturating_mul(width) / samples).min(width - 1); peaks[index] = peaks[index].max(v.abs().min(1.0)); };
        match spec.sample_format {
            hound::SampleFormat::Float => for (i, sample) in wav.samples::<f32>().enumerate() { accumulate(i, sample.map_err(|e| e.to_string())?); },
            hound::SampleFormat::Int => { let scale = 2.0_f32.powi(i32::from(spec.bits_per_sample) - 1); for (i, sample) in wav.samples::<i32>().enumerate() { accumulate(i, sample.map_err(|e| e.to_string())? as f32 / scale); } }
        }
        Ok(Self { path, seed, duration: samples as f32 / spec.channels as f32 / spec.sample_rate as f32, sample_rate: spec.sample_rate, peaks, elapsed })
    }
}

enum Event { Log(String), Done(Result<Take, String>), Cancelled }
struct Job { rx: Receiver<Event>, cancel: Sender<()>, started: Instant, worker: Option<thread::JoinHandle<()>> }
impl Drop for Job { fn drop(&mut self) { let _ = self.cancel.send(()); if let Some(worker) = self.worker.take() { let _ = worker.join(); } } }
fn relay<R: std::io::Read + Send + 'static>(reader: R, tx: Sender<Event>) -> thread::JoinHandle<()> {
    thread::spawn(move || { for line in BufReader::new(reader).lines().map_while(Result::ok) { let _ = tx.send(Event::Log(line)); } })
}
fn stop(child: &mut Child) { let _ = child.kill(); let _ = child.wait(); }
fn launch(settings: Settings, output: PathBuf, seed: u32) -> Job {
    let (tx, rx) = mpsc::channel(); let (cancel, cancel_rx) = mpsc::channel(); let started = Instant::now();
    let worker = thread::spawn(move || {
        let work = output.with_extension("work");
        if let Err(e) = fs::create_dir(&work).and_then(|_| fs::write(work.join("request.json"), settings.request(seed).to_string())) {
            let _ = fs::remove_dir_all(&work);
            let _ = tx.send(Event::Done(Err(format!("Could not prepare inference: {e}")))); return;
        }
        let mut command = Command::new(&settings.engine);
        command.args(settings.args(&work)).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        for (key,value) in [("VOXCPM2_KV_CAPACITY","auto"),("VOXCPM2_AUDIOVAE_CPU","1"),("VOXCPM2_AUDIOVAE_THREADS","6"),("VOXCPM2_AUDIOVAE_GPU_CHUNK",if settings.backend()=="vulkan" {"5"} else {"10"}),("VOXCPM2_TOPLU_COZ","1"),("VOXCPM2_PROBE_EOS_CONFIRMATIONS","2"),("VOXCPM2_PROBE_POSITION_CONSENSUS","8"),("VOXCPM2_PROBE_ACOUSTIC_RESCUE","1"),("VOXCPM2_PROBE_HOLD_UNTIL","0"),("VOXCPM2_PROBE_DISABLE_EOS","0"),("VOXCPM2_PROBE_FULL_TRACE","0")] { command.env(key,value); }
        command.env("VOXCPM2_PROBE_PCM_DIR",&work).env("VOXCPM2_PROMPT_CACHE_DIR",work.join("cache"));
        #[cfg(windows)] command.creation_flags(0x08000000);
        let mut child = match command.spawn() { Ok(c) => c, Err(e) => { let _ = fs::remove_dir_all(&work); let _ = tx.send(Event::Done(Err(format!("Could not start inference: {e}")))); return; } };
        let stdout = relay(child.stdout.take().unwrap(), tx.clone()); let stderr = relay(child.stderr.take().unwrap(), tx.clone());
        let result = loop {
            if !matches!(cancel_rx.try_recv(), Err(mpsc::TryRecvError::Empty)) { stop(&mut child); break None; }
            match child.try_wait() { Ok(Some(status)) => break Some(if status.success() { fs::rename(work.join("out/speech.wav"), &output).map_err(|e| format!("Engine did not produce speech.wav: {e}")).and_then(|_| Take::read(output.clone(), seed, started.elapsed().as_secs_f32())) } else { Err(format!("Inference exited with {status}. See the engine log.")) }), Ok(None) => thread::sleep(Duration::from_millis(80)), Err(e) => { stop(&mut child); break Some(Err(e.to_string())); } }
        };
        let _ = stdout.join(); let _ = stderr.join();
        if let Ok(log) = fs::read_to_string(work.join("engine.log")) { if !log.contains("eos_accepted_at_patch") && matches!(&result, Some(Ok(_))) { let _ = tx.send(Event::Log("Warning: engine did not report a confirmed end of speech; audio may be truncated.".into())); } }
        let _ = fs::remove_dir_all(&work);
        match result { Some(Ok(take)) => { let _ = tx.send(Event::Done(Ok(take))); }, Some(Err(e)) => { let _ = fs::remove_file(output); let _ = tx.send(Event::Done(Err(e))); }, None => { let _ = fs::remove_file(output); let _ = tx.send(Event::Cancelled); } }
    });
    Job { rx, cancel, started, worker: Some(worker) }
}

struct Player { sink: Sink, _stream: OutputStream }
impl Player {
    fn open(path: &Path) -> Result<Self, String> {
        let (stream, handle) = OutputStream::try_default().map_err(|e| e.to_string())?;
        let sink = Sink::try_new(&handle).map_err(|e| e.to_string())?;
        let decoder = Decoder::new(BufReader::new(File::open(path).map_err(|e| e.to_string())?)).map_err(|e| e.to_string())?;
        sink.append(decoder); Ok(Self { sink, _stream: stream })
    }
}

struct App { settings: Settings, setup: Option<Child>, job: Option<Job>, takes: Vec<Take>, selected: Option<usize>, player: Option<Player>, logs: Vec<String>, message: String, cancelling: bool, log_open: bool }
impl App {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let mut style = (*cc.egui_ctx.style()).clone();
        style.visuals = egui::Visuals::dark();
        style.visuals.panel_fill = Color32::from_rgb(17, 19, 22);
        style.visuals.window_fill = Color32::from_rgb(24, 26, 30);
        style.visuals.extreme_bg_color = Color32::from_rgb(11, 13, 15);
        style.visuals.selection.bg_fill = ACCENT.gamma_multiply(0.35);
        style.spacing.item_spacing = Vec2::new(9.0, 9.0);
        style.spacing.button_padding = Vec2::new(12.0, 7.0);
        cc.egui_ctx.set_style(style);
        let mut settings: Settings = cc.storage.and_then(|s| eframe::get_value(s, "settings")).unwrap_or_default();
        if settings.engine == "backend/voxcpm2-cli.exe" { settings.engine = Settings::default().engine; }
        if settings.base == "models/VoxCPM2-BaseLM-Q8_0.gguf" { settings.base = Settings::default().base; }
        if fs::read_to_string("backend/backend-kind.txt").is_ok_and(|s| s.trim() == "cpu") { settings.cpu = true; }
        Self { settings, setup: None, job: None, takes: vec![], selected: None, player: None, logs: vec![], message: String::new(), cancelling: false, log_open: false }
    }
    fn setup_needed(&self) -> bool {
        let defaults = Settings::default();
        self.settings.engine == defaults.engine && self.settings.base == defaults.base && [&defaults.engine, &defaults.base].iter().any(|p| !Path::new(p.as_str()).is_file())
    }
    fn start_setup(&mut self) {
        #[cfg(windows)] {
            let mut command = Command::new("powershell.exe");
            command.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File", "setup.ps1"]);
            if self.settings.cpu { command.args(["-Backend","CPU"]); }
            command.creation_flags(0x00000010); // New console for download progress.
            match command.spawn() { Ok(child) => { self.setup = Some(child); self.message = "Downloading local engine and models. See the setup window.".into(); }, Err(e) => self.message = format!("Could not start setup: {e}") }
        }
        #[cfg(not(windows))] { self.message = "Automatic setup is available on Windows only.".into(); }
    }
    fn poll_setup(&mut self) {
        let Some(child) = self.setup.as_mut() else { return; };
        match child.try_wait() {
            Ok(None) => {},
            Ok(Some(status)) => {
                self.setup = None;
                if status.success() && !self.setup_needed() {
                    self.settings.cpu = fs::read_to_string("backend/backend-kind.txt").is_ok_and(|s| s.trim() == "cpu");
                    self.message = "Local engine and models ready.".into();
                } else { self.message = format!("Setup did not complete ({status}). Run setup.ps1 from a terminal to see details."); }
            },
            Err(e) => { self.setup = None; self.message = format!("Could not monitor setup: {e}"); }
        }
    }
    fn generate(&mut self) {
        if let Err(e) = self.settings.validate() { self.message = e; return; }
        let output_dir = PathBuf::from("takes");
        if let Err(e) = fs::create_dir_all(&output_dir) { self.message = e.to_string(); return; }
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
        let seed = if self.settings.random_seed { (now as u32) & 0x7fff_ffff } else { self.settings.seed };
        let output = output_dir.join(format!("take-{now}-{seed}.wav"));
        self.logs.clear(); self.message.clear(); self.cancelling = false;
        self.job = Some(launch(self.settings.clone(), output, seed));
    }
    fn poll(&mut self) {
        let Some(job) = &self.job else { return; };
        let mut finished = false;
        loop { match job.rx.try_recv() {
            Ok(Event::Log(line)) => { self.logs.push(line); if self.logs.len() > 2000 { self.logs.drain(..500); } },
            Ok(Event::Done(result)) => { finished = true; match result { Ok(take) => { self.takes.push(take); self.selected = Some(self.takes.len()-1); self.player = None; self.message = "Generation complete.".into(); }, Err(e) => { self.message = e; self.log_open = true; } } break; },
            Ok(Event::Cancelled) => { finished = true; self.message = "Generation cancelled.".into(); break; },
            Err(mpsc::TryRecvError::Empty) => break,
            Err(mpsc::TryRecvError::Disconnected) => { finished = true; self.message = "Inference worker terminated unexpectedly.".into(); break; }
        }}
        if finished { self.job = None; self.cancelling = false; }
    }
    fn play(&mut self) {
        if let Some(p) = &self.player { if !p.sink.empty() { if p.sink.is_paused() { p.sink.play(); } else { p.sink.pause(); } return; } }
        if let Some(i) = self.selected { match Player::open(&self.takes[i].path) { Ok(p) => self.player = Some(p), Err(e) => self.message = e } }
    }
    fn export(&mut self) {
        if let Some(i) = self.selected { if let Some(path) = rfd::FileDialog::new().add_filter("WAV audio", &["wav"]).set_file_name("narration.wav").save_file() { let src = &self.takes[i].path; if fs::canonicalize(src).ok().zip(fs::canonicalize(&path).ok()).is_some_and(|(a,b)| a == b) { self.message = "Already saved at that location.".into(); return; } self.message = match fs::copy(src, &path) { Ok(_) => format!("Saved {}", path.display()), Err(e) => e.to_string() }; } }
    }
}
fn picker(ui: &mut egui::Ui, label: &str, value: &mut String, ext: &str) {
    ui.label(label); ui.horizontal(|ui| { let width = (ui.available_width()-82.0).max(50.0); ui.add_sized([width, 24.0], egui::TextEdit::singleline(value)); if ui.button("Browse").clicked() { if let Some(path) = rfd::FileDialog::new().add_filter(label, &[ext]).pick_file() { *value = path.to_string_lossy().into_owned(); } } });
}
fn slider(ui: &mut egui::Ui, label: &str, control: impl egui::Widget) { ui.label(label); ui.add(control); ui.end_row(); }
fn waveform(ui: &mut egui::Ui, take: &Take) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 106.0), egui::Sense::hover());
    let painter = ui.painter(); painter.rect_filled(rect, 4.0, Color32::from_rgb(11, 13, 15));
    let center = rect.center().y; let width = rect.width()/take.peaks.len() as f32;
    for (i, peak) in take.peaks.iter().enumerate() { let x = rect.left()+(i as f32+0.5)*width; let height = (peak*rect.height()*0.44).max(0.5); painter.line_segment([egui::pos2(x,center-height),egui::pos2(x,center+height)], Stroke::new(width.min(2.0), ACCENT)); }
}
impl eframe::App for App {
    fn save(&mut self, storage: &mut dyn eframe::Storage) { eframe::set_value(storage, "settings", &self.settings); }
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        self.poll(); self.poll_setup(); if self.setup.is_some() || self.job.is_some() || self.player.as_ref().is_some_and(|p| !p.sink.empty() && !p.sink.is_paused()) { ctx.request_repaint_after(Duration::from_millis(100)); }
        let busy = self.job.is_some() || self.setup.is_some();
        egui::TopBottomPanel::top("top").show(ctx, |ui| { ui.add_space(5.0); ui.horizontal(|ui| { ui.heading(RichText::new("Phonthera").size(22.0).color(ACCENT)); ui.separator(); ui.label("VoxCPM2"); ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| { ui.label(if self.setup.is_some() { "Downloading models" } else if busy { "Generating locally" } else { "Local inference" }); }); }); ui.add_space(5.0); });
        egui::SidePanel::right("settings").resizable(true).default_width(300.0).min_width(260.0).show(ctx, |ui| { egui::ScrollArea::vertical().show(ui, |ui| { ui.heading("Generation"); ui.add_enabled_ui(!busy, |ui| {
            egui::Grid::new("parameters").num_columns(2).show(ui, |ui| {
                slider(ui,"Diffusion steps",egui::DragValue::new(&mut self.settings.steps).range(4..=30));
                slider(ui,"CFG",egui::DragValue::new(&mut self.settings.cfg).range(1.0..=3.0).speed(0.05));
                slider(ui,"Max tokens (0 = auto)",egui::DragValue::new(&mut self.settings.max_steps).range(0..=2000));
                slider(ui,"Random seed",egui::Checkbox::without_text(&mut self.settings.random_seed));
                ui.label("Seed"); ui.add_enabled(!self.settings.random_seed,egui::DragValue::new(&mut self.settings.seed).range(0..=i32::MAX as u32)); ui.end_row();
            }); ui.separator(); ui.heading("Engine"); ui.radio_value(&mut self.settings.cpu,false,"GPU offload"); ui.radio_value(&mut self.settings.cpu,true,"CPU only"); 
            picker(ui,"CLI executable", &mut self.settings.engine,"exe"); picker(ui,"VoxCPM2 GGUF", &mut self.settings.base,"gguf");
            ui.hyperlink_to("Backend setup", "https://github.com/alexturkey/voxcpm2-turkce-ses-tasarimi/releases/tag/v0.3.2"); ui.hyperlink_to("Model weights", "https://huggingface.co/audio-cpp/audio.cpp-gguf");
        }); }); });
        egui::CentralPanel::default().show(ctx, |ui| { egui::ScrollArea::vertical().show(ui, |ui| {
            ui.heading("Narration"); ui.add_enabled_ui(!busy, |ui| {
                ui.add(egui::TextEdit::multiline(&mut self.settings.text).desired_width(f32::INFINITY).desired_rows(8).hint_text("Text to synthesize"));
                ui.horizontal(|ui| { ui.heading("Voice design"); ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| { if ui.small_button("AnimeHub preset").clicked() { self.settings.text = SCRIPT.into(); self.settings.voice = VOICE.into(); self.settings.reference.clear(); self.settings.reference_text.clear(); } }); });
                ui.add(egui::TextEdit::multiline(&mut self.settings.voice).desired_width(f32::INFINITY).desired_rows(4).hint_text("Describe the voice and delivery in natural language"));
                ui.collapsing("Reference audio (optional)", |ui| { picker(ui,"Reference WAV",&mut self.settings.reference,"wav"); ui.label("Reference transcript"); ui.add(egui::TextEdit::multiline(&mut self.settings.reference_text).desired_width(f32::INFINITY).desired_rows(2)); if ui.small_button("Clear reference").clicked() { self.settings.reference.clear(); self.settings.reference_text.clear(); } });
            });
            ui.horizontal(|ui| { if self.setup.is_some() { ui.spinner(); ui.label("Downloading local assets"); } else if !busy && self.setup_needed() && Path::new("setup.ps1").is_file() { if ui.button("Download engine and models").clicked() { self.start_setup(); } } else if busy { ui.spinner(); ui.label(format!("{:.1}s elapsed", self.job.as_ref().unwrap().started.elapsed().as_secs_f32())); if ui.add_enabled(!self.cancelling,egui::Button::new(if self.cancelling {"Cancelling"} else {"Cancel"})).clicked() { let _ = self.job.as_ref().unwrap().cancel.send(()); self.cancelling = true; } } else { if ui.add(egui::Button::new(RichText::new("Generate speech").color(Color32::from_rgb(10,25,20)).strong()).fill(ACCENT)).clicked() { self.generate(); } } ui.label(format!("{} characters", self.settings.text.chars().count())); });
            if !self.message.is_empty() { ui.label(&self.message); }
            ui.separator(); ui.heading("Takes");
            if self.takes.is_empty() { ui.weak("Generated audio will appear here."); } else {
                egui::ComboBox::from_id_salt("take_select").selected_text(self.selected.map(|i| format!("Take {} · {:.1}s",i+1,self.takes[i].duration)).unwrap_or_default()).show_ui(ui, |ui| { for (i,t) in self.takes.iter().enumerate() { if ui.selectable_value(&mut self.selected,Some(i),format!("Take {} · {:.1}s · seed {}",i+1,t.duration,t.seed)).changed() { self.player = None; } } });
                if let Some(i) = self.selected { let take = &self.takes[i]; waveform(ui,take); ui.label(format!("{:.2}s audio · {} Hz · {:.1}s generation · seed {}",take.duration,take.sample_rate,take.elapsed,take.seed)); ui.horizontal(|ui| { let playing = self.player.as_ref().is_some_and(|p| !p.sink.empty() && !p.sink.is_paused()); if ui.button(if playing {"Pause"} else {"Play"}).clicked() { self.play(); } if ui.button("Stop").clicked() { self.player = None; } if ui.button("Export WAV").clicked() { self.export(); } if ui.button("Use seed").clicked() { self.settings.seed = self.takes[i].seed; self.settings.random_seed = false; } }); }
            }
            ui.separator(); ui.checkbox(&mut self.log_open,"Engine log"); if self.log_open { egui::ScrollArea::vertical().id_salt("log").max_height(200.0).stick_to_bottom(true).show(ui,|ui| { ui.add(egui::Label::new(RichText::new(self.logs.join("\n")).monospace().size(11.0)).wrap()); }); }
        }); });
    }
}
fn main() -> eframe::Result<()> {
    if let Ok(exe) = std::env::current_exe() { if let Some(dir) = exe.parent() { if dir.join("setup.ps1").is_file() || (dir.join("models").is_dir() && dir.join("backend").is_dir()) { let _ = std::env::set_current_dir(dir); } } }
    let options = eframe::NativeOptions { viewport: egui::ViewportBuilder::default().with_inner_size([1050.0,790.0]).with_min_inner_size([760.0,580.0]), ..Default::default() };
    eframe::run_native("Phonthera",options,Box::new(|cc| Ok(Box::new(App::new(cc)))))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn native_prompt() { let mut s=Settings::default(); s.voice="Dry sarcasm".into(); s.text="Hello.".into(); assert_eq!(s.prompt(),"(Dry sarcasm)Hello."); s.voice.clear(); assert_eq!(s.prompt(),"Hello."); }
    #[test] fn native_cli_arguments() { let mut s=Settings::default(); s.cpu=true; let args=s.args(Path::new("work")); assert!(args.windows(2).any(|a| a[0]=="--backend" && a[1]=="cpu")); assert!(args.windows(2).any(|a| a[0]=="--model" && a[1]==s.base)); assert!(args.contains(&"--request-sequence".into())); }
    #[test] fn design_request() { let s=Settings::default(); let r=s.request(123); assert_eq!(r["requests"][0]["seed"],123); assert_eq!(r["requests"][0]["num_inference_steps"],16); assert!(r["requests"][0]["text"].as_str().unwrap().starts_with('(')); }
    #[test] fn clone_request() { let mut s=Settings::default(); s.reference="ref.wav".into(); s.reference_text="Reference words.".into(); let r=s.request(42); assert_eq!(r["requests"][0]["audio"],"ref.wav"); assert_eq!(r["requests"][0]["voice_ref"],"ref.wav"); assert_eq!(r["requests"][0]["reference_text"],"Reference words."); }
}
