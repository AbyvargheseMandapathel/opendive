//! Push-to-talk speech input using the Windows built-in recognizer
//! (Windows.Media.SpeechRecognition). It streams partial text while you speak
//! and returns the final phrase when you stop.

use serde::Serialize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use tauri::{AppHandle, Emitter};

#[derive(Serialize, Clone)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum VoiceEvent {
    Listening,
    Partial { text: String },
    Final { text: String },
    /// Nothing usable was heard.
    Empty,
    Error { message: String },
}

static BUSY: AtomicBool = AtomicBool::new(false);
#[cfg(windows)]
static CURRENT: Mutex<Option<windows_future::IAsyncOperation<windows::Media::SpeechRecognition::SpeechRecognitionResult>>> = Mutex::new(None);
/// The newest partial phrase, used when you stop early.
static LAST_PARTIAL: Mutex<String> = Mutex::new(String::new());

fn emit(app: &AppHandle, e: VoiceEvent) {
    let _ = app.emit("voice", e);
}

/// Start listening on a background thread. Events arrive as `voice`.
pub fn start(app: &AppHandle) {
    if BUSY.swap(true, Ordering::SeqCst) {
        return;
    }
    let app = app.clone();
    std::thread::spawn(move || {
        emit(&app, VoiceEvent::Listening);
        let engine = crate::settings::load(&app).voice_engine;
        let mut out = if engine == "local" && crate::localvoice::installed(&app) { crate::localvoice::listen(&app) } else { listen(&app) };
        // If the Windows recognizer fails and the offline model is installed, use that instead.
        if engine != "local" && out.is_err() && crate::localvoice::installed(&app) {
            out = crate::localvoice::listen(&app);
        }
        // Windows sometimes reports "Unknown" on the first try; a fresh recognizer usually works.
        if matches!(&out, Err(m) if m.starts_with("Windows could not start listening")) {
            std::thread::sleep(std::time::Duration::from_millis(400));
            out = listen(&app);
        }
        BUSY.store(false, Ordering::SeqCst);
        if out.is_err() {
            crate::expand(&app); // show the error where it can be read
        }
        emit(&app, match out {
            Ok(t) if t.trim().is_empty() => VoiceEvent::Empty,
            Ok(t) => VoiceEvent::Final { text: t.trim().to_string() },
            Err(message) => VoiceEvent::Error { message },
        });
    });
}

/// Finish early: whatever was heard so far becomes the result.
pub fn stop() {
    crate::localvoice::STOP.store(true, Ordering::SeqCst);
    #[cfg(windows)]
    if let Some(op) = CURRENT.lock().unwrap().as_ref() {
        let _ = op.Cancel();
    }
}

#[cfg(windows)]
fn friendly(e: &windows::core::Error) -> String {
    match e.code().0 as u32 {
        0x8004_5509 | 0x8004_5508 => "Turn on Online speech recognition: Windows Settings > Privacy & security > Speech.".into(),
        0x8007_0005 | 0x8004_5510 => "Allow microphone access for desktop apps: Windows Settings > Privacy & security > Microphone.".into(),
        0x8004_5507 => "No microphone found.".into(),
        _ => format!("Speech recognition failed: {}", e.message()),
    }
}

