#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod avatar;
use eframe::egui::{self, Color32, RichText, Stroke, Vec2};
use rodio::{Decoder, OutputStream, Sink};
use serde::{Deserialize, Serialize};
use std::{fs::{self, File}, io::{BufRead, BufReader}, path::{Path, PathBuf}, process::{Child, Command, Stdio}, sync::{Arc, atomic::{AtomicBool, AtomicUsize, Ordering}, mpsc::{self, Receiver, SyncSender}}, thread, time::{Duration, Instant, SystemTime, UNIX_EPOCH}};
#[cfg(windows)]
use std::os::windows::process::CommandExt;

const SCRIPT: &str = "Anime fans when you ask them for recommendations:\n\nAttack on Titan.\nOne Piece.\nDemon Slayer.\nJujutsu Kaisen.\n\nPlease stop recommending anime to people.";
const LEGACY_VOICE: &str = "Young American woman in her early twenties, slightly husky mid-low voice, natural conversational delivery, subtle vocal fry, dry sarcasm and restrained irritation, increasingly unimpressed, deadpan punchline, casual smartphone narration.";
const PREVIOUS_VOICE: &str = "Native American English woman in her twenties with a slightly husky mid-low voice. Natural conversational pace, dry sarcasm and a deadpan delivery. Clear studio recording, no background noise.";
const LAST_VOICE: &str = "American English-speaking woman in her twenties with a slightly husky mid-low voice.";
const LAST_DESIGN: &str = "Young adult woman, conversational American English, warm clear mid-register speaking voice.";
const CASUAL_VOICE: &str = "Young adult woman, American English, ordinary conversational speech.";
const VOICE: &str = "American woman in her early twenties, clear mid-low register, slightly husky and lightly creaky at phrase endings, natural close-mic conversational voice.";
const AUDITION_TEXT: &str = "Okay, seriously? I mean, come on. You really think that is the best recommendation? Look, I get why people like it. But there are so many other shows out there, and nobody ever talks about them.";
const AUDITION_COUNT: usize = 4;
const VOICE_PRESETS: &[(&str, &str)] = &[
    ("TikTok ragebait", VOICE),
    ("Casual", CASUAL_VOICE),
    ("Bright", "Young adult woman with a bright, light American English speaking voice."),
    ("Relaxed", "Adult woman with a soft, relaxed mid-register American English speaking voice."),
    ("Confident", "Adult woman with a clear, confident, naturally resonant American English speaking voice."),
    ("Low and mellow", "Adult woman with a mellow lower-register American English speaking voice."),
];
const LAST_DELIVERY: &str = "Animated conversational sarcasm, playful mockery escalating to audible exasperation, expressive pitch and stress, natural audible breaths and a pointed final punchline.";
const LAST_ACTING: &str = "Casually teasing a friend, with spontaneous conversational intonation, relaxed connected speech and a genuinely exasperated final sentence. Not a presenter or announcer.";
const CASUAL_DELIVERY: &str = "Informal, mildly amused, speaking to a friend.";
const EXPRESSIVE: &str = "Off-the-cuff TikTok commentary, brisk and conversational, teasing disbelief, dry sarcasm, clipped emphatic list items, mounting exasperation, sharp deadpan finish. Natural uneven rhythm and clear articulation.";
const LAST_SCRIPT: &str = "Anime fans when you ask them for recommendations:\n\nAttack on Titan. One Piece. Demon Slayer. Jujutsu Kaisen.\n\n[sigh] Please stop recommending anime to people.";
const EXPRESSIVE_SCRIPT: &str = SCRIPT;
const DELIVERY_PRESETS: &[(&str, &str)] = &[
    ("Natural", "Spontaneous conversational delivery with natural pitch variation, expressive stress and audible breaths."),
    ("TikTok ragebait", EXPRESSIVE),
    ("Sarcastic", "Dry, conversational sarcasm with subtle disbelief and a pointed punchline."),
    ("Casual", CASUAL_DELIVERY),
    ("Amused", "Playfully amused, smiling voice with lively pitch and light laughter."),
    ("Excited", "Excited and enthusiastic, energetic pace, wide pitch variation and emphatic stress."),
    ("Angry", "Frustrated and angry, sharp emphasis and forceful delivery."),
    ("Sad", "Sad and subdued, slow vulnerable delivery with breathy tremors."),
    ("Anxious", "Nervous, slightly shaky and hesitant, quick uneven breaths."),
    ("Whisper", "Soft intimate whisper with audible breath and gentle pacing."),
    ("Deadpan", "Dry, understated delivery with restrained emotion and deliberate timing."),
];
const VOCAL_TAGS: &[(&str, &str, &str)] = &[
    ("Sigh", "[sigh]", "Experimental sigh cue; prolonged near-silent pauses are shortened automatically"),
    ("Laugh", "[laughing]", "Experimental laughter cue"),
    ("Hesitate", "[Uhm]", "Experimental hesitation cue"),
    ("Shush", "[Shh]", "Experimental shushing cue"),
    ("Surprise", "[Surprise-wa]", "Experimental surprise vocalization"),
    ("Annoyed", "[Dissatisfaction-hnn]", "Experimental dissatisfied vocalization"),
    ("Question", "[Question-oh]", "Experimental questioning vocalization"),
    ("Breath", "[breath]", "Experimental: explicit breath cue; may be ignored or spoken by this model"),
];
const TEXT_CHUNK_SIZE: u32 = 2048;
const SAMPLE_RATE: u32 = 48000;
const HISTORY_LIMIT: usize = 100;

fn playback_volume(value: f32) -> f32 {
    if value.is_finite() { value.clamp(0.0, 1.0) } else { 1.0 }
}

fn absolute_path(path: &str) -> Result<String, String> {
    std::path::absolute(path).map_err(|e| format!("Could not resolve path {path}: {e}"))?
        .into_os_string().into_string().map_err(|_| "The engine requires a Unicode file path.".into())
}

fn validate_reference(path: &Path) -> Result<(), String> {
    let reader = hound::WavReader::open(path).map_err(|e| format!("Invalid reference WAV: {e}"))?;
    let spec = reader.spec();
    if spec.sample_rate == 0 || spec.channels == 0 || reader.duration() == 0 {
        return Err("Reference WAV contains no audio.".into());
    }
    // The pinned engine is configured with a 576000-sample, 16 kHz encoder buffer.
    if u64::from(reader.duration()) > u64::from(spec.sample_rate) * 36 {
        return Err("Reference WAV exceeds the engine's 36-second capacity. Select a shorter clean speech sample.".into());
    }
    Ok(())
}

#[derive(Debug, PartialEq)]
enum ScriptPart { Speech(String), Wait(u32) }

fn parse_script(text: &str) -> Result<Vec<ScriptPart>, String> {
    let mut parts = Vec::new();
    let mut rest = text;
    let mut speech = String::new();
    let mut total_wait = 0_u64;
    while let Some(start) = rest.find('[') {
        speech.push_str(&rest[..start]);
        rest = &rest[start..];
        let Some(end) = rest.find(']') else {
            if rest[1..].trim_start().split_whitespace().next().is_some_and(|s| s.eq_ignore_ascii_case("wait")) {
                return Err("Unclosed wait tag. Use [wait 3s].".into());
            }
            break;
        };
        let tag = rest[1..end].trim();
        let mut words = tag.splitn(2, char::is_whitespace);
        if words.next().is_some_and(|s| s.eq_ignore_ascii_case("wait")) {
            let value = words.next().unwrap_or("").trim().to_ascii_lowercase();
            let seconds = if let Some(ms) = value.strip_suffix("ms") {
                ms.trim().parse::<f64>().ok().map(|n| n / 1000.0)
            } else {
                value.strip_suffix('s').and_then(|n| n.trim().parse::<f64>().ok())
            }.filter(|n| n.is_finite() && *n > 0.0 && *n <= 300.0)
                .ok_or_else(|| format!("Invalid wait [{tag}]. Use 0–300 seconds, e.g. [wait 3s] or [wait 500ms]."))?;
            if !speech.trim().is_empty() { parts.push(ScriptPart::Speech(speech.trim().to_owned())); }
            speech.clear();
            let samples = (seconds * f64::from(SAMPLE_RATE)).round().max(1.0) as u32;
            total_wait += u64::from(samples);
            if total_wait > u64::from(SAMPLE_RATE) * 1800 { return Err("Total waits exceed 30 minutes.".into()); }
            parts.push(ScriptPart::Wait(samples));
        } else {
            speech.push_str(&rest[..=end]);
        }
        rest = &rest[end + 1..];
    }
    speech.push_str(rest);
    if !speech.trim().is_empty() { parts.push(ScriptPart::Speech(speech.trim().to_owned())); }
    if !parts.iter().any(|p| matches!(p, ScriptPart::Speech(_))) {
        return Err("Enter narration text, not only waits.".into());
    }
    Ok(parts)
}

fn audition_seed(seed: u32, index: usize) -> u32 { seed.wrapping_add(index as u32) & 0x7fff_ffff }

fn eos_by_block(log: &str, count: usize, cpu: bool) -> Vec<bool> {
    let mut ok = vec![false; count];
    let mut block = 0;
    let mut decoder_seen = false;
    for line in log.lines() {
        if block < count && line.contains("eos_accepted_at_patch") { ok[block] = true; decoder_seen = false; }
        if line.contains("voxcpm2.toplu_coz.deferred") || (cpu && line.contains("voxcpm2.audiovae_decoder_ms") && !decoder_seen) {
            block += 1; decoder_seen = cpu;
        }
    }
    ok
}

