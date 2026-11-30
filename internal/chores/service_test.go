package chores

import "testing"

func TestSharesOfACleaningFeeAddUpToTheFeeAndDifferByAtMostACent(t *testing.T) {
	for choreCount := 1; choreCount <= 30; choreCount++ {
		for _, fee := range []int{MinCleaningFeeCents, 501, 599, 6000, 7777, MaxCleaningFeeCents} {
			plan := Plan{{Key: "kitchen"}}
			for index := range choreCount {
				plan[0].Chores = append(plan[0].Chores, Chore{Key: string(rune('a' + index))})
			}
			split := plan.SplitCleaningFee(fee)
			sum, smallest, largest := 0, fee, 0
			for _, chore := range split[0].Chores {
				sum += chore.ShareCents
				smallest, largest = min(smallest, chore.ShareCents), max(largest, chore.ShareCents)
			}
			if sum != fee || split[0].AmountCents != fee || largest-smallest > 1 || smallest <= 0 {
				t.Fatalf("%d chores, fee %d: sum %d, group %d, smallest %d, largest %d", choreCount, fee, sum, split[0].AmountCents, smallest, largest)
			}
		}
	}
}

func TestACleaningFeeReplacesTheGroupAmountsAndCoversGroupsSetToZero(t *testing.T) {
	raw := []byte(`[{"key":"kitchen","amount_cents":0,"chores":[{"key":"wipe_counters","label":"Wipe"}]},{"key":"lock_up","amount_cents":90000,"chores":[{"key":"take_out_trash","label":"Trash"}]}]`)
	plan, err := PlanForTerms(Terms{Plan: raw, CleaningFeeCents: 4001})
	if err != nil {
		t.Fatal(err)
	}
	offered := plan.Offered()
	if len(offered) != 2 || offered[0].AmountCents != 2000 || offered[1].AmountCents != 2001 {
		t.Fatalf("offered = %+v", offered)
	}
}

func TestWithoutACleaningFeeTheHostsAmountsStand(t *testing.T) {
	plan, err := PlanForTerms(Terms{})
	if err != nil || len(plan.Offered()) != 3 || plan[0].AmountCents != DefaultAmountCents || plan[0].Chores[0].ShareCents != 0 {
		t.Fatalf("plan = %+v, err = %v", plan, err)
	}
}
