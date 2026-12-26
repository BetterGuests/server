#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Check {
    HostReady,
    UnpaidPage,
    UnpaidClosed,
    UnpaidEnded,
    UnpaidDatesOpen,
    ApprovedPage,
    DeclinedPage,
    UnansweredPage,
    LostHoldPage,
    RefusedByBankPage,
    LastMinutePage,
    ApprovedHeld,
    DeclinedHeld,
    UnansweredHeld,
    LostHoldHeld,
    RefusedByBankHeld,
    LastMinuteHeld,
    ChargedOnce,
    HostBalance,
    OurFee,
    ReferencesSaved,
    ChargeTime,
    NothingTwice,
    PayoutNotEarly,
    PayoutSent,
    PayoutOnce,
    DeclinedReleased,
    UnansweredExpired,
    UnansweredReleased,
    LostHoldEnded,
    LostHoldNotices,
    BankRefused,
    BankNotTriedAgain,
    PaidAfterNewBank,
    LastMinuteWaits,
    NothingLeftOpen,
}

impl Check {
    const ALL: [Self; 36] = [
        Self::HostReady,
        Self::UnpaidPage,
        Self::UnpaidClosed,
        Self::UnpaidEnded,
        Self::UnpaidDatesOpen,
        Self::ApprovedPage,
        Self::DeclinedPage,
        Self::UnansweredPage,
        Self::LostHoldPage,
        Self::RefusedByBankPage,
        Self::LastMinutePage,
        Self::ApprovedHeld,
        Self::DeclinedHeld,
        Self::UnansweredHeld,
        Self::LostHoldHeld,
        Self::RefusedByBankHeld,
        Self::LastMinuteHeld,
        Self::ChargedOnce,
        Self::HostBalance,
        Self::OurFee,
        Self::ReferencesSaved,
        Self::ChargeTime,
        Self::NothingTwice,
        Self::PayoutNotEarly,
        Self::PayoutSent,
        Self::PayoutOnce,
        Self::DeclinedReleased,
        Self::UnansweredExpired,
        Self::UnansweredReleased,
        Self::LostHoldEnded,
        Self::LostHoldNotices,
        Self::BankRefused,
        Self::BankNotTriedAgain,
        Self::PaidAfterNewBank,
        Self::LastMinuteWaits,
        Self::NothingLeftOpen,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::HostReady => "   test host is ready to be paid",
            Self::UnpaidPage => "D  payment page opened",
            Self::UnpaidClosed => "D  page closed at Stripe, nothing charged",
            Self::UnpaidEnded => "D  request ended",
            Self::UnpaidDatesOpen => "D  dates open again",
            Self::ApprovedPage => "A  payment page opened",
            Self::DeclinedPage => "B  payment page opened",
            Self::UnansweredPage => "C  payment page opened",
            Self::LostHoldPage => "E  payment page opened",
            Self::RefusedByBankPage => "F  payment page opened",
            Self::LastMinutePage => "G  payment page opened for a stay tomorrow",
            Self::ApprovedHeld => "A  card held, nothing charged",
            Self::DeclinedHeld => "B  card held, nothing charged",
            Self::UnansweredHeld => "C  card held, nothing charged",
            Self::LostHoldHeld => "E  card held, nothing charged",
            Self::RefusedByBankHeld => "F  card held, nothing charged",
            Self::LastMinuteHeld => "G  card held, nothing charged",
            Self::ChargedOnce => "A  charged once after the host approved",
            Self::HostBalance => "A  host's Stripe balance",
            Self::OurFee => "A  our fee",
            Self::ReferencesSaved => "A  charge and transfer references saved",
            Self::ChargeTime => "A  saved charge time is the time of the charge",
            Self::NothingTwice => "A  approving and the job again change nothing",
            Self::PayoutNotEarly => "A  host not paid before 24 hours after check-in",
            Self::PayoutSent => "A  host's share sent to their bank",
            Self::PayoutOnce => "A  the payout job again changes nothing",
            Self::DeclinedReleased => "B  hold released, nothing charged",
            Self::UnansweredExpired => "C  request ran out of time",
            Self::UnansweredReleased => "C  hold released, nothing charged",
            Self::LostHoldEnded => "E  booking ended as payment_failed, nothing charged",
            Self::LostHoldNotices => "E  guest and host both have a notice",
            Self::BankRefused => "F  bank refused the payout, host told",
            Self::BankNotTriedAgain => "F  the refusing bank is not tried again",
            Self::PaidAfterNewBank => "F  sent again after the bank details changed",
            Self::LastMinuteWaits => "G  payout waits while the money clears",
            Self::NothingLeftOpen => "   no page or hold left open at Stripe",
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