#[cfg(windows)]
fn listen(app: &AppHandle) -> Result<String, String> {
    use windows::Foundation::{TimeSpan, TypedEventHandler};
    use windows::Media::SpeechRecognition::{
        SpeechRecognitionCompilationResult, SpeechRecognitionHypothesisGeneratedEventArgs, SpeechRecognitionResultStatus,
        SpeechRecognitionResult, SpeechRecognizer,
    };
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let run = || -> windows::core::Result<(SpeechRecognitionResultStatus, String)> {
        let rec = SpeechRecognizer::new()?;
        eprintln!("VOICE stage: recognizer created");
        let compiled: SpeechRecognitionCompilationResult = rec.CompileConstraintsAsync()?.get()?;
        eprintln!("VOICE stage: constraints compiled, status {}", compiled.Status()?.0);
        if compiled.Status()? != windows::Media::SpeechRecognition::SpeechRecognitionResultStatus::Success {
            return Ok((compiled.Status()?, String::new()));
        }
        let t = rec.Timeouts()?;
        t.SetInitialSilenceTimeout(TimeSpan { Duration: 60_000_000 })?; // 6 s to start talking
        t.SetEndSilenceTimeout(TimeSpan { Duration: 12_000_000 })?; // 1.2 s of quiet ends the phrase
        let handle = app.clone();
        rec.HypothesisGenerated(&TypedEventHandler::new(
            move |_, args: windows::core::Ref<SpeechRecognitionHypothesisGeneratedEventArgs>| {
                if let Some(a) = args.as_ref() {
                    if let Ok(h) = a.Hypothesis() {
                        if let Ok(text) = h.Text() {
                            *LAST_PARTIAL.lock().unwrap() = text.to_string();
                            emit(&handle, VoiceEvent::Partial { text: text.to_string() });
                        }
                    }
                }
                Ok(())
            },
        ))?;
        LAST_PARTIAL.lock().unwrap().clear();
        eprintln!("VOICE stage: listening");
        let op = rec.RecognizeAsync()?;
        *CURRENT.lock().unwrap() = Some(op.clone());
        let res: windows::core::Result<SpeechRecognitionResult> = op.get();
        *CURRENT.lock().unwrap() = None;
        match res {
            Ok(r) => {
                {
                    let line = format!("result status {} text {:?}", r.Status()?.0, r.Text()?.to_string());
                    eprintln!("VOICE {line}");
                    let _ = std::fs::write(std::env::temp_dir().join("opendive-voice.log"), line);
                }
                Ok((r.Status()?, r.Text()?.to_string()))
            }
            // Cancelled by `stop`: keep what was heard so far.
            Err(_) => Ok((SpeechRecognitionResultStatus::UserCanceled, LAST_PARTIAL.lock().unwrap().clone())),
        }
    };
    match run() {
        Ok((SpeechRecognitionResultStatus::Success, text)) => Ok(text),
        Ok((SpeechRecognitionResultStatus::TimeoutExceeded, _)) => Ok(String::new()),
        Ok((SpeechRecognitionResultStatus::UserCanceled, text)) => Ok(text),
        Ok((SpeechRecognitionResultStatus::MicrophoneUnavailable, _)) => {
            Err("The microphone is unavailable. Check Windows Settings > Privacy & security > Microphone.".into())
        }
        Ok((SpeechRecognitionResultStatus::NetworkFailure, _)) => Err("Speech recognition needs an internet connection.".into()),
        Ok((SpeechRecognitionResultStatus::TopicLanguageNotSupported | SpeechRecognitionResultStatus::GrammarLanguageMismatch, _)) => {
            Err("Your Windows speech language is not supported. Add it in Settings > Time & language > Speech.".into())
        }
        Ok((SpeechRecognitionResultStatus::PauseLimitExceeded, _)) => Ok(LAST_PARTIAL.lock().unwrap().clone()),
        Ok((SpeechRecognitionResultStatus::AudioQualityFailure, _)) => {
            Err("I could not hear you clearly. Try again a little closer to the microphone.".into())
        }
        Ok((SpeechRecognitionResultStatus::Unknown, _)) => Err(
            "Windows could not start listening. Check that a microphone is set as the default input device in Settings > System > Sound, then try again.".into(),
        ),
        Ok((other, _)) => Err(format!("Speech recognition stopped (code {}).", other.0)),
        Err(e) => {
            *CURRENT.lock().unwrap() = None;
            Err(friendly(&e))
        }
    }
}

#[cfg(not(windows))]
fn listen(_app: &AppHandle) -> Result<String, String> {
    Err("Speech input is only available on Windows.".into())
}
