use super::super::*;

const TEST_KEY: &str = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";

#[test]
fn hash_key_must_be_long_and_hex() {
    for bad in ["", "short", &"ab".repeat(31), &"zz".repeat(40)] {
        assert!(Hasher::new(bad).is_err(), "accepted {bad:?}");
    }
    assert!(Hasher::new(TEST_KEY).is_ok());
}

#[test]
fn hashes_are_keyed_stable_and_kind_separated() {
    let hasher = Hasher::new(TEST_KEY).unwrap();
    let other = Hasher::new(&"ff".repeat(32)).unwrap();
    let first = hasher.phone("+15555550100").unwrap();
    assert_eq!(first, hasher.phone(" +15555550100 ").unwrap());
    assert_eq!(first.len(), 32);
    assert_ne!(first, other.phone("+15555550100").unwrap());
    assert_ne!(first, hasher.card("+15555550100").unwrap());
    assert!(!first.windows(10).any(|window| window == b"5555550100"));
}

#[test]
fn hashes_match_the_ones_already_stored() {
    let hasher = Hasher::new(TEST_KEY).unwrap();
    assert_eq!(
        hex::encode(hasher.phone("+15555550100").unwrap()),
        "5027eac970dc0c54e67fd7d2aa40bbffedc6f48b83e51554804c3dc866c576a9"
    );
    assert_eq!(
        hex::encode(hasher.card("fp_abc").unwrap()),
        "78d39d29d9bb4fe89253b99789b22c0541aa302ced8eb5ab7323b6bcb74a7894"
    );
}

#[test]
fn only_e164_numbers_are_hashed() {
    let hasher = Hasher::new(TEST_KEY).unwrap();
    for bad in [
        "",
        "5555550100",
        "+1 555 555 0100",
        "+1555555010O",
        "+12345678901234567",
    ] {
        assert!(hasher.phone(bad).is_err(), "accepted {bad:?}");
    }
}
