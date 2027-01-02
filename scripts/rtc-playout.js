// Local Playwright instrumentation only. Never export SDP, endpoint
// identifiers, absolute timestamps, or pixels from the test tab.
(() => {
    let pc, finish, observeDraw;
    // Playwright-only observation of completed draws on the actual RTC canvas.
    // Only retain timings and RTP timestamps, never the frame itself.
    const timeline = window.sunriseTrace ? [] : null;
    let current, pending = false;
    if (timeline) {
        const keys = ["packetsReceived", "packetsLost", "framesReceived", "framesDecoded",
            "framesDropped", "jitterBufferEmittedCount", "keyFramesDecoded", "pliCount",
            "nackCount", "freezeCount", "totalDecodeTime", "totalAssemblyTime"];
        window.readTrace = () => ({keys, timeline});
        setInterval(async () => {
            const track = current;
            if (!track || pending || pc.connectionState !== "connected") return;
            pending = true;
            try {
                const stats = await pc.getStats();
                const s = Array.from(stats.values()).find(r =>
                    r.type === "inbound-rtp" && r.kind === "video");
                if (s && track === current) {
                    track.power_efficient = s.powerEfficientDecoder ?? null;
                    track.decoder = ["D3D11VideoDecoder","FFmpegVideoDecoder","OpenH264",
                        "ExternalDecoder", "MojoVideoDecoder","libvpx"].includes(s.decoderImplementation)
                        ? s.decoderImplementation : "other";
                    track.counters.push([round(performance.now()), ...keys.map(k=>s[k] ?? null)]);
                }
            } finally {
                pending = false;
            }
        }, 40);
        if (PerformanceObserver.supportedEntryTypes.includes("longtask")) {
            new PerformanceObserver(list => {
                for (const e of list.getEntries())
                    current?.tasks.push([round(e.startTime), round(e.duration)]);
            }).observe({type:"longtask"});
        }
    }
    const draw = CanvasRenderingContext2D.prototype.drawImage;
    CanvasRenderingContext2D.prototype.drawImage = function (...args) {
        const visible = this.canvas.id === "rtc-canvas" && !this.canvas.hidden;
        const start = current && visible ? performance.now() : null;
        const result = Reflect.apply(draw, this, args);
        if (visible) {
            const end = performance.now();
            observeDraw?.(end);
            if (start !== null && args[0] instanceof VideoFrame) {
                const stamp = args[0].metadata?.().rtpTimestamp;
                if (Number.isFinite(stamp)) current.draws.push([stamp, round(start), round(end)]);
            }
        }
        return result;
    };
    window.RTCPeerConnection = class extends window.RTCPeerConnection {
        constructor(...args) {
            super(...args);
            pc = this;
            if (timeline) {
                current = {draws: [], counters: [], tasks: [], arrivals: []};
                timeline.push(current);
            }
        }
    };
    // Only the page under test is affected. The viewer must detect
    // the closure and negotiate a new peer without a button click.
    window.interruptRtc = closePeer => {
        if (pc.connectionState !== "connected" || document.body.dataset.state !== "live")
            throw Error("missing active RTC peer");
        const start = performance.now(), previous = pc;
        window.recoveryMs = null;
        new MutationObserver((_, watcher) => {
            if (document.body.dataset.state !== "live") return;
            watcher.disconnect();
            if (previous !== pc && pc.connectionState === "connected")
                window.recoveryMs = performance.now() - start;
        }).observe(document.body, {attributes: true, attributeFilter: ["data-state"]});
        if (closePeer) previous.close();
    };
    const uri = "http://www.webrtc.org/experiments/rtp-hdrext/playout-delay";
    const negotiated = sdp => sdp.split(/\r?\n/).some(line =>
        line.startsWith("a=extmap:") && line.split(/\s+/)[1] === uri);
    const finite = Number.isFinite;
    const round = x => Math.round(x * 1000) / 1000;
    function summary(a) {
        if (!a.length) return null;
        a.sort((x, y) => x - y);
        const n = a.length;
        return [n, round(a.reduce((s, x) => s + x, 0) / n),
            round((a[(n - 1) >> 1] + a[n >> 1]) / 2), round(a[Math.ceil(n * .95) - 1])];
    }
    function counters(a, b) {
        if (!a || !b || a.id !== b.id || a.ssrc !== b.ssrc || b.timestamp <= a.timestamp)
            throw Error("inbound receiver changed");
        const delta = key => {
            const value = b[key] - a[key];
            return finite(value) && value >= 0 ? value : null;
        };
        const mean = (key, count) => {
            const x = delta(key), n = delta(count);
            return x !== null && n > 0 ? round(1000 * x / n) : null;
        };
        const fields = ["framesReceived", "framesDecoded", "framesDropped", "framesRendered",
            "freezeCount", "jitterBufferEmittedCount", "framesAssembledFromMultiplePackets",
            "nackCount", "pliCount", "packetsReceived", "packetsLost", "keyFramesDecoded"];
        return {
            ...Object.fromEntries(fields.map(f => [f, delta(f)])),
            elapsed_ms: round(b.timestamp - a.timestamp),
            jitter_ms: mean("jitterBufferDelay", "jitterBufferEmittedCount"),
            target_ms: mean("jitterBufferTargetDelay", "jitterBufferEmittedCount"),
            minimum_ms: mean("jitterBufferMinimumDelay", "jitterBufferEmittedCount"),
            assembly_ms: mean("totalAssemblyTime", "framesAssembledFromMultiplePackets"),
            decode_ms: mean("totalDecodeTime", "framesDecoded"),
            processing_ms: mean("totalProcessingDelay", "framesDecoded")
        };
    }
    window.startRtcSample = async () => {
        const video = document.querySelector("#video");
        const receiver = pc.getReceivers().find(r => r.track.kind === "video");
        const read = async () => Array.from((await receiver.getStats()).values())
            .find(s => s.type === "inbound-rtp" && s.kind === "video");
        const hasExt = negotiated(pc.currentRemoteDescription.sdp);
        const offered = negotiated(pc.currentLocalDescription.sdp);
        const hint = receiver.jitterBufferTarget ?? null;
        const a = await read();
        if (current) current.start = round(performance.now());
        const rendering = window.beginRender?.(summary);
        const spans = {all: [], total: [], to_submit: [], decode: [], other: [], display: [], gap: []};
        const excluded = {missing: 0, ordering: 0, processing: 0};
        const drawGaps = [];
        // Correlate a late canvas draw with the native sink by RTP
        // timestamp, never by array index. Keep just a few callbacks
        // around each spike. The two sinks can skip different frames.
        const track = current;
        const recent = track ? new Float64Array(16 * 5) : null;
        let filled = 0, copied = 0, until = 0;
        function flush() {
            copied = Math.max(copied, filled - 16);
            while (copied < filled) {
                const i = (copied++ % 16) * 5;
                track.arrivals.push(Array.from(recent.subarray(i, i + 5), round));
            }
        }
        const drawStart = performance.now();
        let draws = 0, lastDraw = drawStart, worstDrawGap = 0;
        observeDraw = t => {
            const gap = t - lastDraw;
            if (track && draws && gap > 14) {
                flush();
                until = t + 80;
            }
            worstDrawGap = Math.max(worstDrawGap, gap);
            if (draws++) drawGaps.push(gap);
            lastDraw = t;
        };
        let last, presented, skipped = 0, callbacks = 0, id;
        function frame(now, m) {
            id = video.requestVideoFrameCallback(frame);
            callbacks++;
            if (recent && finite(m.rtpTimestamp) && finite(m.receiveTime)
                && finite(m.processingDuration) && finite(m.presentationTime)) {
                const k = (filled++ % 16) * 5;
                recent[k] = m.rtpTimestamp;
                recent[k+1] = m.receiveTime;
                recent[k+2] = m.processingDuration * 1000;
                recent[k+3] = m.presentationTime;
                recent[k+4] = now;
                if (now <= until) flush();
            }
            rendering?.match(m);
            const t = m.expectedDisplayTime;
            if (finite(presented) && m.presentedFrames > presented + 1)
                skipped += m.presentedFrames - presented - 1;
            presented = m.presentedFrames;
            if (finite(last) && t >= last) spans.gap.push(t - last);
            last = t;
            // Preserve a separate end-to-end population even when a
            // browser omits or rounds one of the intermediate timestamps.
            if (finite(m.receiveTime) && finite(t) && t >= m.receiveTime)
                spans.all.push(t - m.receiveTime);
            if (![t, m.receiveTime, m.presentationTime, m.processingDuration].every(finite)) {
                excluded.missing++;
                return;
            }
            const submit = m.presentationTime - m.receiveTime;
            const display = t - m.presentationTime;
            const decode = m.processingDuration * 1000;
            // All three durations must be from the same frame. Reject
            // inconsistent clocks instead of clamping them to zero.
            if (display < 0 || submit < 0) {
                excluded.ordering++;
                return;
            }
            if (decode < 0 || submit < decode) {
                excluded.processing++;
                return;
            }
            spans.total.push(t - m.receiveTime);
            spans.to_submit.push(submit);
            spans.decode.push(decode);
            spans.other.push(submit - decode);
            spans.display.push(display);
        }
        id = video.requestVideoFrameCallback(frame);
        finish = async defer => {
            if (current) current.end = round(performance.now());
            observeDraw = undefined;
            const drawEnd = performance.now();
            worstDrawGap = Math.max(worstDrawGap, drawEnd - lastDraw);
            video.cancelVideoFrameCallback(id);
            const b = await read();
            const inbound = counters(a, b);
            const report = async () => ({offered, negotiated: hasExt, receiver_target_ms: hint,
                max_expected_display_gap_ms: spans.gap.length ? round(spans.gap.reduce((a,b) => Math.max(a,b))) : null,
                canvas: draws ? {draws, elapsed_ms: round(drawEnd - drawStart),
                    gap_ms: summary(drawGaps), max_gap_ms: round(worstDrawGap),
                    gaps_over_100ms: drawGaps.filter(n => n > 100).length} : null,
                callbacks, skipped_callbacks: skipped, incomplete: callbacks - spans.total.length, excluded,
                ms: Object.fromEntries(Object.entries(spans).map(([k, v]) => [k, summary(v)])),
                inbound, ...(rendering ? {render: await rendering.finish()} : {})});
            if (!defer) return report();
            // Sorting eight half-hour series can block the live Canvas for
            // hundreds of milliseconds. Freeze counters now and only sort
            // after /stop, even if a recovery opens a second peer meanwhile.
            if (rendering || window.deferredRtcReport) throw Error("unexpected deferred sample");
            window.deferredRtcReport = report;
            return {negotiated: hasExt, inbound, valid_samples: spans.total.length};
        };
    };
    window.endRtcSample = (defer = false) => finish(defer);
})();
