import { describe, expect, it, vi } from "vitest";

vi.mock("@tauri-apps/plugin-fs", () => ({ writeFile: vi.fn(), writeTextFile: vi.fn() }));
vi.mock("./render", () => ({ draw: vi.fn(), prepare: vi.fn() }));

const { frameRate, toFrames, toFcpxml } = await import("./videoExport");

const cue = (start: number, end: number, ...lines: string[]) => ({ index: 0, from: 0, to: 0, start, end, lines }) as never;

describe("video export", () => {
  it("finds exact frame rates", () => {
    expect(frameRate(29.97002997)).toEqual({ num: 30000, den: 1001 });
    expect(frameRate(23.976)).toEqual({ num: 24000, den: 1001 });
    expect(frameRate(25)).toEqual({ num: 25, den: 1 });
    expect(frameRate(0)).toEqual({ num: 25, den: 1 });
  });

  it("puts cues on frames without overlap", () => {
    const f = toFrames([cue(1, 2.5, "a"), cue(2.49, 3, "b"), cue(4, 4.001, "c")], { num: 25, den: 1 });
    expect(f.map((x) => [x.file, x.start, x.end])).toEqual([["0001.png", 25, 63], ["0002.png", 63, 75]]);
  });

  it("writes an FCPXML with gaps and clips", () => {
    const rate = { num: 30000, den: 1001 };
    const frames = toFrames([cue(1, 2, "Hej & <du>")], rate);
    const x = toFcpxml({ name: "film", dir: "/m/film.sv.subtitles", frames, total: 120, width: 1920, height: 1080, rate });
    expect(x).toContain('frameDuration="1001/30000s"');
    expect(x).toContain('<gap name="Gap" offset="0s" start="0s" duration="30030/30000s"/>');
    expect(x).toContain('name="Hej &amp; &lt;du&gt;" offset="30030/30000s"');
    expect(x).toContain('src="file:///m/film.sv.subtitles/0001.png"');
    expect(x).toContain('<sequence format="r1" duration="120120/30000s"');
  });
});
