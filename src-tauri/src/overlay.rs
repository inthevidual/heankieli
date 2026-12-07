//! Subtitles as pictures for compositing in an editor.
//!
//! The web view draws each subtitle as a transparent PNG the size of the
//! video (the same drawing as the preview). From those, ffmpeg makes one
//! ProRes 4444 file with alpha that runs the length of the source, to lay on
//! a track above the picture. The other export, an FCPXML that places the
//! PNGs themselves, is written by the web view.

use crate::media;
use serde::Deserialize;
use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::Mutex;

static CHILD: Mutex<Option<Child>> = Mutex::new(None);

/// A folder of frames: made if missing, emptied of the frames of an earlier
/// export (only files named like ours, nothing else is touched).
pub fn frames_dir(dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("Could not make {}: {e}", dir.display()))?;
    for e in std::fs::read_dir(dir).map_err(|e| e.to_string())?.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let ours = name == "blank.png"
            || name == "list.ffconcat"
            || name.strip_suffix(".png").is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()));
        if ours && e.path().is_file() {
            let _ = std::fs::remove_file(e.path());
        }
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Cue {
    /// file name inside the job's folder
    pub file: String,
    /// first frame shown
    pub start: u64,
    /// first frame after
    pub end: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Job {
    pub dir: String,
    pub out: String,
    /// frame rate num/den, e.g. 30000/1001
    pub num: u64,
    pub den: u64,
    pub frames: u64,
    pub cues: Vec<Cue>,
}

fn quote(p: &Path) -> String {
    format!("'{}'", p.to_string_lossy().replace('\'', r"'\''"))
}

/// The concat list: each picture with how long it stays. Durations are taken
/// between whole-frame boundaries rounded to microseconds, so the rounding
/// never adds up, and every picture opens at the frame rate so the times are
/// counted in frames. The fps filter then puts each change on its frame.
fn concat_list(job: &Job, dir: &Path) -> String {
    let us = |f: u64| (f as f64 * job.den as f64 / job.num as f64 * 1e6).round() as i64;
    let mut segs: Vec<(&str, u64)> = Vec::new();
    let mut at = 0;
    for c in &job.cues {
        if c.end <= c.start || c.start < at {
            continue;
        }
        if c.start > at {
            segs.push(("blank.png", at));
        }
        segs.push((&c.file, c.start));
        at = c.end;
    }
    if at < job.frames || segs.is_empty() {
        segs.push(("blank.png", at));
    }
    let mut s = String::from("ffconcat version 1.0\n");
    for (i, (file, start)) in segs.iter().enumerate() {
        let end = segs.get(i + 1).map(|x| x.1).unwrap_or(job.frames.max(start + 1));
        let d = us(end) - us(*start);
        let _ = writeln!(s, "file {}\noption framerate {}/{}\nduration {}.{:06}", quote(&dir.join(file)), job.num, job.den, d / 1_000_000, d % 1_000_000);
    }
    // the last entry is read up to its duration only when another follows
    let last = segs.last().map(|x| x.0).unwrap_or("blank.png");
    let _ = writeln!(s, "file {}\noption framerate {}/{}", quote(&dir.join(last)), job.num, job.den);
    s
}

pub fn render_prores(job: &Job, on_progress: impl Fn(f64)) -> Result<(), String> {
    let dir = PathBuf::from(&job.dir);
    let list = dir.join("list.ffconcat");
    std::fs::write(&list, concat_list(job, &dir)).map_err(|e| e.to_string())?;
    let out = PathBuf::from(&job.out);
    let tmp = out.with_extension("part.mov");
    let rate = format!("{}/{}", job.num, job.den);
    let total = job.frames as f64 * job.den as f64 / job.num as f64;

    let mut cmd = media::tool(media::ffmpeg()?);
    cmd.args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y", "-f", "concat", "-safe", "0", "-i"])
        .arg(&list)
        .args(["-vf", &format!("fps={rate},scale=out_color_matrix=bt709:out_range=tv,format=yuva444p10le")])
        .args(["-frames:v", &job.frames.to_string(), "-an"])
        .args(["-c:v", "prores_ks", "-profile:v", "4444", "-vendor", "apl0"])
        .args(["-color_primaries", "bt709", "-color_trc", "bt709", "-colorspace", "bt709"])
        .args(["-progress", "pipe:1", "-nostats", "-f", "mov"])
        .arg(&tmp);
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Could not run ffmpeg: {e}"))?;
    let stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    *CHILD.lock().unwrap() = Some(child);
    let err_thread = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = stderr.read_to_string(&mut s);
        s
    });
    for line in BufReader::new(stdout).lines().map_while(Result::ok) {
        if let Some(us) = line.strip_prefix("out_time_us=").and_then(|v| v.parse::<f64>().ok()) {
            if total > 0.0 {
                on_progress((us / 1e6 / total).clamp(0.0, 1.0));
            }
        }
    }
    let child = CHILD.lock().unwrap().take();
    let ok = match child {
        Some(mut c) => c.wait().map(|s| s.success()).unwrap_or(false),
        None => false, // killed by cancel()
    };
    let err = err_thread.join().unwrap_or_default();
    if !ok {
        let _ = std::fs::remove_file(&tmp);
        return Err(if err.trim().is_empty() { "cancelled".into() } else { format!("Could not make the subtitle video: {}", err.trim()) });
    }
    std::fs::rename(&tmp, &out).map_err(|e| e.to_string())?;
    Ok(())
}

