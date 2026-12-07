//! Who is speaking, from a recording with one microphone per channel (such as
//! A1/A2 exported unmixed from the edit). Each word is put on the channel
//! that is clearly loudest while it is said; the layout then starts a new
//! subtitle when a new sentence comes from another microphone.
//!
//! The speaker file is lined up with the media by loudness, first as a whole
//! and then in blocks, so it may start a little earlier or later, or differ by
//! a few frames somewhere, without the labels going wrong.

use crate::media;
use serde::Deserialize;
use std::io::Read;
use std::process::Stdio;

/// Loudness frames per second.
const FPS: f64 = 100.0;
const RATE: usize = 8000;
const HOP: usize = RATE / FPS as usize;

/// Power per 10 ms for each channel of a file (linear, mean square).
fn power(path: &str, channels: usize) -> Result<Vec<Vec<f32>>, String> {
    let mut child = media::tool(media::ffmpeg()?)
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-i", path, "-map", "0:a:0", "-vn", "-sn", "-dn"])
        .args(["-ac", &channels.to_string(), "-ar", &RATE.to_string(), "-f", "f32le", "-acodec", "pcm_f32le", "pipe:1"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Could not run ffmpeg: {e}"))?;
    let mut out = child.stdout.take().unwrap();
    let mut err = child.stderr.take().unwrap();
    let err_thread = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = err.read_to_string(&mut s);
        s
    });
    let mut pw = vec![Vec::new(); channels];
    let mut acc = vec![0f64; channels];
    let (mut n, mut pending) = (0usize, Vec::<u8>::new());
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let k = out.read(&mut buf).map_err(|e| e.to_string())?;
        if k == 0 {
            break;
        }
        pending.extend_from_slice(&buf[..k]);
        let frame = 4 * channels;
        let whole = pending.len() / frame * frame;
        for s in pending[..whole].chunks_exact(frame) {
            for (c, a) in acc.iter_mut().enumerate() {
                let x = f32::from_le_bytes(s[4 * c..4 * c + 4].try_into().unwrap()) as f64;
                *a += x * x;
            }
            n += 1;
            if n == HOP {
                for (c, a) in acc.iter_mut().enumerate() {
                    pw[c].push((*a / HOP as f64) as f32);
                    *a = 0.0;
                }
                n = 0;
            }
        }
        pending.drain(..whole);
    }
    let ok = child.wait().map(|s| s.success()).unwrap_or(false);
    let e = err_thread.join().unwrap_or_default();
    if !ok {
        return Err(format!("Could not read {path}: {}", e.trim()));
    }
    Ok(pw)
}

fn db(p: f32) -> f32 {
    10.0 * (p + 1e-10).log10()
}

/// Correlation of a against b shifted by `off` frames, over a[from..to).
fn corr(a: &[f32], b: &[f32], off: isize, from: usize, to: usize) -> f32 {
    let (mut sa, mut sb, mut saa, mut sbb, mut sab, mut n) = (0f64, 0f64, 0f64, 0f64, 0f64, 0f64);
    for i in from..to {
        let j = i as isize + off;
        if j < 0 || j as usize >= b.len() {
            continue;
        }
        let (x, y) = (a[i] as f64, b[j as usize] as f64);
        sa += x;
        sb += y;
        saa += x * x;
        sbb += y * y;
        sab += x * y;
        n += 1.0;
    }
    if n < 10.0 {
        return -1.0;
    }
    let cov = sab / n - sa / n * (sb / n);
    let va = saa / n - (sa / n).powi(2);
    let vb = sbb / n - (sb / n).powi(2);
    if va <= 0.0 || vb <= 0.0 {
        return -1.0;
    }
    (cov / (va * vb).sqrt()) as f32
}

/// Offset (in frames, speaker file minus media) for each block of the media.
/// Blocks of 10 s; where a block does not match well (music the microphones
/// did not hear, say), the previous block's offset is kept.
pub fn align(mix: &[f32], spk: &[f32]) -> Vec<isize> {
    const BLOCK: usize = 1000;
    let mut global = (f32::MIN, 0isize);
    let step = (mix.len() / 20000).max(1); // coarse for long files
    for off in -500..=500 {
        let c = corr_strided(mix, spk, off, step);
        if c > global.0 {
            global = (c, off);
        }
    }
    let mut out = Vec::new();
    let mut last = global.1;
    let mut start = 0;
    while start < mix.len() {
        let end = (start + BLOCK).min(mix.len());
        let mut best = (f32::MIN, last);
        for off in global.1 - 100..=global.1 + 100 {
            let c = corr(mix, spk, off, start, end);
            if c > best.0 {
                best = (c, off);
            }
        }
        if best.0 > 0.6 {
            last = best.1;
        }
        out.push(last);
        start = end;
    }
    out
}

