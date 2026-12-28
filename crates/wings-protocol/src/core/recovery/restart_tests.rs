use super::*;

#[test]
fn a_restarting_gateway_is_tried_often_for_a_minute() {
    let start = Instant::now();
    let mut r = Recovery::default();
    r.opened(start);
    let gone = start + Duration::from_secs(60);
    for (second, most) in [(0, 600), (1, 600), (59, 600), (60, 2_000), (299, 2_000)] {
        for _ in 0..9 {
            r.lost(1, true, String::new(), gone + Duration::from_secs(second));
        }
        assert_eq!(r.ceiling(), most, "after {second} s");
        assert!(r.timer.unwrap().1 <= Duration::from_millis(most));
    }
    r.lost(1, true, String::new(), gone + Duration::from_secs(300));
    assert_eq!(r.ceiling(), 15_000);
}
