// Local Playwright instrumentation only. Never export SDP, endpoint
// identifiers, absolute timestamps, or pixels from the test tab.
(() => {
    let pc, finish;
    window.RTCPeerConnection = class extends window.RTCPeerConnection {
        constructor(...args) { super(...args); pc = this; }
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
            "nackCount", "pliCount"];
        return {
            ...Object.fromEntries(fields.map(f => [f, delta(f)])),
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
        const rendering = window.beginRender?.(summary);
        const spans = {all: [], total: [], to_submit: [], decode: [], other: [], display: [], gap: []};
        const excluded = {missing: 0, ordering: 0, processing: 0};
        let last, presented, skipped = 0, callbacks = 0, id;
        function frame(_, m) {
            id = video.requestVideoFrameCallback(frame);
            callbacks++;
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
        finish = async () => {
            video.cancelVideoFrameCallback(id);
            const b = await read();
            return {offered, negotiated: hasExt, receiver_target_ms: hint,
                callbacks, skipped_callbacks: skipped, incomplete: callbacks - spans.total.length, excluded,
                ms: Object.fromEntries(Object.entries(spans).map(([k, v]) => [k, summary(v)])),
                inbound: counters(a, b), ...(rendering ? {render: await rendering.finish()} : {})};
        };
    };
    window.endRtcSample = () => finish();
})();