pub fn cancel() {
    if let Some(mut c) = CHILD.lock().unwrap().take() {
        let _ = c.kill();
        let _ = c.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_fills_gaps_and_keeps_frames() {
        let job = Job {
            dir: "/x".into(),
            out: "/x/o.mov".into(),
            num: 25,
            den: 1,
            frames: 100,
            cues: vec![
                Cue { file: "0001.png".into(), start: 10, end: 20 },
                Cue { file: "0002.png".into(), start: 20, end: 30 },
            ],
        };
        let s = concat_list(&job, Path::new("/x"));
        let d: Vec<&str> = s.lines().filter_map(|l| l.strip_prefix("duration ")).collect();
        assert_eq!(d, ["0.400000", "0.400000", "0.400000", "2.800000"]);
        assert!(s.contains("'/x/blank.png'"));
    }

    /// Renders a real file with ffmpeg: `cargo test -- --ignored`
    #[test]
    #[ignore]
    fn prores_lands_on_frames() {
        let dir = std::env::temp_dir().join("heankieli-overlay-test");
        frames_dir(&dir).unwrap();
        for (name, c) in [("blank.png", "black@0.0"), ("0001.png", "white@0.5"), ("0002.png", "red@1.0")] {
            let ok = media::tool(media::ffmpeg().unwrap())
                .args(["-v", "error", "-y", "-f", "lavfi", "-i", &format!("color=c={c}:s=320x180,format=rgba"), "-frames:v", "1"])
                .arg(dir.join(name))
                .status()
                .unwrap();
            assert!(ok.success());
        }
        let out = dir.join("o.mov");
        let job = Job {
            dir: dir.to_string_lossy().into(),
            out: out.to_string_lossy().into(),
            num: 30000,
            den: 1001,
            frames: 200,
            cues: vec![
                Cue { file: "0001.png".into(), start: 7, end: 8 },
                Cue { file: "0002.png".into(), start: 100, end: 150 },
            ],
        };
        render_prores(&job, |_| {}).unwrap();
        let o = media::tool(media::ffmpeg().unwrap())
            .args(["-v", "error", "-i"])
            .arg(&out)
            .args(["-vf", "alphaextract", "-f", "framemd5", "-"])
            .output()
            .unwrap();
        let md5: Vec<String> = String::from_utf8_lossy(&o.stdout)
            .lines()
            .filter(|l| !l.starts_with('#'))
            .map(|l| l.rsplit(',').next().unwrap().trim().to_string())
            .collect();
        let mut runs: Vec<usize> = vec![];
        for (i, m) in md5.iter().enumerate() {
            if i == 0 || *m != md5[i - 1] {
                runs.push(1)
            } else {
                *runs.last_mut().unwrap() += 1
            }
        }
        assert_eq!(runs, [7, 1, 92, 50, 50]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