fn corr_strided(a: &[f32], b: &[f32], off: isize, step: usize) -> f32 {
    let idx: Vec<usize> = (0..a.len()).step_by(step).collect();
    let a2: Vec<f32> = idx.iter().map(|&i| a[i]).collect();
    let b2: Vec<f32> = idx
        .iter()
        .map(|&i| {
            let j = i as isize + off;
            if j >= 0 && (j as usize) < b.len() {
                b[j as usize]
            } else {
                f32::NAN
            }
        })
        .collect();
    let keep: Vec<(f32, f32)> = a2.into_iter().zip(b2).filter(|p| !p.1.is_nan()).collect();
    let (x, y): (Vec<f32>, Vec<f32>) = keep.into_iter().unzip();
    corr(&x, &y, 0, 0, x.len())
}

#[derive(Deserialize)]
pub struct Span {
    pub start: f64,
    pub end: f64,
}

/// One channel must be this much louder than the other for a word to count.
const MARGIN_DB: f32 = 6.0;

/// The channel each word comes from, or None when neither is clearly louder.
pub fn label(mix: &[f32], chans: &[Vec<f32>], words: &[Span]) -> Vec<Option<u8>> {
    let sum: Vec<f32> = (0..chans[0].len()).map(|i| db(chans.iter().map(|c| c[i]).sum())).collect();
    let mixdb: Vec<f32> = mix.iter().map(|&p| db(p)).collect();
    let offs = align(&mixdb, &sum);
    words
        .iter()
        .map(|w| {
            let a = (w.start * FPS) as usize;
            let b = ((w.end * FPS) as usize).max(a + 1);
            let off = offs.get(a / 1000).or(offs.last()).copied().unwrap_or(0);
            let mut p = vec![0f64; chans.len()];
            for t in a..b {
                let j = t as isize + off;
                if j < 0 {
                    continue;
                }
                for (c, ch) in chans.iter().enumerate() {
                    if let Some(&x) = ch.get(j as usize) {
                        p[c] += x as f64;
                    }
                }
            }
            let mut order: Vec<usize> = (0..p.len()).collect();
            order.sort_by(|&x, &y| p[y].total_cmp(&p[x]));
            let (top, next) = (p[order[0]], p.get(order.get(1).copied().unwrap_or(0)).copied().unwrap_or(0.0));
            if top <= 0.0 || db(top as f32) - db(next as f32) < MARGIN_DB {
                None
            } else {
                Some(order[0] as u8)
            }
        })
        .collect()
}

/// Read both files and label the words.
pub fn speakers(media_path: &str, speaker_path: &str, words: &[Span]) -> Result<Vec<Option<u8>>, String> {
    let mix = power(media_path, 1)?.remove(0);
    let chans = power(speaker_path, 2)?;
    Ok(label(&mix, &chans, words))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_words_by_the_louder_channel_after_a_shift() {
        // two speakers taking turns every second; the speaker file starts 0.3 s early
        let n = 1000;
        let talk = |i: usize, who: usize| if (i / 100) % 2 == who && (i % 100) < 80 { 0.1f32 } else { 1e-6 };
        let mix: Vec<f32> = (0..n).map(|i| talk(i, 0) + talk(i, 1)).collect();
        let chans: Vec<Vec<f32>> = (0..2).map(|c| (0..n + 30).map(|j| if j < 30 { 1e-6 } else { talk(j - 30, c) }).collect()).collect();
        let words: Vec<Span> = (0..10).map(|k| Span { start: k as f64 + 0.1, end: k as f64 + 0.6 }).collect();
        let l = label(&mix, &chans, &words);
        assert_eq!(l, (0..10).map(|k| Some((k % 2) as u8)).collect::<Vec<_>>());
    }
}
