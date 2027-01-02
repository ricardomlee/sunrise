#[path = "../src/pad_state.rs"]
mod pad_state;
use pad_state::Report;

#[test]
fn standard_mapping_excludes_home_and_keeps_analog_travel() {
    let mut r = Report::default();
    for i in [0, 5, 8, 10, 12, 15, 16, 17] {
        r.button(i, 1.);
    }
    r.button(6, 0.5);
    r.button(7, 1.);
    r.stick(0, -1., -1.);
    r.stick(1, 0.5, 1.);
    assert_eq!(r.buttons, 0x1269);
    assert_eq!(r.message(), "pad 4713 128 255 -32768 32767 16384 -32768");
}

#[test]
fn idle_sticks_and_unknown_buttons_are_neutral() {
    let mut r = Report::default();
    r.button(16, 1.);
    r.button(7, f64::NAN);
    r.stick(0, 0.02, -0.03);
    r.stick(1, f64::INFINITY, 0.);
    assert_eq!(r.message(), "pad 0 0 0 0 0 0 0");
}
