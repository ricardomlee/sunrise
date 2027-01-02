#[path = "../src/samples.rs"]
mod samples;
use samples::*;

#[test]
fn both_echoes_keep_the_original_dispatch_and_ignore_other_markers() {
    let mut echo = Echo {
        id: 7,
        start: 103.25,
        ..Default::default()
    };
    echo.record(6, 105., None);
    echo.record(7, 102., Some(false));
    echo.record(7, 2400., None);
    assert!(echo.ws.is_none() && echo.rtc.is_none());
    echo.record(7, 123.25, None);
    echo.record(7, 136.25, Some(true));
    echo.record(7, 140., Some(false));
    echo.record(7, 150., None);
    assert_eq!(
        (echo.ws, echo.rtc, echo.rtc_first),
        (Some(33.), Some(20.), true)
    );
}

#[test]
fn composition_uses_one_frame_without_double_counting_decode() {
    let frame = Paint {
        at: 135.0,
        received: Some(100.0),
        render_start: Some(118.5),
        decode: Some(0.3),
    };
    assert_eq!(frame.composition_split(), Some((18.5, 16.5)));
    for render_start in [None, Some(98.0), Some(136.0), Some(f64::NAN)] {
        assert_eq!(
            Paint {
                render_start,
                ..frame
            }
            .composition_split(),
            None
        );
    }
    assert_eq!(
        Paint {
            received: None,
            ..frame
        }
        .composition_split(),
        None
    );
}

#[test]
fn counters_have_separate_denominators_and_reset_on_track_change() {
    let a = Inbound {
        ssrc: Some(1.),
        decoded: Some(20.),
        decode_seconds: Some(1.),
        emitted: Some(18.),
        buffer_seconds: Some(2.),
        dropped: Some(8.),
    };
    let mut b = Inbound {
        ssrc: Some(1.),
        decoded: Some(30.),
        decode_seconds: Some(1.125),
        emitted: Some(38.),
        buffer_seconds: Some(2.5),
        dropped: Some(10.),
    };
    assert_eq!(
        b.since(&a),
        Interval {
            decode: Some(12.5),
            buffer: Some(25.),
            dropped: Some(2.)
        }
    );
    assert_eq!(a.since(&b), Interval::default());
    assert_eq!(b.since(&b).decode, None);
    b.ssrc = Some(2.);
    assert_eq!(b.since(&a), Interval::default());
    assert_eq!(b.since(&Inbound::default()), Interval::default());
    let mut mean = Mean::default();
    mean.add(-5.);
    mean.add(f64::NAN);
    assert_eq!(mean.value(), None);
    mean.add(0.);
    mean.add(10.);
    assert_eq!(mean.value(), Some(5.));
}

#[test]
fn passive_probe_visits_every_phase_without_drifting() {
    let mut phase = ProbePhase::default();
    let mut cycle = || (0..25).map(|_| phase.next_delay_ms()).collect::<Vec<_>>();
    let delays = cycle();
    assert_eq!(delays, cycle());
    assert!(delays.iter().all(|d| (4..=28).contains(d)));
    // At 120 Hz one millisecond is 3/25 of a frame.
    let mut phases = delays.iter().map(|d| (d * 3) % 25).collect::<Vec<_>>();
    phases.sort_unstable();
    assert_eq!(phases, (0..25).collect::<Vec<_>>());
}

#[test]
fn two_directions_of_reordering_and_expiry() {
    let mut p = Probes::default();
    assert!(!p.pending());
    assert!(p.start(1, 100.));
    assert!(p.pending());
    p.present(
        u32::MAX.into(),
        Paint {
            at: 127.,
            ..Default::default()
        },
    );
    assert!(p.pending());
    p.reply(1, u32::MAX.into(), None);
    assert!(!p.pending());
    assert_eq!(p.recent(200.).unwrap().wait_and_rest(), None);
    assert_eq!(p.recent(200.).map(|t| t.total), Some(27.));
    assert!(p.start(2, 600.));
    p.reply(1, 99, None);
    p.present(
        99,
        Paint {
            at: 650.,
            ..Default::default()
        },
    );
    p.reply(2, 0, None);
    assert!(p.pending());
    p.present(
        0,
        Paint {
            at: 675.,
            ..Default::default()
        },
    );
    assert!(!p.pending());
    assert_eq!(p.recent(900.).map(|t| t.total), Some(75.));
    assert_eq!(p.recent(3900.).map(|t| t.total), None);
    assert!(p.start(3, 4000.));
    p.reply(3, 3, None);
    p.present(
        4,
        Paint {
            at: 4050.,
            ..Default::default()
        },
    );
    assert!(!p.start(4, 4300.));
    assert!(p.start(4, 6600.));
    p.reply(3, 4, None);
    assert_eq!(p.recent(6700.).map(|t| t.total), None);
}

#[test]
fn same_picture_duration_splits_preserve_missing_browser_metadata() {
    let mut p = Probes::default();
    let host = Some([3., 2., 1.5, 0.5]);
    assert!(p.start(25, 1000.));
    p.present(
        70,
        Paint {
            at: 1024.,
            received: Some(1015.),
            decode: Some(4.),
            render_start: Some(1021.),
        },
    );
    p.reply(24, 70, None);
    p.reply(25, 70, host);
    let t = p.recent(1025.).unwrap();
    assert_eq!(t.residual, Some(8.));
    assert_eq!(
        t.fields(),
        "25 24.0000 3.0000 2.0000 1.5000 0.5000 8.0000 9.0000 4.0000 3.0000"
    );
    for (id, received) in [None, Some(1001.), Some(1100.)].into_iter().enumerate() {
        assert!(p.start(id as u32, 1000.));
        p.reply(id as u32, 75, host);
        p.present(
            75,
            Paint {
                at: 1020.,
                received,
                ..Default::default()
            },
        );
        let t = p.recent(1025.).unwrap();
        assert_eq!(t.total, 20.);
        assert_eq!(t.wait_and_rest(), Some((3., 17.)));
        for invalid in [-1., 18., f64::NAN] {
            let mut bad = t;
            bad.host = Some([invalid, 2., 1.5, 0.5]);
            assert_eq!(bad.wait_and_rest(), None);
        }
        assert!(t.residual.is_none());
        assert!(t.render.is_none());
    }
}
