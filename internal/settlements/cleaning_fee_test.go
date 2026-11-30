package settlements

import (
	"testing"

	"github.com/BetterGuests/BetterGuests-Server/internal/fees"
	"github.com/google/uuid"
)

const (
	exampleNights = 40000
	exampleFee    = 6000
	exampleTotal  = exampleNights + exampleFee
)

func cleaningFeeDue(nights, fee, adjustment int, accepted []string) Due {
	return Due{
		BookingID: uuid.New(), AmountCents: nights + fee, CleaningFeeCents: fee,
		AdjustmentCents: adjustment, AcceptedTaskKeys: accepted,
	}
}

func TestWhereTheCleaningFeeGoes(t *testing.T) {
	cases := map[string]struct {
		adjustment               int
		accepted                 []string
		returned, platform, host int
	}{
		"every photo accepted, or the host stayed silent": {0, everyTask, 6000, 3230, 36770},
		"two of seven photos rejected":                    {0, everyTask[2:], 4286, 3367, 38347},
		"no photos":                                       {0, nil, 0, 3710, 42290},
		"late cancellation":                               {26000, nil, 0, 1630, 18370},
		"cancelled with a full refund":                    {46000, nil, 0, 0, 0},
		"report refunds part of the nights":               {10000, everyTask, 6000, 2430, 27570},
		"report refunds more than the nights":             {43000, everyTask, 3000, 0, 0},
	}
	for name, test := range cases {
		t.Run(name, func(t *testing.T) {
			due := cleaningFeeDue(exampleNights, exampleFee, test.adjustment, test.accepted)
			settlement, err := planSettlement(due, uuid.New)
			if err != nil {
				t.Fatal(err)
			}
			if settlement.CashbackCents != test.returned || settlement.RefundDueCents != test.returned || settlement.FeeCents != test.platform || settlement.PayoutCents != test.host {
				t.Fatalf("settlement = %+v", settlement)
			}
			if in := test.adjustment + settlement.RefundDueCents + settlement.PayoutCents + settlement.FeeCents; in != exampleTotal {
				t.Fatalf("money out %d, money in %d", in, exampleTotal)
			}
		})
	}
}

func TestEveryCentIsAccountedForOnACleaningFeeBooking(t *testing.T) {
	nightTotals := []int{100, 101, 529, 5000, 40000, 40001, 1_000_000}
	cleaningFees := []int{500, 501, 6000, 9999, 100000}
	for _, nights := range nightTotals {
		for _, fee := range cleaningFees {
			total := nights + fee
			lateRefund := nights - nights/2 + fee
			for _, adjustment := range []int{0, 1, nights / 3, nights - 1, nights, nights + 1, lateRefund, total - 31, total - 1, total} {
				for done := 0; done <= len(everyTask); done++ {
					settlement, err := planSettlement(cleaningFeeDue(nights, fee, adjustment, everyTask[:done]), uuid.New)
					if err != nil {
						t.Fatal(err)
					}
					kept := total - adjustment
					out := adjustment + settlement.RefundDueCents + settlement.PayoutCents + settlement.FeeCents
					switch {
					case out != total:
						t.Fatalf("nights %d fee %d adjusted %d done %d: out %d, in %d (%+v)", nights, fee, adjustment, done, out, total, settlement)
					case settlement.PayoutCents < 0 || settlement.FeeCents < 0 || settlement.RefundDueCents < 0:
						t.Fatalf("negative money: %+v", settlement)
					case settlement.FeeCents != fees.HostShare(kept-settlement.CashbackCents):
						t.Fatalf("platform fee %d is not on what the host keeps (%+v)", settlement.FeeCents, settlement)
					case done == len(everyTask) && settlement.CashbackCents != min(fee, kept):
						t.Fatalf("nights %d fee %d adjusted %d: every photo returned %d", nights, fee, adjustment, settlement.CashbackCents)
					case done == 0 && settlement.CashbackCents != 0:
						t.Fatalf("returned money without photos: %+v", settlement)
					}
				}
			}
		}
	}
}

func TestTheCashBackCapNeverLimitsACleaningFee(t *testing.T) {
	settlement, err := planSettlement(cleaningFeeDue(1000, 90000, 0, everyTask), uuid.New)
	if err != nil || settlement.RefundDueCents != 90000 || settlement.FeeCents != 110 || settlement.PayoutCents != 890 {
		t.Fatalf("settlement = %+v, err = %v", settlement, err)
	}
}

func TestABookingWithoutACleaningFeeStillPaysThePlatformFeeBeforeCashBack(t *testing.T) {
	settlement, err := planSettlement(Due{AmountCents: 60000, AcceptedTaskKeys: everyTask}, uuid.New)
	if err != nil || settlement.FeeCents != 4830 || settlement.CashbackCents != 15000 || settlement.PayoutCents != 40170 {
		t.Fatalf("settlement = %+v, err = %v", settlement, err)
	}
}

func TestASilentHostPaysTheGuestTheWholeFeeThroughStripeOnce(t *testing.T) {
	h := newHarness(exampleTotal, everyTask)
	h.store.due[0].CleaningFeeCents = exampleFee
	h.run(t)
	h.run(t)
	if len(h.gateway.refunds) != 1 || h.gateway.refunds[0].AmountCents != exampleFee || len(h.gateway.transfers) != 1 || h.gateway.transfers[0].AmountCents != 36770 {
		t.Fatalf("refunds = %+v, transfers = %+v", h.gateway.refunds, h.gateway.transfers)
	}
}

func TestTheHostSeesTheCleaningFeeBreakdownAddUp(t *testing.T) {
	settlement, err := planSettlement(cleaningFeeDue(exampleNights, exampleFee, 0, everyTask[2:]), uuid.New)
	if err != nil {
		t.Fatal(err)
	}
	lines := breakdown(exampleTotal, settlement)
	if lines.RefundedCents != 0 || lines.CashbackCents != 4286 || lines.FeeCents != 3367 || lines.PayoutCents != 38347 {
		t.Fatalf("lines = %+v", lines)
	}
}
