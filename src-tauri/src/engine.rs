//! Transcription with whisper.cpp.
//!
//! 1. The sound is decoded to 16 kHz mono (media::decode).
//! 2. Silero VAD finds the speech. Only the speech is sent to Whisper, joined
//!    with short silences, which keeps the model from inventing text in long
//!    pauses and saves time. Every timestamp is mapped back to the original.
//! 3. Whisper runs with DTW token timestamps, so each word gets its own time
//!    and the subtitle layout can be redone freely afterwards.

use crate::media;
use crate::models::{self, Dtw, ModelSpec};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter};

/// Progress (stage, 0..1) and live text (start, end, text) callbacks.
pub type OnProgress = Arc<dyn Fn(&str, f64) + Send + Sync>;
pub type OnSegment = Arc<dyn Fn(f64, f64, String) + Send + Sync>;
use whisper_rs::{
    DtwMode, DtwModelPreset, DtwParameters, FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters,
    WhisperVadContext, WhisperVadContextParams, WhisperVadParams,
};

#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Job {
    pub job_id: String,
    pub path: String,
    pub model_id: String,
    /// names and terms that help the model spell things right
    pub prompt: Option<String>,
}

#[derive(Serialize, Clone, Debug)]
pub struct Word {
    pub text: String,
    pub start: f64,
    pub end: f64,
    /// lowest token probability in the word, 0..1
    pub p: f32,
}

