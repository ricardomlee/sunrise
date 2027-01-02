#[path = "../src/stall.rs"]
mod stall;
use stall::CompanionLoss;

#[test]
fn old_pictures_can_keep_moving_while_falling_seconds_behind() {
    let mut lag = stall::RtpLag::default();
    // One 120 Hz desktop reconnect. Adjacent old frames had 8 ms
    // of media between draws hundreds of milliseconds apart.
    let mut t = 0.;
    for (gap, stamp) in [
        (177.6, 210468),
        (153.7, 211212),
        (159.9, 211941),
        (152.5, 212708),
        (64.2, 213453),
    ] {
        t += gap;
        lag.draw(t, Some(stamp));
        assert_eq!(lag.behind_since(t), None);
    }
    t += 248.8;
    lag.draw(t, Some(214177));
    assert_eq!(lag.behind_since(t), Some(177.6));
    assert_eq!(lag.behind_since(t + 501.), None);
    lag.draw(t + 8., Some(301500));
    assert_eq!(lag.behind_since(t + 8.), None);
}

#[test]
fn normal_idle_heartbeats_and_one_pause_are_not_rtp_lag() {
    let mut lag = stall::RtpLag::default();
    for step in 0..24 {
        let now = f64::from(step) * 250.;
        lag.draw(now, Some(step * 22500));
        assert_eq!(lag.behind_since(now), None);
    }
    lag.draw(7800., Some(518250));
    assert_eq!(lag.behind_since(7800.), None);
}

#[test]
fn lag_evidence_survives_wrap_but_not_discontinuities() {
    for stamp in [None, Some(4500), Some(4000), Some(100000)] {
        let mut lag = stall::RtpLag::default();
        for step in 0u32..=4 {
            lag.draw(
                f64::from(step) * 200.,
                Some((step * 1500).wrapping_sub(1500)),
            );
        }
        assert_eq!(lag.behind_since(810.), Some(0.));
        lag.draw(1000., stamp);
        assert_eq!(lag.behind_since(1000.), None);
    }
}

#[test]
fn idle_confirmation_only_applies_to_one_uninterrupted_loss() {
    let mut loss = CompanionLoss::default();
    loss.observe(0., false, false);
    assert!(loss.probe(300.).is_none());
    loss.observe(340., true, true);
    loss.observe(400., false, false);
    assert!(loss.probe(474.).is_none());
    let old = loss.probe(475.).unwrap();
    assert!(loss.probe(480.).is_none());
    assert_eq!(loss.missing_limit_ms(510.), 4500.);
    loss.observe(520., false, true);
    assert!(loss.probe(600.).is_none());
    loss.confirm_idle(old);
    assert_eq!(loss.missing_limit_ms(650.), 4500.);
    loss.observe(660., true, false);
    loss.observe(680., false, false);
    let fresh = loss.probe(755.).unwrap();
    loss.confirm_idle(fresh);
    assert_eq!(loss.missing_limit_ms(779.), 4500.);
    assert_eq!(loss.missing_limit_ms(780.), 100.);
    loss.observe(800., true, false);
    loss.confirm_idle(fresh);
    assert_eq!(loss.missing_limit_ms(900.), 1000.);
}

#[test]
fn wall_jump_requires_a_foreground_timer_pause_and_uses_monotonic_grace() {
    for offset in [3007.8, -3500.] {
        let mut pause = stall::ClockPause::default();
        assert!(!pause.sample(60., 10060.));
        assert!(pause.sample(1774., 11774. + offset));
        assert!(pause.resuming(2073.));
        assert!(!pause.resuming(2074.));
        assert!(!pause.sample(2600., 12600. + offset));
    }
}

#[test]
fn paired_clock_writes_renew_grace_only_once_without_an_extra_request() {
    let mut pause = stall::ClockPause::default();
    assert!(!pause.sample(0., 1000.));
    assert!(pause.sample(821., 4785.));
    assert!(!pause.sample(825., 4789.));
    assert!(!pause.sample(1648., 5612.));
    assert!(pause.resuming(1947.));
    assert!(!pause.resuming(1948.));
    assert!(!pause.sample(2471., 6435.));
    assert!(!pause.resuming(2471.));
}

#[test]
fn ignore_unrelated_timer_delay_and_expired_clock_evidence() {
    let mut pause = stall::ClockPause::default();
    assert!(!pause.sample(0., 0.));
    assert!(!pause.sample(1800., 1800.));
    assert!(!pause.sample(1900., 3100.));
    assert!(!pause.sample(4700., 5900.));
    assert!(!pause.sample(4800., 6200.));
    assert!(!pause.sample(4900., 7500.));
    assert!(pause.sample(5800., 8400.));
}

#[test]
fn a_missing_socket_at_startup_is_not_a_confirmed_loss() {
    let mut loss = CompanionLoss::default();
    for t in [0., 800., 1700.] {
        loss.observe(t, false, false);
        assert_eq!(loss.missing_limit_ms(t), 1000.);
    }
}

#[test]
fn a_late_first_sample_does_not_backdate_the_interruption() {
    let mut loss = CompanionLoss::default();
    loss.observe(50., true, true);
    loss.observe(900., false, false);
    assert_eq!(loss.missing_limit_ms(900.), 4500.);
    assert_eq!(loss.missing_limit_ms(1449.), 4500.);
    assert_eq!(loss.missing_limit_ms(1450.), 550.);
}

#[test]
fn pictures_from_either_sink_or_a_recovered_socket_cancel_early_retry() {
    let mut loss = CompanionLoss::default();
    loss.observe(0., true, true);
    loss.observe(100., false, false);
    for t in [350., 600., 850., 1100.] {
        loss.observe(t, false, true);
        assert_eq!(loss.missing_limit_ms(t), 4500.);
    }
    assert_eq!(loss.missing_limit_ms(1649.), 4500.);
    assert_eq!(loss.missing_limit_ms(1651.), 550.);
    loss.observe(1700., true, false);
    assert_eq!(loss.missing_limit_ms(2500.), 1000.);
    loss.observe(2600., false, false);
    assert_eq!(loss.missing_limit_ms(2600.), 4500.);
}

#[test]
fn uncover_video_only_for_continued_arrivals_during_the_same_canvas_stall() {
    let mut covered = stall::CoveredVideo::default();
    assert!(!covered.observe(750., 100., 80));
    assert!(!covered.observe(1000., 100., 110));
    assert!(!covered.observe(1025., 100., 110));
    assert!(!covered.observe(1050., 100., 111));
    assert!(covered.observe(1100., 100., 116));
    assert!(!covered.observe(1200., 1170., 128));
    assert!(!covered.observe(2100., 1170., 140));
    assert!(!covered.observe(2150., 1170., 0));
    assert!(!covered.observe(2200., 1170., 1));
    assert!(!covered.observe(3400., 2300., 180));
    assert!(!covered.observe(4000., 2300., 180));
}
