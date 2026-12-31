"""Numbered synthetic video and in-memory side-by-side compositor samples."""
import base64
import statistics
import subprocess


def marker(n):
    # Guard cells check alignment. A second inverted row rejects blank / torn IDs.
    row = bytes([255, *(255 * ((n >> bit) & 1) for bit in range(8)), 0])
    return row + bytes(255 - x for x in row)


def generate(ffmpeg, path, fps, height):
    # Always number the same 256 source pictures. Change their timestamps
    # after compositing, so testsrc2's motion is independent of replay rate.
    width = height * 16 // 9
    subprocess.run([
        ffmpeg, "-nostdin", "-loglevel", "error", "-f", "lavfi", "-i",
        f"testsrc2=size={width}x{height}:rate=60", "-f", "rawvideo",
        "-pixel_format", "gray", "-video_size", "10x2", "-framerate", "60", "-i", "pipe:0",
        "-filter_complex", f"[1:v]scale={width}:{height//5}:flags=neighbor,format=yuv420p[id];"
        f"[0:v][id]overlay=0:0:shortest=1,settb=1/{fps},setpts=N",
        "-r", str(fps), "-frames:v", "256", "-an",
        "-c:v", "libx264", "-threads", "4", "-preset", "ultrafast", "-tune", "zerolatency",
        "-profile:v", "baseline", "-x264-params", "aud=1:repeat-headers=1:sliced-threads=0",
        "-g", "64", "-bf", "0", "-qp", "28", "-f", "h264", path,
    ], input=b"".join(map(marker, range(256))), check=True, timeout=40)


def read_id(pixels, offset):
    bits = []
    for x in range(offset + 8, offset + 160, 16):
        a, b = pixels[320 * 4 + x], pixels[320 * 13 + x]
        if min(a, b) > 64 or max(a, b) < 192:
            return None
        bits.append(int(a > b))
    if bits[0] != 1 or bits[-1] != 0:
        return None
    return sum(v << i for i, v in enumerate(bits[1:-1]))


def summarize(pairs, reverse):
    # Compare source indices *inside the same composite*. No clock alignment,
    # no comparison of drawImage return with estimated video display time.
    diffs = []
    for a, b in pairs:
        if a is None or b is None:
            continue
        ahead = ((a - b if reverse else b - a) + 128) % 256 - 128
        if abs(ahead) <= 12:  # reject ambiguous jumps, e.g. around an IDR restart
            diffs.append(ahead)
    result = dict(samples=len(pairs), valid=len(diffs),
                  canvas_newer=sum(x > 0 for x in diffs), same=diffs.count(0),
                  video_newer=sum(x < 0 for x in diffs))
    if diffs:
        result.update(mean_frames=round(statistics.mean(diffs), 3),
                      median_frames=statistics.median(diffs))
    return result


class Composite:
    """Only the isolated synthetic replay tab, after covering all viewer UI."""
    def __init__(self, page):
        self.cdp = page.context.new_cdp_session(page)
        self.images = bytearray()
        self.overflow = False
        self.count = 0
        self.cdp.on("Page.screencastFrame", self.collect)
        self.cdp.send("Page.startScreencast", {
            "format": "jpeg", "quality": 75, "maxWidth": 320, "maxHeight": 90,
        })

    def collect(self, event):
        if len(self.images) >= 32 << 20 or self.count >= 4096:
            self.overflow = True
            return
        self.images.extend(base64.b64decode(event["data"], validate=True))
        self.count += 1
        self.cdp.send("Page.screencastFrameAck", {"sessionId": event["sessionId"]})

    def stop(self):
        self.cdp.send("Page.stopScreencast")
        self.cdp.detach()

    def results(self, ffmpeg, reverse):
        if self.overflow or not self.count:
            raise RuntimeError("invalid composite sample volume")
        # Only reduce the marker bands, never persist or report an image.
        raw = subprocess.run([
            ffmpeg, "-nostdin", "-loglevel", "error", "-f", "image2pipe", "-c:v", "mjpeg",
            "-i", "pipe:0", "-vf", "scale=320:90,crop=320:18:0:0,format=gray",
            "-fps_mode", "passthrough", "-f", "rawvideo", "pipe:1"
        ], input=bytes(self.images), stdout=subprocess.PIPE, timeout=20, check=True).stdout
        self.images.clear()
        size = 320 * 18
        if len(raw) != size * self.count:
            raise RuntimeError("incomplete composite decode")
        rows = [raw[i:i + size] for i in range(0, len(raw), size)]
        return summarize([(read_id(row, 0), read_id(row, 160)) for row in rows], reverse)