fn speech_id(index: usize) -> String {
    if index == 0 { "speech".into() } else { format!("speech-{index}") }
}
const ACCENT: Color32 = Color32::from_rgb(108, 224, 183);
const BACKGROUND: Color32 = Color32::from_rgb(13, 15, 18);
const PANEL: Color32 = Color32::from_rgb(19, 22, 26);
const SURFACE: Color32 = Color32::from_rgb(26, 30, 35);
const BORDER: Color32 = Color32::from_rgb(42, 48, 55);
const FOREGROUND: Color32 = Color32::from_rgb(230, 234, 239);
const MUTED: Color32 = Color32::from_rgb(145, 155, 167);
const INK: Color32 = Color32::from_rgb(10, 29, 23);
const WARNING: Color32 = Color32::from_rgb(242, 187, 111);

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
struct Settings {
    engine: String, base: String, text: String, voice: String,
    #[serde(default)]
    delivery: String,
    #[serde(default)]
    voice_defaults_migrated: bool,
    reference: String, reference_text: String,
    #[serde(default)]
    continuation: bool,
    cpu: bool, steps: u32, cfg: f32,
    seed: u32, random_seed: bool, max_steps: u32,
    volume: f32,
}
impl Default for Settings {
    fn default() -> Self {
        Self { engine: "backend/audiocpp_cli.exe".into(), base: "models/voxcpm2-q8_0.gguf".into(), text: EXPRESSIVE_SCRIPT.into(), voice: VOICE.into(), delivery: EXPRESSIVE.into(), voice_defaults_migrated: true, reference: String::new(), reference_text: String::new(), continuation: false, cpu: false, steps: 16, cfg: 2.0, seed: 42, random_seed: true, max_steps: 0, volume: 1.0 }
    }
}
impl Settings {
    fn migrate_voice_defaults(&mut self) {
        if !self.voice_defaults_migrated && self.voice == CASUAL_VOICE && self.delivery == CASUAL_DELIVERY {
            self.voice = VOICE.into();
            self.delivery = EXPRESSIVE.into();
        }
        self.voice_defaults_migrated = true;
    }
    fn validate(&self) -> Result<(), String> {
        parse_script(&self.text)?;
        if !(4..=30).contains(&self.steps) || !self.cfg.is_finite() || !(1.0..=3.0).contains(&self.cfg) || self.max_steps > 4096 || self.seed > i32::MAX as u32 {
            return Err("Invalid generation settings. Reset generation settings and try again.".into());
        }
        for (name, path) in [("Inference executable", &self.engine), ("VoxCPM2 GGUF", &self.base)] {
            if !Path::new(path).is_file() { return Err(format!("{name} not found: {path}")); }
        }
        if !self.reference.trim().is_empty() { validate_reference(Path::new(&self.reference))?; }
        if self.continuation && !self.reference.trim().is_empty() && self.reference_text.trim().is_empty() {
            return Err("Continuation cloning requires the exact reference transcript. Switch to expressive cloning to use delivery instructions instead.".into());
        }
        Ok(())
    }
    fn resolve_paths(&mut self) -> Result<(), String> {
        self.engine = absolute_path(&self.engine)?;
        self.base = absolute_path(&self.base)?;
        if !self.reference.trim().is_empty() { self.reference = absolute_path(&self.reference)?; }
        Ok(())
    }
    #[cfg(test)]
    fn prompt(&self) -> String { self.prompt_for(&self.text) }
    fn continuation_active(&self) -> bool {
        self.continuation && !self.reference.trim().is_empty()
    }
    fn prompt_for(&self, speech: &str) -> String {
        let text = speech.split_whitespace().collect::<Vec<_>>().join(" ");
        // The official VoxCPM2 demo disables style instructions in continuation mode.
        if self.continuation_active() { return text; }
        let voice = if self.reference.trim().is_empty() { self.voice.as_str() } else { "" };
        let control = [voice, self.delivery.as_str()].into_iter()
            .map(|s| s.replace(['(', ')', '（', '）'], " ").split_whitespace().collect::<Vec<_>>().join(" ").replace(" ,", ","))
            .filter(|s| !s.is_empty()).collect::<Vec<_>>().join(", ");
        if control.is_empty() { text } else { format!("({control}){text}") }
    }
    fn backend(&self) -> &'static str {
        if self.cpu { return "cpu"; }
        if fs::read_to_string(Path::new(&self.engine).parent().unwrap_or(Path::new("backend")).join("backend-kind.txt")).is_ok_and(|s| matches!(s.trim(), "vulkan" | "cpu")) { "vulkan" } else { "cuda" }
    }
    #[cfg(test)]
    fn request(&self, seed: u32) -> serde_json::Value { self.request_for(seed, &parse_script(&self.text).unwrap()) }
    fn request_for(&self, seed: u32, parts: &[ScriptPart]) -> serde_json::Value {
        let requests: Vec<_> = parts.iter().filter_map(|part| match part { ScriptPart::Speech(text) => Some(text), ScriptPart::Wait(_) => None }).enumerate().map(|(index, speech)| {
        let text = self.prompt_for(speech);
        let limit = self.token_limit(&text);
        let mut request = serde_json::json!({"id":speech_id(index),"text":text,"seed":seed,"num_inference_steps":self.steps,"guidance_scale":self.cfg,"text_chunk_size":TEXT_CHUNK_SIZE,"max_tokens":limit});
        if !self.reference.trim().is_empty() {
            request["voice_ref"] = serde_json::json!(self.reference);
            if self.continuation_active() {
                request["audio"] = serde_json::json!(self.reference);
                request["reference_text"] = serde_json::json!(self.reference_text.trim());
            }
        }
        request
        }).collect();
        serde_json::json!({"requests":requests})
    }
    fn token_limit(&self, prompt: &str) -> u32 {
        if self.max_steps != 0 { return self.max_steps; }
        // Match the pinned engine distributor: the full conditioned text determines the budget.
        let chars = prompt.chars().count().min(4000);
        (80 + chars * 12 / 10).clamp(160, 4096) as u32
    }
    fn args(&self, work: &Path) -> Vec<String> {
        vec!["--model".into(),self.base.clone(),"--task".into(),"tts".into(),"--backend".into(),self.backend().into(),"--threads".into(),"4".into(),"--request-sequence".into(),work.join("request.json").to_string_lossy().into_owned(),"--session-option".into(),"voxcpm2.audiovae_encoder_sample_capacity=576000".into(),"--out-dir".into(),work.join("out").to_string_lossy().into_owned(),"--batch-manifest-out".into(),work.join("manifest.json").to_string_lossy().into_owned(),"--log".into(),"--log-file".into(),work.join("engine.log").to_string_lossy().into_owned(),"--metrics".into()]
    }
}

struct Take { path: PathBuf, audition: bool, restored: bool, seed: u32, duration: f32, sample_rate: u32, peaks: Vec<f32>, elapsed: f32, eos_diagnostics: Option<PathBuf> }
impl Take {
    #[cfg(test)]
    fn read(path: PathBuf, seed: u32, elapsed: f32) -> Result<Self, String> {
        Self::read_cancellable(path, seed, elapsed, &AtomicBool::new(false))
    }
    fn read_cancellable(path: PathBuf, seed: u32, elapsed: f32, cancelled: &AtomicBool) -> Result<Self, String> {
        check_cancelled(cancelled)?;
        let mut wav = hound::WavReader::open(&path).map_err(|e| format!("Invalid WAV: {e}"))?;
        let spec = wav.spec();
        let samples = wav.len() as usize;
        if samples == 0 || spec.sample_rate != SAMPLE_RATE || spec.channels != 1 { return Err("Expected nonempty 48 kHz mono WAV output.".into()); }
        let width = 320usize; let mut peaks = vec![0.0_f32; width];
        let mut accumulate = |i: usize, v: f32| -> Result<(), String> {
            if i % 8192 == 0 { check_cancelled(cancelled)?; }
            if !v.is_finite() { return Err("Invalid generated audio sample.".into()); }
            let index = (i.saturating_mul(width) / samples).min(width - 1);
            peaks[index] = peaks[index].max(v.abs().min(1.0));
            Ok(())
        };
        match spec.sample_format {
            hound::SampleFormat::Float => for (i, sample) in wav.samples::<f32>().enumerate() { accumulate(i, sample.map_err(|e| e.to_string())?)?; },
            hound::SampleFormat::Int => { let scale = 2.0_f32.powi(i32::from(spec.bits_per_sample) - 1); for (i, sample) in wav.samples::<i32>().enumerate() { accumulate(i, sample.map_err(|e| e.to_string())? as f32 / scale)?; } }
        }
        if !peaks.iter().any(|&peak| peak > 0.0) { return Err("The generated WAV contains only silence.".into()); }
        Ok(Self { path, audition: false, restored: false, seed, duration: samples as f32 / spec.channels as f32 / spec.sample_rate as f32, sample_rate: spec.sample_rate, peaks, elapsed, eos_diagnostics: None })
    }
}

// Existing takes are named by the generator. Ignore arbitrary user files and scratch data.
fn history_identity(path: &Path) -> Option<(u128, u32, Option<usize>)> {
    let name = path.file_name()?.to_str()?.strip_prefix("take-")?.strip_suffix(".wav")?;
    let (stem, audition) = if let Some((stem, index)) = name.split_once(".audition-") {
        let index = index.parse::<usize>().ok()?;
        if index >= AUDITION_COUNT { return None; }
        (stem, Some(index))
    } else { (name, None) };
    let (time, seed) = stem.split_once('-')?;
    let time = time.parse::<u128>().ok()?;
    let seed = seed.parse::<u32>().ok()?;
    if seed > i32::MAX as u32 { return None; }
    Some((time, seed, audition))
}

fn recover_history(directory: &Path, before: u128) -> Vec<Take> {
    let Ok(entries) = fs::read_dir(directory) else { return Vec::new(); };
    let mut candidates: Vec<_> = entries.filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .filter_map(|entry| {
            let path = entry.path();
            let (time, seed, audition) = history_identity(&path)?;
            (time < before).then_some((time, seed, audition, path))
        }).collect();
    candidates.sort_unstable_by_key(|(time, seed, audition, _)| (*time, *seed, *audition));
    let skip = candidates.len().saturating_sub(HISTORY_LIMIT);
    candidates.into_iter().skip(skip).filter_map(|(time, seed, audition, path)| {
        let mut take = Take::read_cancellable(path, audition.map_or(seed, |i| audition_seed(seed, i)), 0.0, &AtomicBool::new(false)).ok()?;
        take.audition = audition.is_some();
        take.restored = true;
        let work = directory.join(format!("take-{time}-{seed}.work"));
        // Older failed or unconfirmed generations leave their work directory on disk.
        if work.is_dir() { take.eos_diagnostics = Some(work); }
        Some(take)
    }).collect()
}

fn check_cancelled(cancelled: &AtomicBool) -> Result<(), String> {
    if cancelled.load(Ordering::Relaxed) { Err("Generation cancelled.".into()) } else { Ok(()) }
}

#[cfg(test)]
fn assemble_speech(parts: &[ScriptPart], work: &Path, output: &Path) -> Result<(), String> {
    assemble_speech_cancellable(parts, work, output, &AtomicBool::new(false))
}

// Only compact very quiet, unusually long pauses in sigh-tagged speech.
// Keep both sides of an interior gap so breaths and articulation are not clipped.
const QUIET_WINDOW: usize = (SAMPLE_RATE / 100) as usize; // 10 ms
const QUIET_PEAK: f32 = 0.0005; // approximately -66 dBFS
const MIN_QUIET_GAP: usize = (SAMPLE_RATE as usize * 650) / 1000;
const KEEP_QUIET_EDGE: usize = (SAMPLE_RATE as usize * 150) / 1000;

fn has_sigh_cue(speech: &str) -> bool {
    speech.split('[').skip(1).any(|part| part.split_once(']')
        .is_some_and(|(tag, _)| tag.trim().eq_ignore_ascii_case("sigh")))
}

fn find_quiet_cuts(
    samples: impl Iterator<Item = Result<f32, String>>,
    cancelled: &AtomicBool,
) -> Result<Vec<std::ops::Range<usize>>, String> {
    let mut cuts = Vec::new();
    let mut quiet_start = None;
    let mut peak = 0.0_f32;
    for (i, sample) in samples.enumerate() {
        if i % 8192 == 0 { check_cancelled(cancelled)?; }
        let sample = sample?;
        if !sample.is_finite() { return Err("Invalid generated audio sample.".into()); }
        peak = peak.max(sample.abs());
        if (i + 1) % QUIET_WINDOW != 0 { continue; }
        let start = i + 1 - QUIET_WINDOW;
        if peak <= QUIET_PEAK {
            quiet_start.get_or_insert(start);
        } else if let Some(quiet) = quiet_start.take() {
            if start - quiet >= MIN_QUIET_GAP {
                let left = if quiet == 0 { 0 } else { quiet + KEEP_QUIET_EDGE };
                let right = start - KEEP_QUIET_EDGE;
                if right > left { cuts.push(left..right); }
            }
        }
        peak = 0.0;
    }
    // Do not shorten trailing silence: only gaps followed by audible audio.
    Ok(cuts)
}

