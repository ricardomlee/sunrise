"""Paired offline quality check, using the host's D3D11 encoder. Python 3.10+."""
import argparse
import hashlib
import json
import math
import statistics
import subprocess as sp
import tempfile
from pathlib import Path

PIXELS = 1920 * 1080
I420 = PIXELS * 3 // 2
RATES = [(60, 24), (120, 45), (60, 8)]


def stats(path, key, frames):
    rows = [dict(f.split(":", 1) for f in row.split() if ":" in f)
            for row in path.read_text().splitlines()]
    if [int(row["n"]) for row in rows] != list(range(1, frames + 1)):
        raise ValueError("misaligned or truncated decoded sequence")
    values = [float(row[key]) for row in rows]
    if not all(math.isfinite(x) for x in values):
        raise ValueError("non-finite frame metric")
    return values


def score(ffmpeg, reference, packet, fps, frames, vmaf):
    # Align by decoded picture number and require exact counts on both inputs.
    # Each branch measures the full reconstructed picture against the same I420.
    filters = ["psnr=stats_file=psnr.txt", "ssim=stats_file=ssim.txt"]
    if vmaf:
        filters.append("libvmaf=log_fmt=json:log_path=vmaf.json:n_threads=4")
    graph = []
    for i, name in enumerate(["dec", "ref"]):
        outs = "".join(f"[{name}{j}]" for j in range(len(filters)))
        graph.append(f"[{i}:v]settb=1/{fps},setpts=N,split={len(filters)}{outs}")
    for j, metric in enumerate(filters):
        graph.append(f"[dec{j}][ref{j}]{metric}:shortest=1:repeatlast=0[out{j}]")
    maps = [item for j in range(len(filters)) for item in ("-map", f"[out{j}]")]
    with tempfile.TemporaryDirectory() as folder:
        root = Path(folder)
        sp.run([*ffmpeg, "-xerror", "-f", "h264", "-i", "pipe:0", *reference,
                "-filter_complex", ";".join(graph), *maps, "-f", "null", "-"],
               cwd=root, input=packet, check=True, timeout=90)
        y = stats(root / "psnr.txt", "mse_y", frames)
        s = stats(root / "ssim.txt", "All", frames)
        p05 = math.ceil(frames * .05) - 1
        result = {"psnr_y": round(10 * math.log10(255 ** 2 / statistics.mean(y)), 4),
                  "ssim": round(statistics.mean(s), 7), "ssim_p05": sorted(s)[p05]}
        if vmaf:
            rows = json.loads((root / "vmaf.json").read_text())["frames"]
            if [row["frameNum"] for row in rows] != list(range(frames)):
                raise ValueError("incomplete VMAF data")
            values = [row["metrics"]["vmaf"] for row in rows]
            result.update(vmaf=round(statistics.mean(values), 4),
                          vmaf_p05=round(sorted(values)[p05], 4))
        return result


def match_rate(encode, baseline, initial, rate):
    # Fix P2. Select the closest P3 by size alone, before scoring either.
    best, goal = initial, len(baseline)
    current = rate * 1000
    low, high = current * 3 // 4, current * 5 // 4
    packet = initial
    tried = set()
    for _ in range(5):
        if abs(len(best) - goal) / goal <= .003:
            break
        tried.add(current)
        if len(packet) > goal:
            high = current
        else:
            low = current
        current = round(current * goal / len(packet))
        if not low < current < high or current in tried:
            current = (low + high) // 2
        if current in tried:
            break
        packet = encode("p3", current)
        if abs(len(packet) - goal) < abs(len(best) - goal):
            best = packet
    return best


def run(ffmpeg, bench, clip, vmaf=False, match=False, web=False):
    frames, remainder = divmod(clip.stat().st_size, I420)
    if remainder or not 60 <= frames <= 120 or not clip.is_file():
        raise ValueError("expected 60 to 120 whole 1920x1080 I420 frames")
    common = [str(ffmpeg.resolve(strict=True)), "-nostdin", "-loglevel", "error"]
    digest = hashlib.sha256()
    with clip.open("rb") as file:
        while chunk := file.read(1024 * 1024):
            digest.update(chunk)
    bench = str(bench.resolve(strict=True))
    for fps, rate in RATES:
        reference = ["-f", "rawvideo", "-pixel_format", "yuv420p", "-video_size",
                     "1920x1080", "-framerate", str(fps), "-i", str(clip.resolve())]
        probes = []
        timings = {}

        def encode(preset, kbps):
            # Explicit byte pipes also work in Windows PowerShell 5.1.
            matrix = "bt709" if web else "bt601"
            with sp.Popen([*common, *reference, "-vf",
                           f"scale=in_range=tv:in_color_matrix={matrix}:out_range=pc,format=bgra",
                           "-f", "rawvideo", "pipe:1"], stdout=sp.PIPE) as raw:
                try:
                    result = sp.run([bench, "quality-web" if web else "quality", preset,
                                     str(fps), f"{kbps}k", str(frames)], stdin=raw.stdout,
                                    stdout=sp.PIPE, stderr=sp.PIPE if web else None, check=True, timeout=60)
                    data = result.stdout
                    if web:
                        timings[preset, kbps] = json.loads(result.stderr)
                finally:
                    raw.stdout.close()
                if raw.wait(timeout=10) or not data:
                    raise RuntimeError("BGRA conversion or encode failed")
            probes.append((preset, kbps, len(data)))
            return data

        order = ["p3", "p2"] if fps == 120 else ["p2", "p3"]
        streams = {p: encode(p, rate * 1000) for p in order}
        if match:
            streams["p3"] = match_rate(encode, streams["p2"], streams["p3"], rate)
        rows = []
        for preset, data in streams.items():
            kbps = next(k for p, k, n in probes if p == preset and n == len(data))
            row = dict(preset=preset, target_kbps=kbps, bytes=len(data),
                       mbps=round(len(data)*8*fps/frames/1e6, 5))
            row.update(score(common, reference, data, fps, frames, vmaf))
            row.update(timings.get((preset, kbps), {}))
            rows.append(row)
        p2, p3 = sorted(rows, key=lambda r: r["preset"])
        delta = (p2["bytes"] / p3["bytes"] - 1) * 100
        print(json.dumps(dict(sha256=digest.hexdigest(), frames=frames, fps=fps, target=rate,
                              p2=p2, p3=p3, encodes=len(probes), rate_delta_pct=round(delta, 3),
                              within_2pct=abs(delta) <= 2), allow_nan=False), flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("clip", type=Path)
    parser.add_argument("--ffmpeg", type=Path, required=True)
    parser.add_argument("--bench", type=Path,
                        default=Path("target/release/sunrise-media-engine.exe"))
    parser.add_argument("--vmaf", action="store_true")
    parser.add_argument("--web", action="store_true", help="Use the Web SDR encoder and a BT.709 source")
    parser.add_argument("--match", action="store_true",
                        help="Tune P3 to the actual P2 byte count in up to five extra encodes")
    args = parser.parse_args()
    run(args.ffmpeg, args.bench, args.clip, args.vmaf, args.match, args.web)
