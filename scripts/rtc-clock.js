// Isolated offscreen benchmark only. Delay a test page, never a real clock.
// The optional passthrough ties delivery to the decoder to that same page
// task. It never reads, copies, stores or changes a compressed payload.
(mode => {
    const state = {mode, blocks: [], echoes: 0, passed: 0};
    const marker = 4294967295;
    let wire, stamp, resumed;
    const send = WebSocket.prototype.send;
    WebSocket.prototype.send = function (msg) {
        if (typeof msg === "string" && msg.startsWith("clock ")) state.echoes++;
        if (!wire && typeof msg === "string" && msg.startsWith("ping ")) {
            wire = this;
            this.addEventListener("message", ({data}) => {
                if (typeof data !== "string") return;
                const row = data.split(" ");
                if (row[0] === "probe" && Number(row[1]) === marker && row.length === 7)
                    stamp = Number(row[2]);
            });
        }
        return send.call(this, msg);
    };
    if (mode === "decode") {
        window.RTCPeerConnection = class extends window.RTCPeerConnection {
            constructor(config) {
                super({...config, encodedInsertableStreams: true});
                this.addEventListener("track", ({receiver}) => {
                    const {readable, writable} = receiver.createEncodedStreams();
                    const relay = new TransformStream({transform(frame, out) {
                        state.passed++;
                        out.enqueue(frame);
                    }});
                    readable.pipeThrough(relay).pipeTo(writable).catch(() => {});
                });
            }
        };
    }

    const round = n => Math.round(n * 10) / 10;
    function pause(ms) {
        const start = performance.now();
        while (performance.now() - start < ms) { /* Deliberate event-loop gap. */ }
        state.blocks.push([round(start), round(performance.now())]);
    }
    window.startClockTest = () => {
        if (!wire || (mode === "decode" && !state.passed))
            throw Error("clock fixture unavailable");
        setTimeout(() => {
            send.call(wire, "bench-clock");
            const original = Date.now;
            Date.now = () => original() + 2964;
            if (mode !== "step") pause(821);
            setTimeout(() => {
                if (mode !== "step") pause(823);
                // An old decoded frame can arrive immediately on wake. Ask
                // the host to identify a frame sampled AFTER this marker.
                resumed = performance.now();
                send.call(wire, "probe " + marker);
            }, 4);
        }, 2000);
    };
    window.clockResult = () => {
        if (!resumed) throw Error("clock fixture did not complete");
        const {draws, end} = readTrace().timeline[0];
        const after = draws.filter(d => d[2] >= resumed && d[2] <= end);
        const fresh = Number.isInteger(stamp) && after.find(d => ((d[0]-stamp) >>> 0) < 0x80000000);
        return {...state, marker_rtp: stamp ?? null, resumed: round(resumed),
            first_draw_ms: after.length ? round(after[0][2]-resumed) : null,
            fresh_draw_ms: fresh ? round(fresh[2]-resumed) : null,
            exact: Boolean(fresh && fresh[0] === stamp)};
    };
})(window.sunriseClockTest);