fn sigh_pause_cuts(path: &Path, cancelled: &AtomicBool) -> Result<Vec<std::ops::Range<usize>>, String> {
    let mut reader = hound::WavReader::open(path).map_err(|e| e.to_string())?;
    let spec = reader.spec();
    if spec.channels != 1 || spec.sample_rate != SAMPLE_RATE || reader.len() == 0 {
        return Err("Expected nonempty 48 kHz mono WAV output.".into());
    }
    match spec.sample_format {
        hound::SampleFormat::Float => find_quiet_cuts(reader.samples::<f32>().map(|s| s.map_err(|e| e.to_string())), cancelled),
        hound::SampleFormat::Int => {
            let scale = 2.0_f32.powi(i32::from(spec.bits_per_sample) - 1);
            find_quiet_cuts(reader.samples::<i32>().map(|s| s.map(|v| v as f32 / scale).map_err(|e| e.to_string())), cancelled)
        }
    }
}

fn assemble_speech_cancellable(parts: &[ScriptPart], work: &Path, output: &Path, cancelled: &AtomicBool) -> Result<(), String> {
    check_cancelled(cancelled)?;
    let mut cuts_by_segment = Vec::new();
    for (index, speech) in parts.iter().filter_map(|part| match part {
        ScriptPart::Speech(speech) => Some(speech), ScriptPart::Wait(_) => None,
    }).enumerate() {
        check_cancelled(cancelled)?;
        let cuts = if has_sigh_cue(speech) {
            sigh_pause_cuts(&work.join("out").join(format!("{}.wav", speech_id(index))), cancelled)?
        } else { Vec::new() };
        cuts_by_segment.push(cuts);
    }
    if matches!(parts, [ScriptPart::Speech(_)]) && cuts_by_segment[0].is_empty() {
        // Preserve the exact original WAV when no timing correction is needed.
        return fs::copy(work.join("out/speech.wav"), output).map(|_| ()).map_err(|e| format!("Could not copy speech.wav: {e}"));
    }
    let spec = hound::WavSpec { channels: 1, sample_rate: SAMPLE_RATE, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
    let mut writer = hound::WavWriter::create(output, spec).map_err(|e| e.to_string())?;
    let mut index = 0;
    for part in parts {
        check_cancelled(cancelled)?;
        match part {
            ScriptPart::Wait(samples) => {
                // Buffered integer writer avoids per-sample IO for long pauses.
                let mut remaining = *samples;
                while remaining > 0 {
                    check_cancelled(cancelled)?;
                    let chunk = remaining.min(8192);
                    let mut samples = writer.get_i16_writer(chunk);
                    for _ in 0..chunk { samples.write_sample(0); }
                    samples.flush().map_err(|e| e.to_string())?;
                    remaining -= chunk;
                }
            }
            ScriptPart::Speech(_) => {
                let mut reader = hound::WavReader::open(work.join("out").join(format!("{}.wav", speech_id(index)))).map_err(|e| format!("Missing speech segment {}: {e}", index + 1))?;
                let spec = reader.spec();
                if spec.channels != 1 || spec.sample_rate != SAMPLE_RATE || reader.len() == 0 {
                    return Err(format!("Unexpected audio format in segment {}", index + 1));
                }
                let length = reader.len() as usize;
                let fade = |i: usize| (i.min(length.saturating_sub(1 + i)) as f32 / 240.0).min(1.0);
                let cuts = &cuts_by_segment[index];
                let mut cut_index = 0;
                let mut write = |i: usize, sample: f32| -> Result<(), String> {
                    if i % 8192 == 0 { check_cancelled(cancelled)?; }
                    if !sample.is_finite() { return Err("Invalid generated audio sample.".into()); }
                    while cut_index < cuts.len() && i >= cuts[cut_index].end { cut_index += 1; }
                    if cut_index < cuts.len() && cuts[cut_index].contains(&i) { return Ok(()); }
                    let pcm = (sample.clamp(-1.0, 1.0) * fade(i) * 32767.0).round() as i16;
                    writer.write_sample(pcm).map_err(|e| e.to_string())
                };
                match spec.sample_format {
                    hound::SampleFormat::Float => for (i, sample) in reader.samples::<f32>().enumerate() { write(i, sample.map_err(|e| e.to_string())?)?; },
                    hound::SampleFormat::Int => {
                        let scale = 2.0_f32.powi(i32::from(spec.bits_per_sample) - 1);
                        for (i, sample) in reader.samples::<i32>().enumerate() { write(i, sample.map_err(|e| e.to_string())? as f32 / scale)?; }
                    }
                }
                index += 1;
            }
        }
    }
    writer.finalize().map_err(|e| e.to_string())
}

fn record_eos_status(take: &mut Take, work: &Path, count: usize, cpu: bool) {
    let confirmed = fs::read_to_string(work.join("engine.log"))
        .is_ok_and(|log| if count == 1 { log.contains("eos_accepted_at_patch") } else {
            eos_by_block(&log, count, cpu).into_iter().all(|ok| ok)
        });
    take.eos_diagnostics = (!confirmed).then(|| work.to_path_buf());
}

enum Event { Done(Result<Take, String>), Auditions { takes: Vec<Take>, warning: Option<String> }, Cancelled }
struct Job {
    rx: Receiver<Event>,
    logs: Receiver<String>,
    dropped_logs: Arc<AtomicUsize>,
    cancel: Arc<AtomicBool>,
    processing: Arc<AtomicBool>,
    started: Instant,
    worker: Option<thread::JoinHandle<()>>,
}
impl Drop for Job {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() { let _ = worker.join(); }
    }
}
const CUDA_GRAPH_WARNING: &str = "ggml_cuda_graph_set_enabled: disabling CUDA graphs due to GPU architecture";
const LIVE_LOG_CAPACITY: usize = 512;

fn relay<R: std::io::Read + Send + 'static>(
    reader: R, tx: SyncSender<String>, graph_warning_seen: Arc<AtomicBool>, dropped: Arc<AtomicUsize>,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let mut reader = BufReader::new(reader);
        let mut bytes = Vec::new();
        loop {
            bytes.clear();
            match reader.read_until(b'\n', &mut bytes) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    // Never stop draining an engine pipe just because a line isn't UTF-8.
                    let line = String::from_utf8_lossy(&bytes);
                    let line = line.trim_end_matches(['\r', '\n']);
                    if line.trim() == CUDA_GRAPH_WARNING && graph_warning_seen.swap(true, Ordering::Relaxed) { continue; }
                    match tx.try_send(line.to_owned()) {
                        Ok(()) => {},
                        Err(mpsc::TrySendError::Full(_)) => { dropped.fetch_add(1, Ordering::Relaxed); },
                        Err(mpsc::TrySendError::Disconnected(_)) => {},
                    }
                }
            }
        }
    })
}
fn stop(child: &mut Child) { let _ = child.kill(); let _ = child.wait(); }

fn collect_auditions(work: &Path, output: &Path, seed: u32, elapsed: f32, cpu: bool, cancelled: &AtomicBool) -> Vec<Take> {
    let log = fs::read_to_string(work.join("engine.log")).unwrap_or_default();
    let ok = eos_by_block(&log, AUDITION_COUNT, cpu);
    let mut takes = Vec::new();
    for (i, finished) in ok.into_iter().enumerate() {
        if cancelled.load(Ordering::Relaxed) { break; }
        let path = output.with_extension(format!("audition-{i}.wav"));
        if fs::copy(work.join("out").join(format!("{}.wav", speech_id(i))), &path).is_ok() {
            match Take::read_cancellable(path.clone(), audition_seed(seed, i), elapsed, cancelled) {
                Ok(mut take) => {
                    take.audition = true;
                    if !finished { take.eos_diagnostics = Some(work.to_path_buf()); }
                    takes.push(take);
                },
                Err(_) => { let _ = fs::remove_file(&path); }
            }
        } else {
            let _ = fs::remove_file(&path);
        }
    }
    takes
}

fn launch(settings: Settings, output: PathBuf, seed: u32, audition: bool) -> Job {
    let (tx, rx) = mpsc::channel();
    let (log_tx, logs) = mpsc::sync_channel(LIVE_LOG_CAPACITY);
    let dropped_logs = Arc::new(AtomicUsize::new(0));
    let dropped = Arc::clone(&dropped_logs);
    let cancel = Arc::new(AtomicBool::new(false));
    let cancelled = Arc::clone(&cancel);
    let processing = Arc::new(AtomicBool::new(false));
    let processing_audio = Arc::clone(&processing);
    let started = Instant::now();
    let worker = thread::spawn(move || {
        let work = output.with_extension("work");
        let parts = match parse_script(&settings.text) {
            Ok(parts) => parts,
            Err(e) => { let _ = tx.send(Event::Done(Err(e))); return; }
        };
        let count = parts.iter().filter(|p| matches!(p, ScriptPart::Speech(_))).count();
        let mut request = settings.request_for(seed, &parts);
        if audition {
            let first = request["requests"][0].clone();
            request["requests"] = serde_json::json!((0..AUDITION_COUNT).map(|i| {
                let mut r = first.clone();
                r["id"] = serde_json::json!(speech_id(i));
                r["seed"] = serde_json::json!(audition_seed(seed, i));
                r
            }).collect::<Vec<_>>());
        }
        if let Err(e) = fs::create_dir(&work) {
            let _ = tx.send(Event::Done(Err(format!("Could not create inference workspace: {e}"))));
            return;
        }
        if let Err(e) = fs::write(work.join("request.json"), request.to_string()) {
            let _ = tx.send(Event::Done(Err(format!("Could not write inference request: {e}. Diagnostics: {}", work.display()))));
            return;
        }
        if cancelled.load(Ordering::Relaxed) {
            let _ = fs::remove_dir_all(&work);
            let _ = tx.send(Event::Cancelled);
            return;
        }
        let mut command = Command::new(&settings.engine);
        command.args(settings.args(&work)).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        for (key,value) in [("VOXCPM2_KV_CAPACITY","auto"),("VOXCPM2_AUDIOVAE_CPU","1"),("VOXCPM2_AUDIOVAE_THREADS","6"),("VOXCPM2_AUDIOVAE_GPU_CHUNK",if settings.backend()=="vulkan" {"5"} else {"10"}),("VOXCPM2_TOPLU_COZ","1"),("VOXCPM2_PROBE_EOS_CONFIRMATIONS","2"),("VOXCPM2_PROBE_POSITION_CONSENSUS","8"),("VOXCPM2_PROBE_ACOUSTIC_RESCUE","1"),("VOXCPM2_PROBE_HOLD_UNTIL","0"),("VOXCPM2_PROBE_DISABLE_EOS","0"),("VOXCPM2_PROBE_FULL_TRACE","0")] { command.env(key,value); }
        command.env("VOXCPM2_PROBE_PCM_DIR",&work).env("VOXCPM2_PROMPT_CACHE_DIR",work.join("cache"));
        #[cfg(windows)] command.creation_flags(0x08000000);
        let mut child = match command.spawn() {
            Ok(c) => c,
            Err(e) => {
                let _ = tx.send(Event::Done(Err(format!("Could not start inference: {e}. Diagnostics: {}", work.display()))));
                return;
            }
        };
        let seen = Arc::new(AtomicBool::new(false));
        let stdout = relay(child.stdout.take().unwrap(), log_tx.clone(), Arc::clone(&seen), Arc::clone(&dropped));
        let stderr = relay(child.stderr.take().unwrap(), log_tx, seen, dropped);
        let status = loop {
            if cancelled.load(Ordering::Relaxed) { stop(&mut child); break Err("Generation cancelled.".into()); }
            match child.try_wait() {
                Ok(Some(status)) if status.success() => break Ok(()),
                Ok(Some(status)) => break Err(format!("Inference exited with {status}. See the engine log.")),
                Ok(None) => thread::sleep(Duration::from_millis(80)),
                Err(e) => { stop(&mut child); break Err(e.to_string()); }
            }
        };
        let _ = stdout.join();
        let _ = stderr.join();
        processing_audio.store(true, Ordering::Relaxed);
        let event = if cancelled.load(Ordering::Relaxed) {
            Event::Cancelled
        } else if audition {
            let mut takes = collect_auditions(&work, &output, seed, started.elapsed().as_secs_f32(), settings.backend() == "cpu", &cancelled);
            if cancelled.load(Ordering::Relaxed) {
                for take in takes { let _ = fs::remove_file(take.path); }
                Event::Cancelled
            } else if takes.is_empty() {
                Event::Done(Err(status.err().unwrap_or_else(|| "No valid audition audio was produced.".into())))
            } else {
                let warning = if let Err(e) = status {
                    for take in &mut takes { take.eos_diagnostics = Some(work.clone()); }
                    Some(format!("{e} Recovered available auditions. Diagnostics: {}", work.display()))
                } else if takes.len() != AUDITION_COUNT || takes.iter().any(|t| t.eos_diagnostics.is_some()) {
                    Some(format!("Check audition endings and missing samples. Diagnostics: {}", work.display()))
                } else {
                    let _ = fs::remove_dir_all(&work);
                    None
                };
                Event::Auditions { takes, warning }
            }
        } else if let Err(e) = status {
            Event::Done(Err(e))
        } else {
            let result = assemble_speech_cancellable(&parts, &work, &output, &cancelled)
                .and_then(|_| Take::read_cancellable(output.clone(), seed, started.elapsed().as_secs_f32(), &cancelled));
            if cancelled.load(Ordering::Relaxed) {
                Event::Cancelled
            } else {
                Event::Done(result.map(|mut take| {
                    record_eos_status(&mut take, &work, count, settings.backend() == "cpu");
                    if take.eos_diagnostics.is_none() { let _ = fs::remove_dir_all(&work); }
                    take
                }))
            }
        };
        let event = match event {
            Event::Cancelled => { let _ = fs::remove_file(&output); let _ = fs::remove_dir_all(&work); Event::Cancelled },
            Event::Done(Err(e)) => { let _ = fs::remove_file(&output); Event::Done(Err(format!("{e} Diagnostics retained at {}", work.display()))) },
            other => other,
        };
        let _ = tx.send(event);
    });
    Job { rx, logs, dropped_logs, cancel, processing, started, worker: Some(worker) }
}

