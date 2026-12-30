#[path = "../src/samples.rs"]
mod samples;
use samples::*;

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
fn two_directions_of_reordering_and_expiry() {
    let mut p = Probes::default();
    assert!(p.start(1, 100.));
    p.present(u32::MAX.into(), 127.);
    p.reply(1, u32::MAX.into());
    assert_eq!(p.recent(200.), Some(27.));
    assert!(p.start(2, 600.));
    p.reply(1, 99);
    p.present(99, 650.);
    p.reply(2, 0);
    p.present(0, 675.);
    assert_eq!(p.recent(900.), Some(75.));
    assert_eq!(p.recent(3900.), None);
    assert!(p.start(3, 4000.));
    p.reply(3, 3);
    p.present(4, 4050.);
    assert!(!p.start(4, 4300.));
    assert!(p.start(4, 6600.));
    p.reply(3, 4);
    assert_eq!(p.recent(6700.), None);
}
