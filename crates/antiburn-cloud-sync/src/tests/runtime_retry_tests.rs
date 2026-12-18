use super::*;

#[test]
fn local_retries_spread_across_the_upper_half_of_each_window() {
    for (failures, ceiling) in [(0, 2), (1, 4), (7, 256), (8, 300), (u32::MAX, 300)] {
        let maximum = Duration::from_secs(ceiling);
        assert_eq!(jittered_delay(failures, 0), maximum / 2);
        assert_eq!(jittered_delay(failures, ceiling * 500), maximum);
        assert!((maximum / 2..=maximum).contains(&jittered_delay(failures, u64::MAX)));
    }
}