struct Player { sink: Sink, _stream: OutputStream }
impl Player {
    fn open(path: &Path, volume: f32) -> Result<Self, String> {
        let (stream, handle) = OutputStream::try_default().map_err(|e| e.to_string())?;
        let sink = Sink::try_new(&handle).map_err(|e| e.to_string())?;
        let decoder = Decoder::new(BufReader::new(File::open(path).map_err(|e| e.to_string())?)).map_err(|e| e.to_string())?;
        sink.set_volume(playback_volume(volume));
        sink.append(decoder); Ok(Self { sink, _stream: stream })
    }
}

struct App { avatar: avatar::AvatarState, avatar_tab: bool, settings: Settings, setup: Option<Child>, job: Option<Job>, history: Option<Receiver<Vec<Take>>>, takes: Vec<Take>, selected: Option<usize>, player: Option<Player>, logs: Vec<String>, message: String, cancelling: bool, log_open: bool, wait_seconds: f32 }
impl App {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let mut style = (*cc.egui_ctx.style()).clone();
        style.visuals = egui::Visuals::dark();
        style.visuals.panel_fill = BACKGROUND;
        style.visuals.window_fill = PANEL;
        style.visuals.extreme_bg_color = BACKGROUND;
        style.visuals.faint_bg_color = SURFACE;
        style.visuals.code_bg_color = BACKGROUND;
        style.visuals.override_text_color = Some(FOREGROUND);
        style.visuals.hyperlink_color = ACCENT;
        style.visuals.selection.bg_fill = Color32::from_rgb(37, 78, 65);
        style.visuals.selection.stroke = Stroke::new(1.0_f32, ACCENT);
        style.visuals.text_cursor.stroke = Stroke::new(2.5_f32, ACCENT);
        style.visuals.text_cursor.blink = false;
        for widget in [&mut style.visuals.widgets.inactive, &mut style.visuals.widgets.hovered, &mut style.visuals.widgets.active, &mut style.visuals.widgets.open] {
            widget.bg_fill = SURFACE;
            widget.weak_bg_fill = SURFACE;
            widget.bg_stroke = Stroke::new(1.0_f32, BORDER);
            widget.fg_stroke = Stroke::new(1.0_f32, FOREGROUND);
        }
        style.visuals.widgets.hovered.bg_fill = Color32::from_rgb(35, 42, 48);
        style.visuals.widgets.hovered.weak_bg_fill = Color32::from_rgb(35, 42, 48);
        style.visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, MUTED);
        style.visuals.widgets.active.bg_fill = Color32::from_rgb(37, 78, 65);
        style.visuals.widgets.active.weak_bg_fill = Color32::from_rgb(37, 78, 65);
        style.visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, ACCENT);
        style.visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, BORDER);
        style.visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, MUTED);
        style.spacing.item_spacing = Vec2::new(10.0, 10.0);
        style.spacing.button_padding = Vec2::new(12.0, 7.0);
        style.spacing.interact_size = Vec2::new(40.0, 30.0);
        style.text_styles.insert(egui::TextStyle::Body, egui::FontId::proportional(15.0));
        style.text_styles.insert(egui::TextStyle::Button, egui::FontId::proportional(14.0));
        style.text_styles.insert(egui::TextStyle::Small, egui::FontId::proportional(12.0));
        style.text_styles.insert(egui::TextStyle::Heading, egui::FontId::proportional(20.0));
        cc.egui_ctx.set_style(style);
        let saved: Option<Settings> = cc.storage.and_then(|s| eframe::get_value(s, "settings"));
        let first_launch = saved.is_none();
        let mut settings = saved.unwrap_or_default();
        if settings.voice == LAST_DESIGN || settings.voice == LAST_VOICE || settings.voice == LEGACY_VOICE || settings.voice == PREVIOUS_VOICE {
            settings.voice = VOICE.into();
            if settings.delivery.is_empty() || settings.delivery == LAST_DELIVERY || settings.delivery == LAST_ACTING { settings.delivery = EXPRESSIVE.into(); }
            if settings.text == LAST_SCRIPT { settings.text = EXPRESSIVE_SCRIPT.into(); }
        }
        settings.migrate_voice_defaults();
        if settings.engine == "backend/voxcpm2-cli.exe" { settings.engine = Settings::default().engine; }
        if settings.base == "models/VoxCPM2-BaseLM-Q8_0.gguf" { settings.base = Settings::default().base; }
        if first_launch && fs::read_to_string("backend/backend-kind.txt").is_ok_and(|s| s.trim() == "cpu") { settings.cpu = true; }
        settings.volume = playback_volume(settings.volume);
        let (tx, history) = mpsc::channel();
        let startup_time = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
        thread::spawn(move || {
            let directory = std::path::absolute("takes").unwrap_or_else(|_| PathBuf::from("takes"));
            let _ = tx.send(recover_history(&directory, startup_time));
        });
        let avatar_settings = cc.storage.and_then(|s| eframe::get_value(s, "avatar_settings")).unwrap_or_default();
        Self { avatar: avatar::AvatarState::new(avatar_settings), avatar_tab: false, settings, setup: None, job: None, history: Some(history), takes: vec![], selected: None, player: None, logs: vec![], message: String::new(), cancelling: false, log_open: false, wait_seconds: 3.0 }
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
    fn generate(&mut self) { self.start_generation(false); }
    fn start_generation(&mut self, audition: bool) {
        if self.job.is_some() || self.setup.is_some() || self.avatar.busy() { return; }
        let mut settings = self.settings.clone();
        if audition { settings.text = AUDITION_TEXT.into(); settings.reference.clear(); settings.reference_text.clear(); settings.continuation = false; }
        if let Err(e) = settings.validate() { self.message = e; return; }
        // Resolve every engine input and workspace path against the app directory.
        if let Err(e) = settings.resolve_paths() { self.message = e; return; }
        let output_dir = match std::path::absolute("takes") {
            Ok(path) => path,
            Err(e) => { self.message = format!("Could not resolve takes directory: {e}"); return; }
        };
        if let Err(e) = fs::create_dir_all(&output_dir) { self.message = e.to_string(); return; }
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
        let seed = if audition || self.settings.random_seed { (now as u32) & 0x7fff_ffff } else { self.settings.seed };
        let output = output_dir.join(format!("take-{now}-{seed}.wav"));
        self.logs.clear(); self.message.clear(); self.cancelling = false;
        self.job = Some(launch(settings, output, seed, audition));
    }
    fn poll_history(&mut self) {
        let Some(history) = &self.history else { return; };
        match history.try_recv() {
            Ok(mut takes) => {
                // A generation could finish before the background scan. Keep the live take.
                takes.retain(|old| !self.takes.iter().any(|current| current.path == old.path));
                let count = takes.len();
                self.takes.splice(..0, takes);
                self.selected = self.selected.map(|i| i + count)
                    .or_else(|| self.takes.len().checked_sub(1));
                self.history = None;
            },
            Err(mpsc::TryRecvError::Disconnected) => { self.history = None; },
            Err(mpsc::TryRecvError::Empty) => {},
        }
    }
    fn poll(&mut self) {
        let Some(job) = &self.job else { return; };
        // Drain only a bounded queue each frame; terminal events use their own channel.
        self.logs.extend(job.logs.try_iter().take(LIVE_LOG_CAPACITY));
        let dropped = job.dropped_logs.swap(0, Ordering::Relaxed);
        if dropped > 0 { self.logs.push(format!("[{dropped} live log lines omitted; see raw engine diagnostics if retained]")); }
        if self.logs.len() > 2000 { self.logs.drain(..self.logs.len() - 2000); }
        let mut finished = false;
        match job.rx.try_recv() {
            Ok(Event::Done(result)) => { finished = true; match result { Ok(take) => { self.message = if let Some(work) = &take.eos_diagnostics { format!("Audio generated; ending not verified. Preview before export. Diagnostics: {}", work.display()) } else { "Generation complete.".into() }; self.takes.push(take); self.selected = Some(self.takes.len()-1); self.player = None; }, Err(e) => { self.message = e; self.log_open = true; } } },
            Ok(Event::Auditions { takes, warning }) => {
                finished = true;
                let count = takes.len();
                self.takes.extend(takes);
                self.selected = Some(self.takes.len()-1);
                self.player = None;
                self.message = if let Some(warning) = warning {
                    format!("{count}/{AUDITION_COUNT} auditions available. {warning}")
                } else { format!("{count} voice auditions complete. Select a voice and lock it.") };
            },
            Ok(Event::Cancelled) => { finished = true; self.message = "Generation cancelled.".into(); },
            Err(mpsc::TryRecvError::Empty) => {},
            Err(mpsc::TryRecvError::Disconnected) => { finished = true; self.message = "Inference worker terminated unexpectedly.".into(); }
        }
        if finished {
            // The worker may have queued its final logs after the first drain.
            self.logs.extend(job.logs.try_iter().take(LIVE_LOG_CAPACITY));
            let dropped = job.dropped_logs.swap(0, Ordering::Relaxed);
            if dropped > 0 { self.logs.push(format!("[{dropped} live log lines omitted]")); }
            if self.logs.len() > 2000 { self.logs.drain(..self.logs.len() - 2000); }
            self.job = None;
            self.cancelling = false;
        }
    }
    fn play(&mut self) {
        if let Some(p) = &self.player { if !p.sink.empty() { if p.sink.is_paused() { p.sink.play(); } else { p.sink.pause(); } return; } }
        if let Some(i) = self.selected { match Player::open(&self.takes[i].path, self.settings.volume) { Ok(p) => self.player = Some(p), Err(e) => self.message = e } }
    }
    fn export(&mut self) {
        if let Some(i) = self.selected { if let Some(path) = rfd::FileDialog::new().add_filter("WAV audio", &["wav"]).set_file_name("narration.wav").save_file() { let src = &self.takes[i].path; if fs::canonicalize(src).ok().zip(fs::canonicalize(&path).ok()).is_some_and(|(a,b)| a == b) { self.message = "Already saved at that location.".into(); return; } self.message = match fs::copy(src, &path) { Ok(_) => format!("Saved {}", path.display()), Err(e) => e.to_string() }; } }
    }
}
fn panel(fill: Color32, padding: i8) -> egui::Frame {
    egui::Frame::default()
        .fill(fill)
        .inner_margin(egui::Margin::same(padding))
}

