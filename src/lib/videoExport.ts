// Subtitles as pictures for an editor such as DaVinci Resolve:
//  - "fcpxml": a transparent PNG per subtitle in a folder, and an FCPXML
//    timeline that places them, so each subtitle is its own clip;
//  - "prores": one ProRes 4444 file with alpha the length of the source.
// Both are drawn by render.ts, the same code as the preview.

import { writeFile, writeTextFile } from "@tauri-apps/plugin-fs";
import { api } from "./api";
import { draw, prepare } from "./render";
import type { Cue, Look, MediaInfo } from "./types";

export interface Rate {
  num: number;
  den: number;
}

const RATES: Rate[] = [
  { num: 24000, den: 1001 }, { num: 24, den: 1 }, { num: 25, den: 1 }, { num: 30000, den: 1001 },
  { num: 30, den: 1 }, { num: 48, den: 1 }, { num: 50, den: 1 }, { num: 60000, den: 1001 }, { num: 60, den: 1 },
];

/** The exact frame rate behind a probed one (29.97 is 30000/1001). */
export function frameRate(fps: number): Rate {
  if (!(fps > 0)) return { num: 25, den: 1 };
  for (const r of RATES) if (Math.abs(r.num / r.den - fps) < 0.005) return r;
  return { num: Math.round(fps * 1000), den: 1000 };
}

/** Picture size and rate to render at; audio-only files get 1080p25. */
export function videoFormat(info: MediaInfo | null) {
  const ok = info?.hasVideo && info.width > 0 && info.height > 0;
  return {
    width: ok ? info!.width : 1920,
    height: ok ? info!.height : 1080,
    rate: frameRate(ok ? info!.fps : 25),
  };
}

export interface FrameCue {
  file: string;
  start: number;
  end: number;
  text: string;
  lines: string[];
}

/** Cues on whole frames, without overlaps or empty ones. */
export function toFrames(cues: Cue[], rate: Rate): FrameCue[] {
  const out: FrameCue[] = [];
  let at = 0;
  for (const c of cues) {
    const start = Math.max(at, Math.round((c.start * rate.num) / rate.den));
    const end = Math.round((c.end * rate.num) / rate.den);
    if (end <= start || !c.lines.length) continue;
    out.push({ file: `${String(out.length + 1).padStart(4, "0")}.png`, start, end, text: c.lines.join(" "), lines: c.lines });
    at = end;
  }
  return out;
}

function join(dir: string, name: string) {
  const sep = dir.includes("\\") && !dir.includes("/") ? "\\" : "/";
  return dir.endsWith(sep) ? dir + name : dir + sep + name;
}

async function png(canvas: HTMLCanvasElement): Promise<Uint8Array> {
  const blob = await new Promise<Blob | null>((ok) => canvas.toBlob(ok, "image/png"));
  if (!blob) throw new Error("Could not draw the subtitle picture");
  return new Uint8Array(await blob.arrayBuffer());
}

/** Draw every cue (and an empty picture, blank.png) into dir. */
export async function writeFrames(
  dir: string,
  frames: FrameCue[],
  look: Look,
  width: number,
  height: number,
  onProgress?: (p: number) => void,
) {
  const p = await prepare(look);
  const canvas = document.createElement("canvas");
  canvas.width = width;
  canvas.height = height;
  const ctx = canvas.getContext("2d");
  if (!ctx) throw new Error("No canvas");
  draw(ctx, width, height, [], p);
  await writeFile(join(dir, "blank.png"), await png(canvas));
  for (let i = 0; i < frames.length; i++) {
    draw(ctx, width, height, frames[i].lines, p);
    await writeFile(join(dir, frames[i].file), await png(canvas));
    onProgress?.((i + 1) / frames.length);
  }
}

function esc(s: string) {
  return s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");
}

function fileUrl(path: string) {
  let p = path.replace(/\\/g, "/");
  if (!p.startsWith("/")) p = "/" + p; // C:/x -> /C:/x
  return "file://" + p.split("/").map(encodeURIComponent).join("/").replace(/^\/([A-Za-z])%3A/, "/$1:");
}