#[derive(Serialize, Clone, Debug)]
pub struct Segment {
    pub start: f64,
    pub end: f64,
    pub words: Vec<Word>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Transcript {
    pub language: String,
    pub model_id: String,
    pub model_name: String,
    pub duration: f64,
    pub segments: Vec<Segment>,
    pub elapsed: f64,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct Progress<'a> {
    job_id: &'a str,
    /// "loading", "decoding", "detecting", "transcribing"
    stage: &'a str,
    progress: f64,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct LiveSegment {
    job_id: String,
    start: f64,
    end: f64,
    text: String,
}

struct Loaded {
    id: String,
    gpu: bool,
    ctx: Arc<WhisperContext>,
}

static LOADED: Mutex<Option<Loaded>> = Mutex::new(None);

/// Set when the GPU failed once: later files go straight to the CPU.
static GPU_FAILED: AtomicBool = AtomicBool::new(false);

pub fn backend() -> &'static str {
    if cfg!(target_os = "macos") {
        "Metal"
    } else if cfg!(feature = "cuda") {
        "CUDA"
    } else if cfg!(feature = "vulkan") {
        "Vulkan"
    } else {
        "CPU"
    }
}

fn load(m: &ModelSpec, path: &str, gpu: bool) -> Result<Arc<WhisperContext>, String> {
    let mut slot = LOADED.lock().unwrap();
    if let Some(l) = slot.as_ref() {
        if l.id == m.id && l.gpu == gpu {
            return Ok(l.ctx.clone());
        }
    }
    // free the previous model before loading the next, they are large
    *slot = None;
    let preset = match m.dtw {
        Dtw::LargeV3 => DtwModelPreset::LargeV3,
        Dtw::LargeV3Turbo => DtwModelPreset::LargeV3Turbo,
        Dtw::Medium => DtwModelPreset::Medium,
    };
    let mut cp = WhisperContextParameters::default();
    cp.use_gpu(gpu);
    cp.flash_attn(false); // not compatible with DTW timestamps
    cp.dtw_parameters(DtwParameters { mode: DtwMode::ModelPreset { model_preset: preset }, ..Default::default() });
    log::info!("loading {} ({})", m.name, if gpu { backend() } else { "CPU" });
    let ctx = WhisperContext::new_with_params(path, cp).map_err(|e| with_log(format!("Could not load the model: {e:?}")))?;
    let ctx = Arc::new(ctx);
    *slot = Some(Loaded { id: m.id.to_string(), gpu, ctx: ctx.clone() });
    Ok(ctx)
}

pub fn unload() {
    *LOADED.lock().unwrap() = None;
}

/// An error message with whisper.cpp's own warnings, and where the full log is.
fn with_log(msg: String) -> String {
    let recent = crate::applog::recent();
    let mut s = msg;
    if !recent.is_empty() {
        s += &format!("\n\n{recent}");
    }
    if let Some(p) = crate::applog::path() {
        s += &format!("\n\nLog: {}", p.display());
    }
    s
}

/// A stretch of speech: where it sits in the audio sent to Whisper and where in the original.
#[derive(Clone, Copy, Debug)]
struct Piece {
    proc_start: f64,
    orig_start: f64,
    len: f64,
}

const GAP: f64 = 0.4; // silence put between pieces

/// Pauses in the speech, at least MIN_PAUSE long, found from loudness: 30 ms
/// windows every 10 ms, quiet when below a level 35 % of the way from the
/// noise floor (10th percentile) to loud speech (95th percentile), in dB. The
/// speech detector only marks pauses of 1.5 s or more, and Whisper's word end
/// times are not reliable, so without this a word runs on to the next one and
/// subtitles cannot leave the screen in a pause.
const MIN_PAUSE: f64 = 0.2;

fn pauses(audio: &[f32], sr: f64) -> Vec<(f64, f64)> {
    let (win, hop) = ((0.03 * sr) as usize, (0.01 * sr) as usize);
    if audio.len() < win || hop == 0 {
        return vec![];
    }
    let db: Vec<f32> = (0..=(audio.len() - win) / hop)
        .map(|k| {
            let w = &audio[k * hop..k * hop + win];
            let ms = w.iter().map(|x| x * x).sum::<f32>() / win as f32;
            10.0 * (ms + 1e-12).log10()
        })
        .collect();
    let mut sorted = db.clone();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let pct = |p: f64| sorted[((sorted.len() - 1) as f64 * p) as usize];
    let (floor, loud) = (pct(0.10), pct(0.95));
    let thr = floor + 0.35 * (loud - floor);
    let t = |k: usize| k as f64 * 0.01 + 0.015; // window centre
    let mut out = Vec::new();
    let mut k = 0;
    while k < db.len() {
        if db[k] < thr {
            let j = (k..db.len()).find(|&j| db[j] >= thr).unwrap_or(db.len());
            if t(j) - t(k) >= MIN_PAUSE {
                out.push((t(k), t(j)));
            }
            k = j;
        } else {
            k += 1;
        }
    }
    out
}

/// A word ends where a pause starts inside it, and starts where a pause it
/// begins in ends.
fn fit_to_pauses(words: &mut [Word], quiet: &[(f64, f64)]) {
    for w in words.iter_mut() {
        let lo = quiet.partition_point(|p| p.1 <= w.start);
        for &(a, b) in &quiet[lo..] {
            if a >= w.end {
                break;
            }
            if a <= w.start && b > w.start && b < w.end - 0.05 {
                w.start = b; // began in a pause
            } else if a > w.start {
                w.end = a.max(w.start + 0.05); // a pause starts inside the word
                break;
            }
        }
    }
}

fn map_time(t: f64, pieces: &[Piece]) -> f64 {
    if pieces.is_empty() {
        return t;
    }
    // last piece starting at or before t
    let i = pieces.partition_point(|p| p.proc_start <= t).saturating_sub(1);
    let p = pieces[i];
    p.orig_start + (t - p.proc_start).clamp(0.0, p.len)
}

fn speech_pieces(vad_path: Option<&std::path::Path>, audio: &[f32]) -> Result<Option<Vec<(f64, f64)>>, String> {
    let Some(path) = vad_path else { return Ok(None) };
    let mut cp = WhisperVadContextParams::new();
    cp.set_n_threads(num_threads());
    cp.set_use_gpu(false); // tiny model, CPU is fast and avoids a second GPU context
    let mut vad = WhisperVadContext::new(&path.to_string_lossy(), cp).map_err(|e| format!("VAD: {e:?}"))?;
    let mut vp = WhisperVadParams::new();
    vp.set_threshold(0.45);
    vp.set_min_speech_duration(200);
    vp.set_min_silence_duration(600);
    vp.set_speech_pad(250);
    let segs = vad.segments_from_samples(vp, audio).map_err(|e| format!("VAD: {e:?}"))?;
    let total = audio.len() as f64 / media::SAMPLE_RATE as f64;
    let mut out: Vec<(f64, f64)> = Vec::new();
    for s in segs {
        let (a, b) = ((s.start as f64 / 100.0).max(0.0), (s.end as f64 / 100.0).min(total));
        if b <= a {
            continue;
        }
        match out.last_mut() {
            // keep natural pauses up to 1.5 s as they are
            Some(last) if a - last.1 < 1.5 => last.1 = b,
            _ => out.push((a, b)),
        }
    }
    Ok(Some(out))
}

fn num_threads() -> i32 {
    std::thread::available_parallelism().map(|n| n.get().min(8) as i32).unwrap_or(4)
}

pub fn transcribe(app: &AppHandle, job: &Job, cancel: Arc<AtomicBool>) -> Result<Transcript, String> {
    let m = models::spec(&job.model_id).ok_or("Unknown model")?;
    if !models::is_installed(app, m) {
        return Err(format!("{} is not downloaded yet.", m.name));
    }
    let model_path = models::model_path(app, m)?;
    let vad_path = models::spec("vad")
        .filter(|v| models::is_installed(app, v))
        .and_then(|v| models::model_path(app, v).ok());
    let (a1, a2) = (app.clone(), app.clone());
    let (id1, id2) = (job.job_id.clone(), job.job_id.clone());
    let on_progress: OnProgress = Arc::new(move |stage, progress| {
        let _ = a1.emit("transcribe-progress", Progress { job_id: &id1, stage, progress });
    });
    let on_segment: OnSegment = Arc::new(move |start, end, text| {
        let _ = a2.emit("transcribe-segment", LiveSegment { job_id: id2.clone(), start, end, text });
    });
    run(m, &model_path, vad_path.as_deref(), job, cancel, on_progress, on_segment)
}

/// The transcription itself, independent of the app (also used by the CLI example).
pub fn run(
    m: &ModelSpec,
    model_path: &std::path::Path,
    vad_path: Option<&std::path::Path>,
    job: &Job,
    cancel: Arc<AtomicBool>,
    on_progress: OnProgress,
    on_segment: OnSegment,
) -> Result<Transcript, String> {
    let started = std::time::Instant::now();
    let emit = |stage: &str, progress: f64| on_progress(stage, progress);

    let info = media::probe(&job.path)?;

    emit("decoding", 0.0);
    let audio = media::decode(&job.path, &cancel, |secs| {
        if info.duration > 0.0 {
            emit("decoding", (secs / info.duration).min(1.0));
        }
    })?;
    let total = audio.len() as f64 / media::SAMPLE_RATE as f64;

    emit("detecting", 0.0);
    let speech = speech_pieces(vad_path, &audio)?;
    if cancel.load(Ordering::Relaxed) {
        return Err("cancelled".into());
    }

    // Build the audio Whisper hears, and the map back to the original.
    let sr = media::SAMPLE_RATE as f64;
    let (input, pieces): (Vec<f32>, Vec<Piece>) = match &speech {
        None => (audio.clone(), vec![Piece { proc_start: 0.0, orig_start: 0.0, len: total }]),
        Some(list) if list.is_empty() => {
            return Ok(Transcript {
                language: m.language.into(),
                model_id: m.id.into(),
                model_name: m.name.into(),
                duration: total,
                segments: vec![],
                elapsed: started.elapsed().as_secs_f64(),
            })
        }
        Some(list) => {
            let mut buf = Vec::with_capacity(audio.len());
            let mut pieces = Vec::new();
            for &(a, b) in list {
                let (ia, ib) = ((a * sr) as usize, ((b * sr) as usize).min(audio.len()));
                if ib <= ia {
                    continue;
                }
                pieces.push(Piece { proc_start: buf.len() as f64 / sr, orig_start: a, len: (ib - ia) as f64 / sr });
                buf.extend_from_slice(&audio[ia..ib]);
                buf.extend(std::iter::repeat_n(0.0f32, (GAP * sr) as usize));
            }
            (buf, pieces)
        }
    };
    let quiet = pauses(&audio, sr);
    drop(audio);

    let accurate = m.quality == "accurate";
    let strategy = if accurate {
        SamplingStrategy::BeamSearch { beam_size: 5, patience: -1.0 }
    } else {
        SamplingStrategy::Greedy { best_of: 5 }
    };
    let prompt = job.prompt.clone().unwrap_or_default();
    let make_params = || {
    let mut params = FullParams::new(strategy.clone());
    params.set_n_threads(num_threads());
    params.set_language(Some(m.language));
    params.set_translate(false);
    params.set_token_timestamps(true);
    params.set_suppress_nst(true);
    params.set_print_special(false);
    params.set_print_progress(false);
    params.set_print_realtime(false);
    params.set_print_timestamps(false);
    if !prompt.trim().is_empty() {
        params.set_initial_prompt(prompt.trim());
    }

    {
        let on_progress = on_progress.clone();
        params.set_progress_callback_safe(move |p: i32| on_progress("transcribing", (p as f64 / 100.0).clamp(0.0, 1.0)));
    }
    {
        let pieces = pieces.clone();
        let on_segment = on_segment.clone();
        params.set_segment_callback_safe_lossy(move |d: whisper_rs::SegmentCallbackData| {
            on_segment(
                map_time(d.start_timestamp as f64 / 100.0, &pieces),
                map_time(d.end_timestamp as f64 / 100.0, &pieces),
                d.text.trim().to_string(),
            )
        });
    }
    {
        // whisper-rs 0.16's set_abort_callback_safe stores the closure as a
        // Box<dyn FnMut() -> bool> but its trampoline reads it back as the
        // closure's own type, so a plain closure is called through a wrong
        // pointer and answers "abort" at random. Metal asks during the
        // encoder, which then failed with error -6. Handing it a boxed
        // closure makes the two types the same.
        let cancel = cancel.clone();
        let abort: Box<dyn FnMut() -> bool> = Box::new(move || cancel.load(Ordering::Relaxed));
        params.set_abort_callback_safe::<_, Box<dyn FnMut() -> bool>>(abort);
    }

    params
    };

    // The GPU first; if it fails (out of memory, a Metal or Vulkan feature the
    // machine lacks...), the same file again on the CPU, slower but it works.
    let mut gpu = !GPU_FAILED.load(Ordering::Relaxed) && backend() != "CPU";
    let (ctx, state) = loop {
        crate::applog::clear_recent();
        emit("loading", 0.0);
        let ctx = match load(m, &model_path.to_string_lossy(), gpu) {
            Ok(c) => c,
            Err(e) if gpu => {
                log::warn!("{e}; trying the CPU");
                GPU_FAILED.store(true, Ordering::Relaxed);
                unload();
                gpu = false;
                continue;
            }
            Err(e) => return Err(e),
        };
        let mut state = ctx.create_state().map_err(|e| with_log(format!("Could not start the model: {e:?}")))?;
        emit("transcribing", 0.0);
        let result = state.full(make_params(), &input);
        if cancel.load(Ordering::Relaxed) {
            return Err("cancelled".into());
        }
        match result {
            Ok(_) => break (ctx, state),
            Err(e) if gpu => {
                log::warn!("transcription on the {} failed ({e:?}); trying the CPU", backend());
                GPU_FAILED.store(true, Ordering::Relaxed);
                drop(state);
                drop(ctx);
                unload();
                gpu = false;
            }
            Err(e) => return Err(with_log(format!("Transcription failed: {e:?}"))),
        }
    };

    let eot = ctx.token_eot();
    let mut segments = Vec::new();
    for seg in state.as_iter() {
        let s_start = seg.start_timestamp() as f64 / 100.0;
        let s_end = seg.end_timestamp() as f64 / 100.0;
        // (bytes, start, last-token end, min p)
        let mut raw: Vec<(Vec<u8>, f64, f64, f32)> = Vec::new();
        for i in 0..seg.n_tokens() {
            let Some(tok) = seg.get_token(i) else { continue };
            if tok.token_id() >= eot {
                continue; // timestamps and other special tokens
            }
            let Ok(bytes) = tok.to_bytes() else { continue };
            if bytes.is_empty() {
                continue;
            }
            let d = tok.token_data();
            let t = if d.t_dtw >= 0 { d.t_dtw as f64 / 100.0 } else { d.t0 as f64 / 100.0 };
            let t_end = (d.t1 as f64 / 100.0).max(t);
            let starts_word = bytes[0] == b' ' || raw.is_empty();
            // punctuation and pieces of a word stay with the word they belong to
            if starts_word && !is_punct_only(bytes) {
                raw.push((bytes.to_vec(), t, t_end, tok.token_probability()));
            } else if let Some(last) = raw.last_mut() {
                last.0.extend_from_slice(bytes);
                last.2 = last.2.max(t_end);
                if !is_punct_only(bytes) {
                    last.3 = last.3.min(tok.token_probability());
                }
            } else {
                raw.push((bytes.to_vec(), t, t_end, tok.token_probability()));
            }
        }

        let mut words: Vec<Word> = Vec::new();
        for (k, (bytes, t, t_end, p)) in raw.iter().enumerate() {
            let text = String::from_utf8_lossy(bytes).trim().to_string();
            if text.is_empty() {
                continue;
            }
            let start = t.clamp(s_start, s_end);
            let next = raw.get(k + 1).map(|r| r.1.clamp(s_start, s_end)).unwrap_or(s_end);
            let chars = text.chars().count() as f64;
            let natural = start + 0.25 + 0.085 * chars;
            // whisper's token end times are unreliable; the next word's start and the
            // word's length are better guides
            let _ = t_end;
            let end = natural.min(next - 0.02).max(start + 0.05);
            words.push(Word { text, start, end, p: *p });
        }
        // map back to the original timeline
        for w in &mut words {
            w.start = map_time(w.start, &pieces);
            w.end = map_time(w.end, &pieces).max(w.start + 0.05);
        }
        fit_to_pauses(&mut words, &quiet);
        if words.is_empty() || is_noise_segment(&words) {
            continue;
        }
        segments.push(Segment {
            start: words.first().unwrap().start,
            end: words.last().unwrap().end,
            words,
        });
    }

    Ok(Transcript {
        language: m.language.into(),
        model_id: m.id.into(),
        model_name: m.name.into(),
        duration: total,
        segments,
        elapsed: started.elapsed().as_secs_f64(),
    })
}

fn is_punct_only(bytes: &[u8]) -> bool {
    let s = String::from_utf8_lossy(bytes);
    let t = s.trim();
    !t.is_empty() && t.chars().all(|c| !c.is_alphanumeric())
}

/// Whisper's classic inventions in silence or music.
fn is_noise_segment(words: &[Word]) -> bool {
    let text: String = words.iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ").to_lowercase();
    let t = text.trim_matches(|c: char| !c.is_alphanumeric());
    const JUNK: &[&str] = &[
        "textning.nu",
        "svensktextning.nu",
        "undertexter från amara.org-gemenskapen",
        "thanks for watching",
        "thank you for watching",
        "subtitles by the amara.org community",
        "tack för att du tittade",
        "tack för att ni tittade",
    ];
    if JUNK.iter().any(|j| t.contains(j)) {
        return true;
    }
    // bracketed sound labels like [Musik] or (applåder)
    let raw: String = words.iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ");
    let r = raw.trim();
    (r.starts_with('[') && r.ends_with(']')) || (r.starts_with('(') && r.ends_with(')')) || r.chars().all(|c| c == '♪' || c.is_whitespace())
}


#[cfg(test)]
mod tests {
    use super::*;