fn muted(ui: &mut egui::Ui, value: impl Into<String>) {
    ui.label(RichText::new(value.into()).size(12.0).color(MUTED));
}

fn section(ui: &mut egui::Ui, name: &str) {
    ui.label(RichText::new(name).size(18.0).strong());
}

fn primary(text: &str) -> egui::Button<'_> {
    egui::Button::new(RichText::new(text).strong().color(INK))
        .fill(ACCENT)
        .stroke(Stroke::NONE)
        .min_size(Vec2::new(154.0, 36.0))
}

fn picker(ui: &mut egui::Ui, label: &str, value: &mut String, ext: &str) {
    muted(ui, label);
    ui.horizontal(|ui| {
        let width = (ui.available_width() - 84.0).max(45.0);
        ui.add_sized([width, 30.0], egui::TextEdit::singleline(value));
        if ui.button("Browse").clicked() {
            if let Some(path) = rfd::FileDialog::new().add_filter(label, &[ext]).pick_file() {
                *value = path.to_string_lossy().into_owned();
            }
        }
    });
}

fn editor(ui: &mut egui::Ui, value: &mut String, rows: usize, hint: &str) {
    ui.add(
        egui::TextEdit::multiline(value)
            .desired_width(f32::INFINITY)
            .desired_rows(rows)
            .font(egui::TextStyle::Body)
            .hint_text(hint),
    );
}

fn insert_vocal_tag(text: &mut String, character: usize, tag: &str) -> usize {
    let byte = text.char_indices().nth(character).map(|(i, _)| i).unwrap_or(text.len());
    let before = text[..byte].chars().next_back().is_some_and(|c| !c.is_whitespace());
    let after = text[byte..].chars().next().is_some_and(|c| !c.is_whitespace());
    let insertion = format!("{}{tag}{}", if before { " " } else { "" }, if after || byte == text.len() { " " } else { "" });
    text.insert_str(byte, &insertion);
    text[..byte + insertion.len()].chars().count()
}

fn narration_editor(ui: &mut egui::Ui, text: &mut String, wait_seconds: &mut f32) {
    let mut output = egui::TextEdit::multiline(text)
        .id_salt("narration_text")
        .desired_width(f32::INFINITY)
        .desired_rows(7)
        .font(egui::TextStyle::Body)
        .hint_text("Enter the text to speak")
        .show(ui);
    let mut selected_tag = None;
    ui.horizontal_wrapped(|ui| {
        for &(name, tag, tooltip) in VOCAL_TAGS {
            if ui.small_button(name).on_hover_text(tooltip).clicked() {
                selected_tag = Some(tag.to_owned());
            }
        }
        ui.separator();
        ui.add(egui::DragValue::new(wait_seconds).range(0.01..=300.0).speed(0.1).suffix("s").max_decimals(3));
        if ui.small_button("Insert wait").on_hover_text("Insert exact silence at the caret").clicked() {
            selected_tag = Some(format!("[wait {}s]", *wait_seconds));
        }
    });
    if let Some(tag) = selected_tag {
        let index = output.state.cursor.char_range().map(|r| r.primary.index).unwrap_or_else(|| text.chars().count());
        let next = insert_vocal_tag(text, index, &tag);
        let cursor = egui::text::CCursor::new(next);
        output.state.cursor.set_char_range(Some(egui::text::CCursorRange::two(cursor, cursor)));
        output.response.request_focus();
        output.state.store(ui.ctx(), output.response.id);
    }
}

fn clock(seconds: f32) -> String {
    let seconds = seconds.max(0.0) as u64;
    format!("{:02}:{:02}", seconds / 60, seconds % 60)
}

fn waveform(ui: &mut egui::Ui, take: Option<&Take>, progress: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 112.0), egui::Sense::hover());
    let p = ui.painter_at(rect);
    p.rect_filled(rect, 4.0, BACKGROUND);
    let plot = rect.shrink2(Vec2::new(12.0, 13.0));
    let y = plot.center().y;
    for i in 0..=4 {
        let x = plot.left() + plot.width() * i as f32 / 4.0;
        p.line_segment([egui::pos2(x, plot.top()), egui::pos2(x, plot.bottom())], Stroke::new(1.0_f32, BORDER));
    }
    p.line_segment([egui::pos2(plot.left(), y), egui::pos2(plot.right(), y)], Stroke::new(1.0_f32, BORDER));
    if let Some(take) = take {
        let step = plot.width() / take.peaks.len() as f32;
        for (i, peak) in take.peaks.iter().enumerate() {
            let x = plot.left() + (i as f32 + 0.5) * step;
            let height = (peak * plot.height() * 0.47).max(0.5);
            let color = if i as f32 / (take.peaks.len() as f32) < progress { ACCENT } else { Color32::from_rgb(66, 132, 112) };
            p.line_segment([egui::pos2(x, y-height), egui::pos2(x, y+height)], Stroke::new(step.clamp(0.5, 2.0), color));
        }
        if progress > 0.0 {
            let x = plot.left() + plot.width() * progress.clamp(0.0, 1.0);
            p.line_segment([egui::pos2(x, plot.top()), egui::pos2(x, plot.bottom())], Stroke::new(1.5_f32, ACCENT));
        }
    } else {
        p.text(rect.center(), egui::Align2::CENTER_CENTER, "No audio generated", egui::FontId::proportional(13.0), MUTED);
    }
}