/** An FCPXML timeline with each subtitle picture as a clip and gaps between. */
export function toFcpxml(opts: {
  name: string;
  dir: string;
  frames: FrameCue[];
  total: number;
  width: number;
  height: number;
  rate: Rate;
}): string {
  const { rate, width, height } = opts;
  const t = (f: number) => (f === 0 ? "0s" : `${f * rate.den}/${rate.num}s`);
  const assets = opts.frames
    .map(
      (f, i) =>
        `    <asset id="a${i + 1}" name="${f.file}" start="0s" duration="0s" hasVideo="1" format="r2" videoSources="1">\n` +
        `      <media-rep kind="original-media" src="${esc(fileUrl(join(opts.dir, f.file)))}"/>\n` +
        `    </asset>`,
    )
    .join("\n");
  const spine: string[] = [];
  let at = 0;
  opts.frames.forEach((f, i) => {
    if (f.start > at) spine.push(`          <gap name="Gap" offset="${t(at)}" start="0s" duration="${t(f.start - at)}"/>`);
    const name = f.text.length > 40 ? f.text.slice(0, 39) + "…" : f.text;
    spine.push(`          <video ref="a${i + 1}" name="${esc(name)}" offset="${t(f.start)}" start="0s" duration="${t(f.end - f.start)}"/>`);
    at = f.end;
  });
  const total = Math.max(opts.total, at);
  if (total > at) spine.push(`          <gap name="Gap" offset="${t(at)}" start="0s" duration="${t(total - at)}"/>`);
  return `<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE fcpxml>
<fcpxml version="1.9">
  <resources>
    <format id="r1" name="Heankieli" frameDuration="${t(1)}" width="${width}" height="${height}"/>
    <format id="r2" name="FFVideoFormatRateUndefined" width="${width}" height="${height}"/>
${assets}
  </resources>
  <library>
    <event name="${esc(opts.name)}">
      <project name="${esc(opts.name)}">
        <sequence format="r1" duration="${t(total)}" tcStart="0s" tcFormat="NDF">
          <spine>
${spine.join("\n")}
          </spine>
        </sequence>
      </project>
    </event>
  </library>
</fcpxml>
`;
}

/** The folder of PNGs that goes with film.sv.subtitles.fcpxml */
export function framesFolder(fcpxmlPath: string) {
  return fcpxmlPath.replace(/\.fcpxml$/, "");
}

export async function exportFcpxml(out: string, info: MediaInfo | null, duration: number, cues: Cue[], look: Look, onProgress?: (p: number) => void) {
  const { width, height, rate } = videoFormat(info);
  const frames = toFrames(cues, rate);
  const dir = await api.overlayFramesDir(framesFolder(out));
  await writeFrames(dir, frames, look, width, height, onProgress);
  const name = out.split(/[\\/]/).pop()!.replace(/\.fcpxml$/, "");
  const total = Math.ceil((duration * rate.num) / rate.den);
  await writeTextFile(out, toFcpxml({ name, dir, frames, total, width, height, rate }));
}

export async function exportProres(out: string, info: MediaInfo | null, duration: number, cues: Cue[], look: Look, onProgress?: (stage: "draw" | "encode", p: number) => void) {
  const { width, height, rate } = videoFormat(info);
  const frames = toFrames(cues, rate);
  const dir = await api.overlayFramesDir(null);
  await writeFrames(dir, frames, look, width, height, (p) => onProgress?.("draw", p));
  const total = Math.max(1, Math.ceil((duration * rate.num) / rate.den), frames.length ? frames[frames.length - 1].end : 0);
  await api.renderOverlay(
    { dir, out, num: rate.num, den: rate.den, frames: total, cues: frames.map(({ file, start, end }) => ({ file, start, end })) },
    (p) => onProgress?.("encode", p),
  );
}
