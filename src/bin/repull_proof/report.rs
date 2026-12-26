#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Check {
    PlacesReady,
    NamesMatch,
    PricesMatch,
    NightsMatch,
    BookedThere,
    FoundByLookup,
    NightsClosedThere,
    ChargedOnce,
    ApprovedTwice,
    CancelledBothSides,
    OpenThere,
    OpenHere,
    TakenEnded,
    TakenNotCharged,
    TakenGuestTold,
    TakenNothingSent,
    OutsideClosedHere,
    OutsideRefused,
    PriceFollows,
    TwiceOneBooking,
    TwiceOneCharge,
    SameKeySameBooking,
    DeclinedNothingSent,
    DeclinedStaysOpen,
    NothingLeft,
    PlacesPutAway,
}

impl Check {
    const ALL: [Self; 26] = [
        Self::PlacesReady,
        Self::NamesMatch,
        Self::PricesMatch,
        Self::NightsMatch,
        Self::BookedThere,
        Self::FoundByLookup,
        Self::NightsClosedThere,
        Self::ChargedOnce,
        Self::ApprovedTwice,
        Self::CancelledBothSides,
        Self::OpenThere,
        Self::OpenHere,
        Self::TakenEnded,
        Self::TakenNotCharged,
        Self::TakenGuestTold,
        Self::TakenNothingSent,
        Self::OutsideClosedHere,
        Self::OutsideRefused,
        Self::PriceFollows,
        Self::TwiceOneBooking,
        Self::TwiceOneCharge,
        Self::SameKeySameBooking,
        Self::DeclinedNothingSent,
        Self::DeclinedStaysOpen,
        Self::NothingLeft,
        Self::PlacesPutAway,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::PlacesReady => "   three playground places are ready and linked",
            Self::NamesMatch => "A  names match Repull",
            Self::PricesMatch => "A  nightly prices match Repull",
            Self::NightsMatch => "A  open and closed nights match Repull",
            Self::BookedThere => "B  approved here and booked at Repull",
            Self::FoundByLookup => {
                "B  the lookup finds exactly our booking, with our guest's email"
            }
            Self::NightsClosedThere => "B  nights closed at Repull",
            Self::ChargedOnce => "B  guest charged once",
            Self::ApprovedTwice => "B  approving again sends and charges nothing",
            Self::CancelledBothSides => "C  cancelled here and at Repull",
            Self::OpenThere => "C  nights open again at Repull",
            Self::OpenHere => "C  nights open again here",
            Self::TakenEnded => "D  request ended because the dates were taken",
            Self::TakenNotCharged => "D  hold released, nothing charged",
            Self::TakenGuestTold => "D  guest told",
            Self::TakenNothingSent => "D  no booking at Repull",
            Self::OutsideClosedHere => "E  nights booked elsewhere are closed here",
            Self::OutsideRefused => "E  a guest cannot request those nights",
            Self::PriceFollows => "F  our price follows Repull's",
            Self::TwiceOneBooking => "G  two approvals at once make one booking",
            Self::TwiceOneCharge => "G  two approvals at once make one charge",
            Self::SameKeySameBooking => "G  the same send again is still one booking at Repull",
            Self::DeclinedNothingSent => "H  nothing sent to Repull after a decline",
            Self::DeclinedStaysOpen => "H  nights stay open on both sides",
            Self::NothingLeft => "   no booking of this run left live at Repull",
            Self::PlacesPutAway => "   playground places put away",
        }
    }
}

#[derive(Default)]
pub struct Report {
    results: Vec<(Check, bool)>,
}

impl Report {
    pub fn record(&mut self, check: Check, outcome: anyhow::Result<String>) -> bool {
        let passed = outcome.is_ok();
        let (verdict, detail) = match outcome {
            Ok(detail) => ("PASS", detail),
            Err(problem) => ("FAIL", format!("{problem:#}")),
        };
        println!("{verdict}  {}: {detail}", check.label());
        self.results.push((check, passed));
        passed
    }

    pub fn finish(mut self) -> bool {
        for check in Check::ALL {
            if !self.results.iter().any(|(done, _)| *done == check) {
                self.record(check, Err(anyhow::anyhow!("not reached")));
            }
        }
        let passed = self.results.iter().filter(|(_, passed)| *passed).count();
        println!("{passed} of {}", self.results.len());
        passed == self.results.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all_but(left_out: Option<Check>) -> Report {
        let mut report = Report::default();
        for check in Check::ALL {
            if Some(check) != left_out {
                assert!(report.record(check, Ok("fine".to_owned())));
            }
        }
        report
    }

    #[test]
    fn only_a_run_that_reached_and_passed_every_check_passes() {
        assert!(all_but(None).finish());
        assert!(!Report::default().finish());
        assert!(!all_but(Some(Check::SameKeySameBooking)).finish());
        let mut report = all_but(Some(Check::NothingLeft));
        assert!(!report.record(Check::NothingLeft, Err(anyhow::anyhow!("one is left"))));
        assert!(!report.finish());
    }

    #[test]
    fn every_check_is_listed_once_with_its_own_label() {
        for (index, check) in Check::ALL.iter().enumerate() {
            for other in &Check::ALL[index + 1..] {
                assert_ne!(check, other);
                assert_ne!(check.label(), other.label());
            }
        }
    }
}