impl App {
    fn header(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("header")
            .frame(panel(PANEL, 14).stroke(Stroke::new(1.0_f32, BORDER)))
            .show(ctx, |ui| {
                ui.horizontal_centered(|ui| {
                    let (r, _) = ui.allocate_exact_size(Vec2::new(30.0, 30.0), egui::Sense::hover());
                    let p = ui.painter_at(r);
                    for (i, h) in [8.0, 17.0, 27.0, 19.0, 10.0].into_iter().enumerate() {
                        let x = r.left() + 3.0 + i as f32 * 6.0;
                        p.line_segment([egui::pos2(x, r.center().y-h/2.0), egui::pos2(x, r.center().y+h/2.0)], Stroke::new(3.0_f32, ACCENT));
                    }
                    ui.label(RichText::new("Phonthera").size(23.0).strong());
                    ui.separator();
                    ui.selectable_value(&mut self.avatar_tab, false, "Narration");
                    ui.selectable_value(&mut self.avatar_tab, true, "Avatar");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        muted(ui, if self.avatar_tab { "TalkingHead".into() } else { format!("VoxCPM2 / {}", self.settings.backend().to_uppercase()) });
                        ui.separator();
                        let ready = Path::new(&self.settings.engine).is_file() && Path::new(&self.settings.base).is_file();
                        let (status, color) = if self.avatar.busy() { ("Animating / setup", ACCENT) } else if self.avatar_tab { ("Local", ACCENT) } else if self.setup.is_some() { ("Downloading", WARNING) } else if self.job.is_some() { ("Generating", ACCENT) } else if ready { ("Ready", ACCENT) } else { ("Setup required", WARNING) };
                        ui.label(RichText::new(status).color(color).size(13.0));
                        let (dot, _) = ui.allocate_exact_size(Vec2::splat(8.0), egui::Sense::hover());
                        ui.painter().circle_filled(dot.center(), 3.5, color);
                    });
                });
            });
    }

    fn inspector(&mut self, ctx: &egui::Context, busy: bool) {
        egui::SidePanel::left("inspector")
            .default_width(272.0)
            .min_width(250.0)
            .max_width(340.0)
            .resizable(true)
            .frame(panel(PANEL, 16).stroke(Stroke::new(1.0_f32, BORDER)))
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().id_salt("inspector_scroll").show(ui, |ui| {
                    section(ui, "Generation");
                    ui.add_space(4.0);
                    ui.add_enabled_ui(!busy, |ui| {
                        ui.horizontal(|ui| {
                            if ui.small_button("Fast").on_hover_text("8 diffusion steps").clicked() { self.settings.steps = 8; }
                            if ui.small_button("Balanced").on_hover_text("16 diffusion steps").clicked() { self.settings.steps = 16; }
                            if ui.small_button("Quality").on_hover_text("24 diffusion steps").clicked() { self.settings.steps = 24; }
                        });
                        muted(ui, "Diffusion steps");
                        ui.add(egui::Slider::new(&mut self.settings.steps, 4..=30));
                        muted(ui, "Guidance (CFG)");
                        ui.add(egui::Slider::new(&mut self.settings.cfg, 1.0..=3.0).step_by(0.05));
                        ui.checkbox(&mut self.settings.random_seed, "Randomize seed");
                        ui.horizontal(|ui| {
                            muted(ui, "Seed");
                            ui.add_enabled(!self.settings.random_seed, egui::DragValue::new(&mut self.settings.seed).range(0..=i32::MAX as u32));
                        });
                        ui.collapsing("Advanced", |ui| {
                            muted(ui, "Max tokens (0 = auto)");
                            ui.add(egui::DragValue::new(&mut self.settings.max_steps).range(0..=4096));
                            if ui.button("Reset generation settings").clicked() {
                                let defaults = Settings::default();
                                self.settings.steps = defaults.steps;
                                self.settings.cfg = defaults.cfg;
                                self.settings.max_steps = defaults.max_steps;
                                self.settings.seed = defaults.seed;
                                self.settings.random_seed = defaults.random_seed;
                            }
                        });
                        ui.add_space(10.0);
                        ui.separator();
                        ui.add_space(4.0);
                        section(ui, "Engine");
                        ui.horizontal(|ui| {
                            ui.selectable_value(&mut self.settings.cpu, false, "GPU");
                            ui.selectable_value(&mut self.settings.cpu, true, "CPU");
                        });
                        ui.label(RichText::new(self.settings.backend().to_uppercase()).size(13.0).color(ACCENT));
                        ui.collapsing("Model & runtime paths", |ui| {
                            picker(ui, "Executable", &mut self.settings.engine, "exe");
                            picker(ui, "Model (GGUF)", &mut self.settings.base, "gguf");
                            ui.hyperlink_to("Backend releases", "https://github.com/alexturkey/voxcpm2-turkce-ses-tasarimi/releases/tag/v0.3.2");
                            ui.hyperlink_to("Model weights", "https://huggingface.co/audio-cpp/audio.cpp-gguf");
                        });
                    });
                    ui.add_space(10.0);
                    ui.separator();
                    ui.add_space(4.0);
                    section(ui, "Takes");
                    if self.takes.is_empty() {
                        muted(ui, if self.history.is_some() { "Loading previous takes..." } else { "No takes yet." });
                    } else {
                        for i in (0..self.takes.len()).rev() {
                            let selected = self.selected == Some(i);
                            let take = &self.takes[i];
                            let title = format!("{} {:02}    {}", if take.audition { "Voice" } else { "Take" }, i+1, clock(take.duration));
                            let render = if take.restored { "Previous session".into() } else { format!("{:.1}s render", take.elapsed) };
                            let detail = format!("Seed {} / {}{}", take.seed, render, if take.eos_diagnostics.is_some() { " / Ending not verified" } else { "" });
                            let fill = if selected { Color32::from_rgb(30, 51, 45) } else { PANEL };
                            let response = ui.add_sized(
                                [ui.available_width(), 36.0],
                                egui::Button::new(RichText::new(title).color(if take.eos_diagnostics.is_some() { WARNING } else if selected { ACCENT } else { FOREGROUND }))
                                    .fill(fill)
                                    .stroke(Stroke::new(1.0_f32, if selected { ACCENT } else { BORDER })),
                            ).on_hover_text(detail);
                            if response.clicked() {
                                self.selected = Some(i);
                                self.player = None;
                            }
                        }
                    }
                });
            });
    }

    fn action_bar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::bottom("actions")
            .frame(panel(PANEL, 12).stroke(Stroke::new(1.0_f32, BORDER)))
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    if self.setup.is_some() {
                        ui.spinner();
                        ui.label("Downloading engine and model");
                    } else if let Some(job) = &self.job {
                        ui.spinner();
                        let stage = if self.cancelling { "Cancelling" } else if job.processing.load(Ordering::Relaxed) { "Preparing audio" } else { "Generating" };
                        ui.label(format!("{stage} / {:.1}s", job.started.elapsed().as_secs_f32()));
                        if ui.add_enabled(!self.cancelling, egui::Button::new(if self.cancelling { "Cancelling..." } else { "Cancel" })).clicked() {
                            job.cancel.store(true, Ordering::Relaxed);
                            self.cancelling = true;
                        }
                    } else if self.setup_needed() && Path::new("setup.ps1").is_file() {
                        if ui.add(primary("Download engine and models")).clicked() { self.start_setup(); }
                    } else if ui.add(primary("Generate speech")).clicked() {
                        self.generate();
                    }
                    if !self.message.is_empty() {
                        ui.label(RichText::new(&self.message).size(13.0).color(if self.message.contains("complete") || self.message.contains("ready") || self.message.starts_with("Saved") { ACCENT } else { WARNING }));
                    }
                });
                ui.horizontal(|ui| {
                    if ui.small_button(if self.log_open { "Hide engine log" } else { "Engine log" }).clicked() { self.log_open = !self.log_open; }
                    if self.log_open && ui.small_button("Clear").clicked() { self.logs.clear(); }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        muted(ui, format!("{} lines", self.logs.len()));
                    });
                });
                if self.log_open {
                    egui::ScrollArea::vertical().id_salt("engine_log").max_height(142.0).stick_to_bottom(true).show(ui, |ui| {
                        if self.logs.is_empty() { muted(ui, "No engine output."); }
                        else {
                            ui.add(egui::Label::new(RichText::new(self.logs.join("\n")).monospace().size(11.0).color(MUTED)).wrap());
                        }
                    });
                }
            });
    }

    fn output(&mut self, ui: &mut egui::Ui) {
        section(ui, "Preview");
        panel(PANEL, 12).stroke(Stroke::new(1.0_f32, BORDER)).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            let selected = self.selected.and_then(|i| self.takes.get(i).map(|take| (i, take)));
            let playing = self.player.as_ref().is_some_and(|p| !p.sink.empty() && !p.sink.is_paused());
            let position = self.player.as_ref().map(|p| p.sink.get_pos().as_secs_f32()).unwrap_or(0.0);
            let (seed, enabled) = if let Some((i, take)) = selected {
                let duration = take.duration;
                let progress = (position / duration.max(0.001)).clamp(0.0, 1.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new(format!("{} {:02}", if take.audition { "Voice" } else { "Take" }, i+1)).strong());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        muted(ui, format!("{:.1} kHz / WAV", take.sample_rate as f32 / 1000.0));
                    });
                });
                if let Some(work) = &take.eos_diagnostics {
                    ui.label(RichText::new("Ending not verified. Listen for truncated or repeated speech before export.").size(12.0).color(WARNING))
                        .on_hover_text(format!("Diagnostics retained at {}", work.display()));
                }
                waveform(ui, Some(take), progress);
                ui.horizontal(|ui| {
                    muted(ui, clock(position.min(duration)));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        muted(ui, if take.restored { clock(duration) } else { format!("{} / {:.1}s render", clock(duration), take.elapsed) });
                    });
                });
                (take.seed, true)
            } else {
                waveform(ui, None, 0.0);
                (0, false)
            };
            ui.horizontal(|ui| {
                muted(ui, "Volume");
                if ui.add(egui::Slider::new(&mut self.settings.volume, 0.0..=1.0).step_by(0.01).custom_formatter(|value, _| format!("{:.0}%", value * 100.0)).custom_parser(|text| text.trim().trim_end_matches('%').trim().parse::<f64>().ok().filter(|value| value.is_finite()).map(|value| value / 100.0))).changed() {
                    if let Some(player) = &self.player { player.sink.set_volume(playback_volume(self.settings.volume)); }
                }
            });
            ui.add_enabled_ui(enabled, |ui| {
                ui.horizontal_wrapped(|ui| {
                    if ui.button(if playing { "Pause" } else { "Play" }).clicked() { self.play(); }
                    if ui.button("Stop").clicked() { self.player = None; }
                    if ui.button("Export WAV").on_hover_text("Export original audio; playback volume does not affect the WAV").clicked() { self.export(); }
                    if ui.add_enabled(self.job.is_none() && self.setup.is_none(), egui::Button::new("Use seed")).clicked() { self.settings.seed = seed; self.settings.random_seed = false; }
                    if let Some(take) = self.selected.and_then(|i| self.takes.get(i)).filter(|t| t.audition) {
                        if ui.add_enabled(self.job.is_none() && self.setup.is_none(), egui::Button::new("Lock voice")).clicked() {
                            self.settings.reference = take.path.to_string_lossy().into_owned();
                            self.settings.reference_text.clear();
                            self.settings.continuation = false;
                            self.settings.seed = take.seed;
                            self.settings.random_seed = false;
                            self.message = "Voice locked to audition audio.".into();
                        }
                    }
                });
            });
        });
    }

    fn workspace(&mut self, ctx: &egui::Context, busy: bool) {
        egui::CentralPanel::default().frame(panel(BACKGROUND, 22)).show(ctx, |ui| {
            egui::ScrollArea::vertical().id_salt("workspace_scroll").show(ui, |ui| {
                ui.add_enabled_ui(!busy, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Narration").size(24.0).strong());
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("AnimeHub preset").clicked() {
                                self.settings.text = EXPRESSIVE_SCRIPT.into();
                                self.settings.voice = VOICE.into();
                                self.settings.delivery = EXPRESSIVE.into();
                                self.settings.reference.clear();
                                self.settings.reference_text.clear();
                                self.settings.continuation = false;
                            }
                        });
                    });
                    narration_editor(ui, &mut self.settings.text, &mut self.wait_seconds);
                    muted(ui, format!("{} characters / {} words", self.settings.text.chars().count(), self.settings.text.split_whitespace().count()));
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        section(ui, "Voice design");
                        ui.menu_button("Presets", |ui| {
                            for &(name, description) in VOICE_PRESETS {
                                if ui.button(name).clicked() { self.settings.voice = description.into(); ui.close_menu(); }
                            }
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("Clear").clicked() { self.settings.voice.clear(); }
                        });
                    });
                    ui.add_enabled_ui(self.settings.reference.is_empty(), |ui| {
                        editor(ui, &mut self.settings.voice, 3, "Describe speaker identity, accent and vocal texture");
                    });
                    if ui.button("Audition 4 voices").on_hover_text("Generate short samples with different seeds in one model session").clicked() { self.start_generation(true); }
                    if !self.settings.reference.is_empty() { muted(ui, if self.settings.continuation_active() { "Continuation cloning: follows the reference delivery." } else { "Expressive cloning: reference voice with your delivery instructions." }); }
                    ui.add_enabled_ui(!self.settings.continuation_active(), |ui| {
                    ui.horizontal(|ui| {
                        section(ui, "Delivery");
                        ui.menu_button("Presets", |ui| {
                            for &(name, instruction) in DELIVERY_PRESETS {
                                if ui.button(name).clicked() { self.settings.delivery = instruction.into(); ui.close_menu(); }
                            }
                        });
                        if ui.small_button("Clear").clicked() { self.settings.delivery.clear(); }
                    });
                    editor(ui, &mut self.settings.delivery, 3, "Emotion, pitch, pace, emphasis, breathing and acting direction");
                    });
                    ui.collapsing(if self.settings.reference.is_empty() { "Reference audio (optional)" } else { "Reference audio (attached)" }, |ui| {
                        picker(ui, "Reference WAV", &mut self.settings.reference, "wav");
                        muted(ui, "Clean speech, ideally 8–30 seconds.");
                        ui.add_enabled_ui(!self.settings.reference.trim().is_empty(), |ui| {
                            ui.selectable_value(&mut self.settings.continuation, false, "Expressive cloning").on_hover_text("Preserves speaker identity while applying emotion and delivery.");
                            ui.selectable_value(&mut self.settings.continuation, true, "Continuation cloning").on_hover_text("Continues the reference performance; emotion instructions are disabled.");
                        });
                        if self.settings.continuation_active() {
                            editor(ui, &mut self.settings.reference_text, 2, "Exact words spoken in the reference");
                        }
                        if ui.small_button("Remove reference").clicked() {
                            self.settings.reference.clear();
                            self.settings.reference_text.clear();
                            self.settings.continuation = false;
                        }
                    });
                });
                ui.add_space(10.0);
                ui.separator();
                ui.add_space(6.0);
                self.output(ui);
            });
        });
    }
}

