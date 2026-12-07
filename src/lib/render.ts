// Draws a subtitle onto a canvas. The player uses this for the preview and the
// video exports use it for their frames, so what is seen is what is saved.
//
// The geometry follows what the preview used to do in CSS: a block of lines
// centred near the bottom (3 % side margins), the lines left-aligned in it or
// each centred, a plate per line with 0.3 em side padding, 0.1 em between
// plates, and the text set on the line box with half-leading above and below.

import type { Look } from "./types";
import archivoUrl from "../assets/fonts/Archivo-Variable.ttf?url";

// Canvas only takes font-stretch keywords, but Archivo's width is set in whole
// percent. A face registered with a single stretch value is drawn at that
// width whatever stretch is asked for, so make one per width that is used.
const widthFaces = new Map<number, Promise<string>>();

function familyFor(look: Look): Promise<string> {
  if (look.font !== "Archivo" || look.width === 100) return Promise.resolve(look.font);
  const w = Math.round(look.width);
  let p = widthFaces.get(w);
  if (!p) {
    const name = `Archivo ${w}`;
    const face = new FontFace(name, `url(${archivoUrl})`, { weight: "100 900", stretch: `${w}%` });
    p = face.load().then((f) => {
      document.fonts.add(f);
      return name;
    });
    widthFaces.set(w, p);
  }
  return p;
}

export interface Prepared {
  look: Look;
  family: string;
}

/** Loads the fonts the look needs. Call before draw(). */
export async function prepare(look: Look): Promise<Prepared> {
  const family = await familyFor(look);
  try {
    await document.fonts.load(`${look.weight} 40px "${family}"`);
  } catch {
    /* falls back to Noto Sans */
  }
  return { look, family };
}

function mix(hex: string, k: number) {
  const n = parseInt(hex.slice(1), 16);
  return `rgb(${Math.round(((n >> 16) & 255) * k)},${Math.round(((n >> 8) & 255) * k)},${Math.round((n & 255) * k)})`;
}

function rgba(hex: string, a: number) {
  const n = parseInt(hex.slice(1), 16);
  return `rgba(${(n >> 16) & 255},${(n >> 8) & 255},${n & 255},${a})`;
}

/**
 * Draw the lines of one subtitle on a transparent picture of w × h pixels.
 * The canvas is cleared first.
 */
export function draw(ctx: CanvasRenderingContext2D, w: number, h: number, lines: string[], p: Prepared) {
  const L = p.look;
  ctx.clearRect(0, 0, w, h);
  if (!lines.length) return;

  const fontPx = (L.size / 100) * h;
  ctx.font = `${L.weight} ${fontPx}px "${p.family}", "Noto Sans", sans-serif`;
  ctx.textBaseline = "alphabetic";
  ctx.textAlign = "left";

  const box = L.background === "box";
  const pad = box ? fontPx * 0.3 : 0;
  const lh = fontPx * L.lineHeight;
  const gap = fontPx * 0.1;

  const m = ctx.measureText("Hg");
  const asc = m.fontBoundingBoxAscent ?? fontPx * 0.93;
  const desc = m.fontBoundingBoxDescent ?? fontPx * 0.24;
  const textW = lines.map((s) => ctx.measureText(s).width);
  const plateW = textW.map((x) => x + 2 * pad);
  const blockW = Math.max(...plateW);
  const blockH = lines.length * lh + (lines.length - 1) * gap;
  const blockX = (w - blockW) / 2;
  const blockY = h - (L.bottom / 100) * h - blockH;
  const s = Math.max(1, fontPx * 0.06);

  lines.forEach((line, i) => {
    const top = blockY + i * (lh + gap);
    const x = L.align === "left" ? blockX : blockX + (blockW - plateW[i]) / 2;
    if (box) {
      ctx.fillStyle = rgba(L.boxColor, L.boxOpacity);
      ctx.fillRect(x, top, plateW[i], lh);
    }
    const tx = x + pad;
    const base = top + (lh - (asc + desc)) / 2 + asc;

    if (L.shade) {
      // white shading to grey towards the baseline, with a soft shadow
      const g = ctx.createLinearGradient(0, base - asc, 0, base + desc);
      g.addColorStop(0.28, L.color);
      g.addColorStop(0.86, mix(L.color, 0.52));
      ctx.save();
      ctx.shadowColor = "rgba(0,0,0,0.8)";
      ctx.shadowOffsetY = 0.03 * fontPx;
      ctx.shadowBlur = 0.035 * fontPx;
      ctx.fillStyle = g;
      ctx.fillText(line, tx, base);
      ctx.restore();
      return;
    }
    if (L.background === "outline") {
      ctx.fillStyle = L.boxColor;
      for (let a = 0; a < 16; a++) {
        const r = (a / 16) * Math.PI * 2;
        ctx.fillText(line, tx + Math.cos(r) * s, base + Math.sin(r) * s);
      }
    } else if (L.background === "shadow") {
      // CSS draws the first shadow on top, so the second goes down first
      ctx.save();
      ctx.fillStyle = L.color;
      ctx.shadowColor = "rgba(0,0,0,0.8)";
      ctx.shadowBlur = s * 1.5;
      ctx.fillText(line, tx, base);
      ctx.shadowColor = "rgba(0,0,0,0.9)";
      ctx.shadowOffsetY = s;
      ctx.shadowBlur = s * 2.5;
      ctx.fillText(line, tx, base);
      ctx.restore();
    }
    ctx.fillStyle = L.color;
    ctx.fillText(line, tx, base);
  });
}
