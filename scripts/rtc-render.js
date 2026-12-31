// Benchmark only. A single WebRTC receiver drives the native video and
// (optionally) a second sink. The canvas never feeds back into the receiver.
(() => {
    window.prepareRender = async mode => {
        const video = document.querySelector("#video");
        const stage = document.querySelector("#stage");
        const reverse = mode === "swap";
        const place = (node, right) => Object.assign(node.style, {
            position: "absolute", inset: "auto", top: "0", left: right ? "50%" : "0",
            width: "50%", height: "100%", objectFit: "fill", zIndex: "10"
        });
        const saved = [stage.style.cssText, video.style.cssText];
        Object.assign(stage.style, {position: "fixed", inset: "0", zIndex: "10000"});
        place(video, reverse);
        const paired = mode !== "video";
        let ctx, track, reader, pump, fault = false;
        let active = false, draws = 0;
        const frames = new Map(), videoFrames = new Map();
        if (paired) {
            const canvas = document.createElement("canvas");
            canvas.width = video.videoWidth;
            canvas.height = video.videoHeight;
            place(canvas, !reverse);
            stage.appendChild(canvas);
            ctx = canvas.getContext("2d", {alpha: false, desynchronized: true});
            track = video.srcObject.getVideoTracks()[0].clone();
            reader = new MediaStreamTrackProcessor({track, maxBufferSize: 1}).readable.getReader();
            pump = (async () => {
                while (true) {
                    const {done, value} = await reader.read();
                    if (done) return;
                    try {
                        const start = performance.now();
                        ctx.drawImage(value, 0, 0);
                        const end = performance.now();
                        if (active) {
                            draws++;
                            const key = value.metadata?.().rtpTimestamp;
                            if (Number.isInteger(key)) frames.set(key, {start, end});
                        }
                    } finally {
                        value.close();
                    }
                }
            })().catch(() => { fault = true; });
        }
        window.beginRender = summary => {
            active = true;
            const begin = performance.now();
            let id, last;
            const intervals = [];
            const tick = t => {
                if (last !== undefined) intervals.push(t - last);
                last = t;
                id = requestAnimationFrame(tick);
            };
            id = requestAnimationFrame(tick);
            return {
                match(m) {
                    if (paired && Number.isInteger(m.rtpTimestamp))
                        videoFrames.set(m.rtpTimestamp, m.presentationTime);
                },
                async finish() {
                    const elapsed = performance.now() - begin;
                    active = false;
                    cancelAnimationFrame(id);
                    const offsets = [], costs = [];
                    for (const [key, {start, end}] of frames) {
                        costs.push(end - start);
                        const submitted = videoFrames.get(key);
                        if (Number.isFinite(submitted)) offsets.push(start - submitted);
                    }
                    if (paired) {
                        await reader.cancel();
                        await pump;
                        reader.releaseLock();
                        track.stop();
                        ctx.canvas.remove();
                    }
                    [stage.style.cssText, video.style.cssText] = saved;
                    return {
                        mode, width: video.videoWidth, height: video.videoHeight,
                        elapsed_ms: Math.round(elapsed), raf_ms: summary(intervals),
                        raf_count: intervals.length + Number(last !== undefined),
                        desync: ctx?.getContextAttributes()?.desynchronized ?? null,
                        fault, draws, ids: frames.size, draw_ms: summary(costs),
                        start_minus_submit_ms: summary(offsets)
                    };
                }
            };
        };
    };
})();
