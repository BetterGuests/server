use super::*;

#[test]
fn host_booking_fee_is_ten_percent() {
    for (name, base, want) in [
        ("nothing", 0, 0),
        ("negative", -100, 0),
        ("one night", 20000, 2000),
        ("rounds down under half a cent", 10004, 1000),
        ("rounds up over half a cent", 10005, 1001),
        ("small stay", 100, 10),
    ] {
        assert_eq!(host_booking_fee(base), want, "{name}: fee on {base}");
    }
}
