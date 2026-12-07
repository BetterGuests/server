use super::*;

#[test]
fn host_booking_fee_is_ten_percent_plus_thirty_cents() {
    for (name, base, want) in [
        ("nothing", 0, 0),
        ("negative", -100, 0),
        ("one night", 20000, 2030),
        ("rounds down under half a cent", 10004, 1030),
        ("rounds up over half a cent", 10005, 1031),
        ("small stay", 100, 40),
    ] {
        assert_eq!(host_booking_fee(base), want, "{name}: fee on {base}");
    }
}
