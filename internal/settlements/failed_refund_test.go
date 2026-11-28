package settlements

import "testing"

func TestADeadCashbackRefundHoldsThePayoutUntilTheTeamSendsItAnotherWay(t *testing.T) {
	charge := Charge{CapturedCents: 20000, SettlementRefundDead: true}
	due := Due{AmountCents: 20000}

	if reason := blockReason(due, Settlement{RefundDueCents: 5000}, charge); reason != reasonRefundFailed {
		t.Fatalf("reason = %q", reason)
	}
	due.RefundReturned = true
	if reason := blockReason(due, Settlement{RefundDueCents: 5000, RefundID: "re_dead"}, charge); reason != "" {
		t.Fatalf("still blocked: %q", reason)
	}
}