    fn w(text: &str, start: f64, end: f64) -> Word {
        Word { text: text.into(), start, end, p: 1.0 }
    }

    #[test]
    fn finds_a_pause_between_tones() {
        let sr = 16_000.0;
        let tone = |secs: f64| (0..(secs * sr) as usize).map(|i| (i as f32 * 0.05).sin() * 0.3).collect::<Vec<f32>>();
        let mut a = tone(1.0);
        a.extend(std::iter::repeat_n(0.0005f32, (0.5 * sr) as usize));
        a.extend(tone(1.0));
        let p = pauses(&a, sr);
        assert_eq!(p.len(), 1);
        assert!((p[0].0 - 1.0).abs() < 0.04 && (p[0].1 - 1.5).abs() < 0.04, "{p:?}");
    }

    #[test]
    fn words_stop_at_pauses() {
        let mut ws = vec![w("hej", 0.0, 1.98), w("då", 2.0, 2.5), w("nu", 3.0, 3.6)];
        fit_to_pauses(&mut ws, &[(0.6, 1.9), (2.7, 3.2)]);
        assert_eq!((ws[0].start, ws[0].end), (0.0, 0.6));
        assert_eq!((ws[1].start, ws[1].end), (2.0, 2.5));
        assert_eq!((ws[2].start, ws[2].end), (3.2, 3.6));
    }
}