impl eframe::App for App {
    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, "settings", &self.settings);
        eframe::set_value(storage, "avatar_settings", &self.avatar.settings);
    }

    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        self.poll_history();
        self.poll();
        self.poll_setup();
        self.avatar.poll();
        let busy = self.job.is_some() || self.setup.is_some() || self.avatar.busy();
        if busy || self.history.is_some() || self.player.as_ref().is_some_and(|p| !p.sink.empty() && !p.sink.is_paused()) {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        self.header(ctx);
        if self.avatar_tab {
            let take = self.selected.and_then(|i| self.takes.get(i)).map(|t| t.path.as_path());
            self.avatar.ui(ctx, self.job.is_some() || self.setup.is_some(), take);
        } else {
            if self.avatar.busy() {
                egui::TopBottomPanel::bottom("avatar_active").frame(panel(PANEL, 12)).show(ctx, |ui| {
                    ui.horizontal(|ui| { ui.spinner(); ui.label("Avatar job running."); if ui.button("Open Avatar").clicked() { self.avatar_tab = true; } });
                });
            } else { self.action_bar(ctx); }
            self.inspector(ctx, busy);
            self.workspace(ctx, busy);
        }
    }
}
fn main() -> eframe::Result<()> {
    if let Ok(exe) = std::env::current_exe() { if let Some(dir) = exe.parent() { if dir.join("setup.ps1").is_file() || (dir.join("models").is_dir() && dir.join("backend").is_dir()) { let _ = std::env::set_current_dir(dir); } } }
    let options = eframe::NativeOptions { viewport: egui::ViewportBuilder::default().with_inner_size([1160.0,820.0]).with_min_inner_size([840.0,600.0]), ..Default::default() };
    eframe::run_native("Phonthera",options,Box::new(|cc| Ok(Box::new(App::new(cc)))))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn ragebait_defaults_and_migration_preserve_custom_settings() {
        let mut s = Settings::default();
        assert!(s.voice.contains("slightly husky"));
        assert!(s.delivery.contains("TikTok"));
        let request = s.request(42);
        assert_eq!(request["requests"][0]["text"], format!("({}, {}){}", VOICE, EXPRESSIVE, SCRIPT.split_whitespace().collect::<Vec<_>>().join(" ")));
        s.voice = CASUAL_VOICE.into();
        s.delivery = CASUAL_DELIVERY.into();
        s.voice_defaults_migrated = false;
        s.text = "Custom narration.".into();
        s.migrate_voice_defaults();
        assert_eq!(s.voice, VOICE);
        assert_eq!(s.delivery, EXPRESSIVE);
        assert_eq!(s.text, "Custom narration.");
        s.voice = CASUAL_VOICE.into();
        s.delivery = CASUAL_DELIVERY.into();
        s.migrate_voice_defaults();
        assert_eq!(s.voice, CASUAL_VOICE);
        assert_eq!(s.delivery, CASUAL_DELIVERY);
        s.voice = "My custom voice".into();
        s.voice_defaults_migrated = false;
        s.delivery = CASUAL_DELIVERY.into();
        s.migrate_voice_defaults();
        assert_eq!(s.voice, "My custom voice");
        assert_eq!(s.delivery, CASUAL_DELIVERY);
    }

    #[test] fn cuda_graph_warning_is_deduplicated_across_streams_per_run() {
        for _ in 0..2 {
            let (tx, rx) = mpsc::sync_channel(LIVE_LOG_CAPACITY);
            let seen = Arc::new(AtomicBool::new(false));
            let dropped = Arc::new(AtomicUsize::new(0));
            let stdout = relay(std::io::Cursor::new(format!("{CUDA_GRAPH_WARNING}\n{CUDA_GRAPH_WARNING}\nrequest_id=speech\n")), tx.clone(), Arc::clone(&seen), Arc::clone(&dropped));
            let stderr = relay(std::io::Cursor::new(format!("{CUDA_GRAPH_WARNING}\nother engine warning\nother engine warning\n")), tx, seen, dropped);
            stdout.join().unwrap();
            stderr.join().unwrap();
            let lines: Vec<String> = rx.try_iter().collect();
            assert_eq!(lines.iter().filter(|line| line.as_str() == CUDA_GRAPH_WARNING).count(), 1);
            assert_eq!(lines.iter().filter(|line| line.as_str() == "other engine warning").count(), 2);
            assert!(lines.iter().any(|line| line == "request_id=speech"));
        }
    }

    #[test] fn log_relay_drains_invalid_utf8_and_never_blocks_when_full() {
        let (tx, rx) = mpsc::sync_channel(2);
        let dropped = Arc::new(AtomicUsize::new(0));
        let input = vec![0xff, b'\n', b'a', b'\n', b'b', b'\n', b'c', b'\n'];
        relay(std::io::Cursor::new(input), tx, Arc::new(AtomicBool::new(false)), Arc::clone(&dropped)).join().unwrap();
        let lines: Vec<_> = rx.try_iter().collect();
        assert_eq!(lines, vec!["�", "a"]);
        assert_eq!(dropped.load(Ordering::Relaxed), 2);
    }
    #[test] fn auto_token_budget_includes_voice_description() {
        let mut s = Settings::default();
        s.text = "Hello.".into();
        let before = s.request(42)["requests"][0]["max_tokens"].clone();
        s.voice = "Detailed voice description. ".repeat(100);
        assert!(s.request(42)["requests"][0]["max_tokens"].as_u64().unwrap() > before.as_u64().unwrap());
        s.max_steps = 123;
        assert_eq!(s.request(42)["requests"][0]["max_tokens"], 123);
    }
    #[test] fn cancellation_is_observed_before_audio_processing() {
        let flag = AtomicBool::new(true);
        let path = Path::new("does-not-exist.wav");
        assert_eq!(Take::read_cancellable(path.to_path_buf(), 42, 0.0, &flag).err().as_deref(), Some("Generation cancelled."));
        assert_eq!(assemble_speech_cancellable(&parse_script("Hello.").unwrap(), Path::new("."), path, &flag).err().as_deref(), Some("Generation cancelled."));
    }
    #[test] fn auditions_recover_valid_wavs_and_keep_unverified_endings() {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let work = std::env::temp_dir().join(format!("phonthera-audition-test-{}-{now}", std::process::id()));
        fs::create_dir_all(work.join("out")).unwrap();
        let spec = hound::WavSpec { channels: 1, sample_rate: SAMPLE_RATE, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
        for i in [0, 2] {
            let mut writer = hound::WavWriter::create(work.join("out").join(format!("{}.wav", speech_id(i))), spec).unwrap();
            for _ in 0..480 { writer.write_sample(1000_i16).unwrap(); }
            writer.finalize().unwrap();
        }
        fs::write(work.join("out/speech-1.wav"), b"invalid").unwrap();
        let output = work.join("take.wav");
        let takes = collect_auditions(&work, &output, 42, 1.0, false, &AtomicBool::new(false));
        assert_eq!(takes.len(), 2);
        assert_eq!(takes[0].seed, 42);
        assert_eq!(takes[1].seed, 44);
        assert!(takes.iter().all(|t| t.audition && t.eos_diagnostics.as_deref() == Some(work.as_path())));
        assert!(!output.with_extension("audition-1.wav").exists());
        assert!(work.join("out/speech.wav").is_file());
        fs::remove_dir_all(work).unwrap();
    }
    #[test] fn invalid_float_wav_is_rejected() {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!("phonthera-nan-test-{}-{now}.wav", std::process::id()));
        let spec = hound::WavSpec { channels: 1, sample_rate: SAMPLE_RATE, bits_per_sample: 32, sample_format: hound::SampleFormat::Float };
        let mut writer = hound::WavWriter::create(&path, spec).unwrap();
        writer.write_sample(f32::NAN).unwrap();
        writer.finalize().unwrap();
        assert!(Take::read(path.clone(), 42, 0.0).is_err());
        fs::remove_file(path).unwrap();
    }
    #[test] fn native_prompt() { let mut s=Settings::default(); s.voice="Dry sarcasm".into(); s.delivery.clear(); s.text="Hello.".into(); assert_eq!(s.prompt(),"(Dry sarcasm)Hello."); s.voice.clear(); assert_eq!(s.prompt(),"Hello."); }
    #[test] fn design_prompt_preserves_conditioning_and_normalizes_layout() { let mut s=Settings::default(); s.voice="Dry\n sarcasm".into(); s.delivery.clear(); s.text="Hello.\n\nOne Piece.\nGoodbye.".into(); assert_eq!(s.prompt(),"(Dry sarcasm)Hello. One Piece. Goodbye."); }
    #[test] fn delivery_and_native_tags() {
        let mut s = Settings::default();
        s.voice = "Young woman".into();
        s.delivery = "Sarcastic and breathy".into();
        s.text = "Hello. [sigh] Really?".into();
        assert_eq!(s.request(42)["requests"][0]["text"], "(Young woman, Sarcastic and breathy)Hello. [sigh] Really?");
    }
    #[test] fn tag_insertion_uses_character_indices() {
        let mut text = "Voilà monde".to_owned();
        let cursor = insert_vocal_tag(&mut text, 6, "[sigh]");
        assert_eq!(text, "Voilà [sigh] monde");
        assert_eq!(cursor, 13);
    }
    #[test] fn waits_parse_and_never_reach_model() {
        let mut s = Settings::default();
        s.text = "[wait 500ms] Hi. [wait 3s] [sigh] Bye. [wait 0.25s]".into();
        assert_eq!(parse_script(&s.text).unwrap(), vec![ScriptPart::Wait(24000), ScriptPart::Speech("Hi.".into()), ScriptPart::Wait(144000), ScriptPart::Speech("[sigh] Bye.".into()), ScriptPart::Wait(12000)]);
        let r = s.request(42);
        let requests = r["requests"].as_array().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[1]["id"], "speech-1");
        assert_eq!(requests[0]["seed"], requests[1]["seed"]);
        assert!(!r.to_string().contains("[wait"));
        assert!(parse_script("Hi [wait NaNs]").is_err());
        assert!(parse_script("Hi [wait -1s]").is_err());
        assert!(parse_script("Hi [wait 301s]").is_err());
        assert!(parse_script("Hi [wait 3s").is_err());
        assert!(parse_script("[wait 3s]").is_err());
    }
    #[test] fn waits_assemble_exact_silence() {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let work = std::env::temp_dir().join(format!("phonthera-wait-test-{}-{now}", std::process::id()));
        fs::create_dir_all(work.join("out")).unwrap();
        let spec = hound::WavSpec { channels: 1, sample_rate: SAMPLE_RATE, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
        for index in 0..2 {
            let mut writer = hound::WavWriter::create(work.join("out").join(format!("{}.wav", speech_id(index))), spec).unwrap();
            for _ in 0..480 { writer.write_sample(1000_i16).unwrap(); }
            writer.finalize().unwrap();
        }
        let output = work.join("joined.wav");
        let parts = parse_script("Hi. [wait 3s] Bye.").unwrap();
        assemble_speech(&parts, &work, &output).unwrap();
        let mut reader = hound::WavReader::open(&output).unwrap();
        let samples: Vec<i16> = reader.samples().map(Result::unwrap).collect();
        assert_eq!(samples.len(), 144960);
        assert!(samples[480..144480].iter().all(|&x| x == 0));
        assert!(samples[..480].iter().any(|&x| x != 0));
        assert!(samples[144480..].iter().any(|&x| x != 0));
        drop(reader);
        fs::remove_dir_all(work).unwrap();
    }
    #[test] fn reference_paths_resolve_outside_request_directory() {
        let mut s = Settings::default();
        let relative = Path::new("takes").join("voice.wav");
        let expected = std::env::current_dir().unwrap().join(&relative);
        let resolved = std::path::absolute(&relative).unwrap();
        assert!(resolved.is_absolute());
        assert_eq!(resolved, expected);
        s.reference = resolved.to_string_lossy().into_owned();
        s.reference_text = "Reference words.".into();
        s.continuation = true;
        let r = s.request(42);
        for field in ["audio", "voice_ref"] {
            let value = r["requests"][0][field].as_str().unwrap();
            assert_eq!(Path::new(value), expected.as_path());
        }
    }
    #[test] fn reference_only_does_not_redesign_speaker() {
        let mut s = Settings::default();
        s.reference = "voice.wav".into();
        s.voice = "A different person".into();
        s.delivery = "Amused".into();
        s.text = "Hello.".into();
        let r = s.request(42);
        assert_eq!(r["requests"][0]["text"], "(Amused)Hello.");
        assert_eq!(r["requests"][0]["voice_ref"], "voice.wav");
        assert!(r["requests"][0].get("audio").is_none());
        assert!(r["requests"][0].get("reference_text").is_none());
    }
    #[test] fn unconfirmed_eos_preserves_playable_audio_and_diagnostics() {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let work = std::env::temp_dir().join(format!("phonthera-eos-test-{}-{now}", std::process::id()));
        fs::create_dir_all(work.join("out")).unwrap();
        let source = work.join("out/speech.wav");
        let output = work.join("take.wav");
        let spec = hound::WavSpec { channels: 1, sample_rate: SAMPLE_RATE, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
        let mut writer = hound::WavWriter::create(&source, spec).unwrap();
        for _ in 0..480 { writer.write_sample(1000_i16).unwrap(); }
        writer.finalize().unwrap();
        assemble_speech(&parse_script("Hello.").unwrap(), &work, &output).unwrap();
        let mut take = Take::read(output.clone(), 42, 1.0).unwrap();
        record_eos_status(&mut take, &work, 1, false);
        assert_eq!(take.eos_diagnostics.as_deref(), Some(work.as_path()));
        assert!(source.is_file() && output.is_file());
        assert_eq!(fs::read(&source).unwrap(), fs::read(&output).unwrap());
        fs::write(work.join("engine.log"), "eos_accepted_at_patch\n").unwrap();
        record_eos_status(&mut take, &work, 2, false);
        assert_eq!(take.eos_diagnostics.as_deref(), Some(work.as_path()));
        record_eos_status(&mut take, &work, 1, false);
        assert!(take.eos_diagnostics.is_none());
        fs::remove_dir_all(work).unwrap();
    }
    #[test] fn audition_eos_blocks() {
        assert_eq!(eos_by_block("eos_accepted_at_patch\nvoxcpm2.toplu_coz.deferred\nvoxcpm2.toplu_coz.deferred\neos_accepted_at_patch\nvoxcpm2.toplu_coz.deferred", 3, false), vec![true,false,true]);
    }
    #[test] fn preview_volume_is_backward_compatible_and_bounded() {
        let settings: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(settings.volume, 1.0);
        assert_eq!(playback_volume(-1.0), 0.0);
        assert_eq!(playback_volume(2.0), 1.0);
        assert_eq!(playback_volume(f32::NAN), 1.0);
        assert_eq!(playback_volume(0.37), 0.37);
    }
    #[test] fn history_recovers_auditions_and_ignores_other_files() {
        assert_eq!(history_identity(Path::new("take-123-42.audition-2.wav")), Some((123, 42, Some(2))));
        assert_eq!(history_identity(Path::new("take-123-42.wav")), Some((123, 42, None)));
        assert_eq!(history_identity(Path::new("take-123-42.audition-4.wav")), None);
        assert_eq!(history_identity(Path::new("narration.wav")), None);
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("phonthera-history-{}-{now}", std::process::id()));
        fs::create_dir_all(dir.join("take-123-42.work")).unwrap();
        let spec = hound::WavSpec { channels: 1, sample_rate: SAMPLE_RATE, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
        for name in ["take-123-42.audition-2.wav", "take-124-43.wav", "other.wav"] {
            let mut writer = hound::WavWriter::create(dir.join(name), spec).unwrap();
            writer.write_sample(1000_i16).unwrap();
            writer.finalize().unwrap();
        }
        assert_eq!(recover_history(&dir, 124).len(), 1);
        let takes = recover_history(&dir, u128::MAX);
        assert_eq!(takes.len(), 2);
        assert_eq!(takes[0].seed, 44);
        assert!(takes[0].audition && takes[0].restored && takes[0].eos_diagnostics.is_some());
        assert!(!takes[1].audition && takes[1].restored && takes[1].eos_diagnostics.is_none());
        assert!(validate_reference(&takes[1].path).is_ok());
        assert!(validate_reference(&dir.join("missing.wav")).is_err());
        fs::remove_dir_all(dir).unwrap();
    }
    #[test] fn completion_requires_each_speech_block() {
        let repeated = "eos_accepted_at_patch\neos_accepted_at_patch\nvoxcpm2.toplu_coz.deferred\nvoxcpm2.toplu_coz.deferred";
        assert_eq!(eos_by_block(repeated, 2, false), vec![true, false]);
    }
    #[test] fn reference_and_engine_paths_are_absolute() {
        let mut s = Settings::default();
        s.reference = "takes/voice.wav".into();
        s.resolve_paths().unwrap();
        for p in [&s.engine, &s.base, &s.reference] { assert!(Path::new(p).is_absolute()); }
    }
    #[test] fn emotion_conditioning_modes_are_exclusive() {
        let mut s = Settings::default();
        s.reference = "voice.wav".into();
        s.reference_text = "A previously saved transcript.".into();
        s.delivery = "Angry (restrained), （emphatic）".into();
        s.text = "Hello. [wait 2s] Goodbye.".into();
        let r = s.request(42);
        let requests = r["requests"].as_array().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0]["text"], "(Angry restrained, emphatic)Hello.");
        assert_eq!(requests[1]["text"], "(Angry restrained, emphatic)Goodbye.");
        for request in requests {
            assert_eq!(request["voice_ref"], "voice.wav");
            assert!(request.get("audio").is_none());
            assert!(request.get("reference_text").is_none());
        }
        s.continuation = true;
        let r = s.request(42);
        for (request, text) in r["requests"].as_array().unwrap().iter().zip(["Hello.", "Goodbye."]) {
            assert_eq!(request["text"], text);
            assert_eq!(request["voice_ref"], "voice.wav");
            assert_eq!(request["audio"], "voice.wav");
            assert_eq!(request["reference_text"], "A previously saved transcript.");
        }
        s.reference.clear();
        assert!(s.request(42)["requests"][0]["text"].as_str().unwrap().contains("Angry restrained"));
        let defaults: Settings = serde_json::from_str("{}").unwrap();
        assert!(!defaults.continuation);
    }
    #[test] fn sigh_pause_compaction_preserves_quiet_breaths_and_normal_gaps() {
        let rate = SAMPLE_RATE as usize;
        let mut samples = vec![0.0; rate];
        samples.extend(vec![0.1; rate / 2]);
        samples.extend(vec![0.0; rate]);
        // A quiet but audible breath must not be treated as silence.
        samples.extend(vec![0.001; rate]);
        samples.extend(vec![0.0; rate / 4]);
        samples.extend(vec![0.1; rate / 2]);
        samples.extend(vec![0.0; rate]);
        let cuts = find_quiet_cuts(samples.into_iter().map(Ok), &AtomicBool::new(false)).unwrap();
        assert_eq!(cuts, vec![0..(rate - KEEP_QUIET_EDGE), (rate * 3 / 2 + KEEP_QUIET_EDGE)..(rate * 5 / 2 - KEEP_QUIET_EDGE)]);
        assert!(has_sigh_cue("Hello. [Sigh] Really?"));
        assert!(has_sigh_cue("[sigh] Hello."));
        assert!(!has_sigh_cue("She sighs."));
        assert!(!has_sigh_cue("[wait 1s] Hello."));
    }
    #[test] fn sigh_pause_assembly_preserves_explicit_waits() {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let work = std::env::temp_dir().join(format!("phonthera-sigh-{}-{now}", std::process::id()));
        fs::create_dir_all(work.join("out")).unwrap();
        let spec = hound::WavSpec { channels: 1, sample_rate: SAMPLE_RATE, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
        let rate = SAMPLE_RATE as usize;
        for index in 0..2 {
            let mut writer = hound::WavWriter::create(work.join("out").join(format!("{}.wav", speech_id(index))), spec).unwrap();
            for _ in 0..rate / 2 { writer.write_sample(1000_i16).unwrap(); }
            for _ in 0..rate { writer.write_sample(0_i16).unwrap(); }
            for _ in 0..rate / 2 { writer.write_sample(50_i16).unwrap(); }
            writer.finalize().unwrap();
        }
        let parts = parse_script("[Sigh] Hello. [wait 3s] Goodbye.").unwrap();
        let output = work.join("joined.wav");
        assemble_speech(&parts, &work, &output).unwrap();
        let mut reader = hound::WavReader::open(&output).unwrap();
        let samples: Vec<i16> = reader.samples().map(Result::unwrap).collect();
        let first_len = rate + 2 * KEEP_QUIET_EDGE;
        assert_eq!(samples.len(), first_len + rate * 5);
        assert!(samples[first_len..first_len + rate * 3].iter().all(|&v| v == 0));
        assert!(samples[rate / 2 + 2 * KEEP_QUIET_EDGE + 240..first_len - 240].iter().any(|&v| v != 0));
        drop(reader);
        fs::remove_dir_all(work).unwrap();
    }
    #[test] fn native_cli_arguments() { let mut s=Settings::default(); s.cpu=true; let args=s.args(Path::new("work")); assert!(args.windows(2).any(|a| a[0]=="--backend" && a[1]=="cpu")); assert!(args.windows(2).any(|a| a[0]=="--model" && a[1]==s.base)); assert!(args.contains(&"--request-sequence".into())); }
    #[test] fn design_request() { let s=Settings::default(); let r=s.request(123); assert_eq!(r["requests"][0]["seed"],123); assert_eq!(r["requests"][0]["num_inference_steps"],16); assert_eq!(r["requests"][0]["text_chunk_size"],2048); assert!(r["requests"][0]["text"].as_str().unwrap().starts_with('(')); }
    #[test] fn clone_request() { let mut s=Settings::default(); s.reference="ref.wav".into(); s.reference_text="Reference words.".into(); s.continuation=true; let r=s.request(42); assert_eq!(r["requests"][0]["audio"],"ref.wav"); assert_eq!(r["requests"][0]["voice_ref"],"ref.wav"); assert_eq!(r["requests"][0]["reference_text"],"Reference words."); }
}
