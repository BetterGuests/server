use super::super::mrz_repair::repair_mrz;
use super::super::*;
use super::{day, instant};

const TESSERACT_READINGS: [&str; 2] = [
    "P<UTOSAMPLE<<TEST<PERSONC<<<<<<6KK6KC6K0606\nX1234567<7UT09004090F3104091<<<<<QQ\n",
    "P<UTOSAMPLE<<TEST<PERSONK<<<<\nX1234567<7UT09004090F3104091<<<<<<QQ\n",
];

#[test]
fn repair_recovers_real_tesseract_misreads() {
    for reading in TESSERACT_READINGS {
        let mrz = parse_td3(&repair_mrz(reading), instant(2026, 11, 29, 0)).expect(reading);
        assert!(mrz.checks_pass(), "{mrz:?}");
        assert_eq!(mrz.issuing_state, "UTO");
        assert_eq!(mrz.nationality, "UTO");
        assert_eq!(mrz.document_number, "X1234567");
        assert_eq!(mrz.expires_on, Some(day(2031, 4, 9)));
    }
}

#[test]
fn repair_can_not_manufacture_a_pass() {
    let misread = "P<UTOSAMPLE<<TEST<PERSON<<<<<<<<<<<<<<<<<<<<\nX1234567<7UTO9004090F3104081<<<<<<<<<<<<<<00\n";
    let mrz = parse_td3(&repair_mrz(misread), instant(2026, 11, 29, 0)).expect("parse");
    assert!(!mrz.checks_pass(), "a misread digit passed its check");
}

#[test]
fn repair_leaves_a_good_zone_alone() {
    let specimen = "P<UTOERIKSSON<<ANNA<MARIA<<<<<<<<<<<<<<<<<<<\nL898902C36UTO7408122F1204159ZE184226B<<<<<10";
    let repaired = repair_mrz(specimen);
    assert_eq!(&repaired[45..], &specimen[45..]);
    assert_eq!(&repaired[..5], &specimen[..5]);
    assert_eq!(repair_mrz("no zone here"), "no zone here");
}
