//! Offline speech input: record from the default microphone, then transcribe on
//! this PC with whisper.cpp. The engine (a small zip) and the model are
//! downloaded once, on request, into the app data folder.

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use serde::Serialize;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager};

/// Offered models: (id, label, approximate size in MB).
pub const MODELS: [(&str, &str, u32); 3] = [("tiny.en", "Tiny", 75), ("base.en", "Base", 148), ("small.en", "Small", 466)];
const ENGINE_URL: &str = "https://github.com/ggml-org/whisper.cpp/releases/download/b5907/whisper-bin-x64.zip";
const MODEL_MIN_BYTES: u64 = 60_000_000;

pub static STOP: AtomicBool = AtomicBool::new(false);
static DOWNLOADING: AtomicBool = AtomicBool::new(false);

#[derive(Serialize, Clone)]
pub struct ModelEvent {
    pub stage: String,
    pub pct: u32,
    pub error: Option<String>,
}

fn emit(app: &AppHandle, stage: &str, pct: u32, error: Option<String>) {
    let _ = app.emit("voice-model", ModelEvent { stage: stage.into(), pct, error });
}

fn dir(app: &AppHandle) -> Option<PathBuf> {
    let d = app.path().app_local_data_dir().ok()?.join("whisper");
    std::fs::create_dir_all(&d).ok()?;
    Some(d)
}

fn chosen(app: &AppHandle) -> String {
    let want = crate::settings::load(app).voice_model;
    if MODELS.iter().any(|m| m.0 == want) { want } else { "base.en".into() }
}

fn model_path_for(app: &AppHandle, name: &str) -> Option<PathBuf> {
    Some(dir(app)?.join(format!("ggml-{name}.bin")))
}

fn model_path(app: &AppHandle) -> Option<PathBuf> {
    model_path_for(app, &chosen(app))
}

pub fn model_installed(app: &AppHandle, name: &str) -> bool {
    model_path_for(app, name).and_then(|p| std::fs::metadata(p).ok()).is_some_and(|m| m.len() > MODEL_MIN_BYTES)
}

/// The ids of the models already on disk.
pub fn installed_models(app: &AppHandle) -> Vec<String> {
    MODELS.iter().filter(|m| model_installed(app, m.0)).map(|m| m.0.to_string()).collect()
}

fn find_exe(root: &Path) -> Option<PathBuf> {
    for e in std::fs::read_dir(root).ok()?.flatten() {
        let p = e.path();
        if p.is_dir() {
            if let Some(f) = find_exe(&p) {
                return Some(f);
            }
        } else if p.file_name().is_some_and(|n| n.eq_ignore_ascii_case("whisper-cli.exe")) {
            return Some(p);
        }
    }
    None
}

fn exe_path(app: &AppHandle) -> Option<PathBuf> {
    find_exe(&dir(app)?.join("bin"))
}

pub fn installed(app: &AppHandle) -> bool {
    model_installed(app, &chosen(app)) && exe_path(app).is_some()
}

fn fetch(app: &AppHandle, url: &str, dest: &Path, stage: &str) -> Result<(), String> {
    let resp = ureq::AgentBuilder::new().timeout_connect(Duration::from_secs(20)).build().get(url).call().map_err(|e| format!("download failed: {e}"))?;
    let total: u64 = resp.header("content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
    let part = dest.with_extension("part");
    let mut out = std::fs::File::create(&part).map_err(|e| e.to_string())?;
    let mut rd = resp.into_reader();
    let mut buf = vec![0u8; 64 * 1024];
    let (mut got, mut last) = (0u64, 101u32);
    loop {
        let n = rd.read(&mut buf).map_err(|e| format!("download interrupted: {e}"))?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n]).map_err(|e| e.to_string())?;
        got += n as u64;
        let pct = if total > 0 { (got * 100 / total) as u32 } else { 0 };
        if pct != last {
            last = pct;
            emit(app, stage, pct, None);
        }
    }
    drop(out);
    std::fs::rename(&part, dest).map_err(|e| e.to_string())
}

fn install(app: &AppHandle, name: &str) -> Result<(), String> {
    let root = dir(app).ok_or("no app data folder")?;
    if exe_path(app).is_none() {
        let zip_path = root.join("engine.zip");
        fetch(app, ENGINE_URL, &zip_path, "engine")?;
        let bin = root.join("bin");
        let _ = std::fs::remove_dir_all(&bin);
        let mut z = zip::ZipArchive::new(std::fs::File::open(&zip_path).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
        for i in 0..z.len() {
            let mut f = z.by_index(i).map_err(|e| e.to_string())?;
            let Some(rel) = f.enclosed_name() else { continue };
            let target = bin.join(rel);
            if f.is_dir() {
                std::fs::create_dir_all(&target).ok();
            } else {
                if let Some(p) = target.parent() {
                    std::fs::create_dir_all(p).ok();
                }
                let mut o = std::fs::File::create(&target).map_err(|e| e.to_string())?;
                std::io::copy(&mut f, &mut o).map_err(|e| e.to_string())?;
            }
        }
        let _ = std::fs::remove_file(&zip_path);
        if exe_path(app).is_none() {
            return Err("the speech engine download did not contain whisper-cli.exe".into());
        }
    }
    let model = model_path_for(app, name).ok_or("no app data folder")?;
    if !model_installed(app, name) {
        let url = format!("https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-{name}.bin");
        fetch(app, &url, &model, "model")?;
    }
    Ok(())
}

/// Download the engine and model in the background. Progress arrives as `voice-model`.
pub fn download(app: &AppHandle, name: &str) {
    if !MODELS.iter().any(|m| m.0 == name) {
        return;
    }
    let name = name.to_string();
    if DOWNLOADING.swap(true, Ordering::SeqCst) {
        return;
    }
    let app = app.clone();
    std::thread::spawn(move || {
        emit(&app, "engine", 0, None);
        match install(&app, &name) {
            Ok(()) => emit(&app, "ready", 100, None),
            Err(e) => emit(&app, "failed", 0, Some(e)),
        }
        DOWNLOADING.store(false, Ordering::SeqCst);
    });
}

fn log(line: &str) {
    eprintln!("VOICE local: {line}");
    let _ = std::fs::write(std::env::temp_dir().join("opendive-voice-local.log"), line);
}

/// Record until you stop talking, then transcribe.
pub fn listen(app: &AppHandle) -> Result<String, String> {
    if !installed(app) {
        return Err("The offline speech model is not downloaded yet. Open settings and download it.".into());
    }
    STOP.store(false, Ordering::SeqCst);
    let (samples, rate) = record()?;
    if samples.len() < rate as usize / 4 {
        return Ok(String::new());
    }
    let _ = app.emit("voice", crate::voice::VoiceEvent::Partial { text: "Transcribing\u{2026}".into() });
    let wav = std::env::temp_dir().join("opendive-speech.wav");
    write_wav(&wav, &resample16k(&samples, rate)).map_err(|e| e.to_string())?;
    let text = transcribe(app, &wav);
    let _ = std::fs::remove_file(&wav);
    text
}

fn record() -> Result<(Vec<f32>, u32), String> {
    let host = cpal::default_host();
    let dev = host.default_input_device().ok_or("No microphone found. Plug one in or choose a default input in Settings > System > Sound.")?;
    let cfg = dev.default_input_config().map_err(|e| format!("Cannot open the microphone: {e}"))?;
    let (rate, ch) = (cfg.sample_rate().0, cfg.channels() as usize);
    let data: Arc<Mutex<Vec<f32>>> = Arc::new(Mutex::new(Vec::new()));
    let heard = Arc::new(AtomicBool::new(false));
    let last_loud = Arc::new(AtomicU64::new(0));
    let peak = Arc::new(AtomicU64::new(0)); // loudest chunk so far, in millionths
    let floor = Arc::new(AtomicU64::new(u64::MAX)); // quietest chunk in the first moments = room noise
    let t0 = Instant::now();

    let feed = {
        let (data, heard, last_loud, peak, floor) = (data.clone(), heard.clone(), last_loud.clone(), peak.clone(), floor.clone());
        move |mono: Vec<f32>| {
            let rms = (mono.iter().map(|x| x * x).sum::<f32>() / mono.len().max(1) as f32).sqrt();
            let micro = (rms * 1_000_000.0) as u64;
            peak.fetch_max(micro, Ordering::Relaxed);
            let ms = t0.elapsed().as_millis() as u64;
            if ms < 400 {
                floor.fetch_min(micro, Ordering::Relaxed);
            } else {
                // speech = clearly above the room noise, but never below a small absolute level
                let f = floor.load(Ordering::Relaxed) as f32 / 1_000_000.0;
                if rms > (f * 3.0).max(0.006) {
                    heard.store(true, Ordering::Relaxed);
                    last_loud.store(ms, Ordering::Relaxed);
                }
            }
            data.lock().unwrap().extend(mono);
        }
    };
    let err_fn = |e| eprintln!("VOICE local: stream error {e}");
    let stream = match cfg.sample_format() {
        cpal::SampleFormat::F32 => {
            let f = feed.clone();
            dev.build_input_stream(&cfg.config(), move |d: &[f32], _| f(d.chunks(ch).map(|c| c.iter().sum::<f32>() / ch as f32).collect()), err_fn, None)
        }
        cpal::SampleFormat::I16 => {
            let f = feed.clone();
            dev.build_input_stream(&cfg.config(), move |d: &[i16], _| f(d.chunks(ch).map(|c| c.iter().map(|&x| x as f32 / 32768.0).sum::<f32>() / ch as f32).collect()), err_fn, None)
        }
        cpal::SampleFormat::U16 => {
            let f = feed.clone();
            dev.build_input_stream(&cfg.config(), move |d: &[u16], _| f(d.chunks(ch).map(|c| c.iter().map(|&x| (x as f32 - 32768.0) / 32768.0).sum::<f32>() / ch as f32).collect()), err_fn, None)
        }
        other => return Err(format!("Unsupported microphone format {other:?}.")),
    }
    .map_err(|e| format!("Cannot open the microphone ({e}). Allow microphone access for desktop apps in Windows privacy settings."))?;
    stream.play().map_err(|e| format!("Cannot start the microphone: {e}"))?;

    loop {
        std::thread::sleep(Duration::from_millis(60));
        let now = t0.elapsed().as_millis() as u64;
        let h = heard.load(Ordering::Relaxed);
        if STOP.load(Ordering::SeqCst) || now > 20_000 || (!h && now > 7_000) || (h && now.saturating_sub(last_loud.load(Ordering::Relaxed)) > 1_100) {
            break;
        }
    }
    drop(stream);
    let out = data.lock().unwrap().clone();
    let peak = peak.load(Ordering::Relaxed) as f32 / 1_000_000.0;
    log(&format!("recorded {} samples at {rate} Hz, speech detected: {}, peak level {peak:.4}", out.len(), heard.load(Ordering::Relaxed)));
    if !heard.load(Ordering::Relaxed) && peak < 0.003 {
        return Err("The microphone is picking up no sound. Check that it is not muted and that the right input is selected in Settings > System > Sound > Input.".into());
    }
    // Even if the level check missed it, let Whisper decide whether there was speech.
    Ok((out, rate))
}

fn resample16k(x: &[f32], rate: u32) -> Vec<i16> {
    let step = rate as f64 / 16_000.0;
    let n = (x.len() as f64 / step) as usize;
    (0..n)
        .map(|i| {
            let (a, b) = ((i as f64 * step) as usize, (((i + 1) as f64 * step) as usize).min(x.len()).max((i as f64 * step) as usize + 1));
            let avg = x[a..b.min(x.len())].iter().sum::<f32>() / (b - a).max(1) as f32;
            (avg.clamp(-1.0, 1.0) * 32767.0) as i16
        })
        .collect()
}

fn write_wav(path: &Path, pcm: &[i16]) -> std::io::Result<()> {
    let mut f = std::fs::File::create(path)?;
    let data_len = (pcm.len() * 2) as u32;
    f.write_all(b"RIFF")?;
    f.write_all(&(36 + data_len).to_le_bytes())?;
    f.write_all(b"WAVEfmt ")?;
    f.write_all(&16u32.to_le_bytes())?;
    f.write_all(&1u16.to_le_bytes())?; // PCM
    f.write_all(&1u16.to_le_bytes())?; // mono
    f.write_all(&16_000u32.to_le_bytes())?;
    f.write_all(&32_000u32.to_le_bytes())?;
    f.write_all(&2u16.to_le_bytes())?;
    f.write_all(&16u16.to_le_bytes())?;
    f.write_all(b"data")?;
    f.write_all(&data_len.to_le_bytes())?;
    for s in pcm {
        f.write_all(&s.to_le_bytes())?;
    }
    Ok(())
}

fn transcribe(app: &AppHandle, wav: &Path) -> Result<String, String> {
    let exe = exe_path(app).ok_or("speech engine missing")?;
    let model = model_path(app).ok_or("speech model missing")?;
    let mut cmd = std::process::Command::new(&exe);
    cmd.current_dir(exe.parent().unwrap_or(Path::new(".")))
        .args(["-m"]).arg(&model).args(["-f"]).arg(wav).args(["-nt", "-np", "-l", "en", "-t", "4"]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // no console window
    }
    let out = cmd.output().map_err(|e| format!("could not run the speech engine: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        log(&format!("whisper failed: {}", err.chars().take(300).collect::<String>()));
        return Err("The offline speech engine failed to run. Try downloading it again in settings.".into());
    }
    let raw = String::from_utf8_lossy(&out.stdout).to_string();
    log(&format!("whisper said {raw:?}"));
    Ok(clean(&raw))
}

/// Drop Whisper's non-speech annotations such as [BLANK_AUDIO] or (music).
fn clean(raw: &str) -> String {
    let mut out = String::new();
    let mut depth = 0;
    for c in raw.chars() {
        match c {
            '[' | '(' => depth += 1,
            ']' | ')' => depth = (depth - 1).max(0),
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cleans_annotations() {
        assert_eq!(clean(" [BLANK_AUDIO]\n"), "");
        assert_eq!(clean("  Open notepad. (music)\n"), "Open notepad.");
    }
    #[test]
    fn resamples_length() {
        assert_eq!(resample16k(&vec![0.1; 48_000], 48_000).len(), 16_000);
    }
}
