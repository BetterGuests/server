package settlements

import (
	"context"
	"fmt"
	"time"

	"github.com/stripe/stripe-go/v82"
	"github.com/stripe/stripe-go/v82/account"
	"github.com/stripe/stripe-go/v82/balance"
	"github.com/stripe/stripe-go/v82/payout"
)

func (gateway *StripeGateway) Money(ctx context.Context, accountID string, arrivingSince time.Time) (HostMoney, error) {
	backend := stripe.GetBackend(stripe.APIBackend)

	balanceParams := &stripe.BalanceParams{}
	balanceParams.Context = ctx
	balanceParams.SetStripeAccount(accountID)
	held, err := balance.Client{B: backend, Key: gateway.secretKey}.Get(balanceParams)
	if err != nil {
		return HostMoney{}, fmt.Errorf("stripe get balance: %w", err)
	}

	accountParams := &stripe.AccountParams{}
	accountParams.Context = ctx
	connected, err := account.Client{B: backend, Key: gateway.secretKey}.GetByID(accountID, accountParams)
	if err != nil {
		return HostMoney{}, fmt.Errorf("stripe get payout settings: %w", err)
	}

	money := HostMoney{
		AvailableCents: amountIn(held.Available, payoutCurrency),
		ClearingCents:  amountIn(held.Pending, payoutCurrency),
		Schedule:       scheduleOf(connected),
		Bank:           bankOf(connected),
	}

	list := &stripe.PayoutListParams{ArrivalDateRange: &stripe.RangeQueryParams{GreaterThanOrEqual: arrivingSince.Unix()}}
	list.Context = ctx
	list.Limit = stripe.Int64(payoutsPageSize)
	list.SetStripeAccount(accountID)
	found := payout.Client{B: backend, Key: gateway.secretKey}.List(list)
	for found.Next() {
		item := found.Payout()
		if string(item.Currency) != payoutCurrency {
			continue
		}
		money.Payouts = append(money.Payouts, BankPayout{
			ID:          item.ID,
			AmountCents: int(item.Amount),
			ArrivesOn:   time.Unix(item.ArrivalDate, 0).UTC().Format(time.DateOnly),
			Status:      PayoutState(item.Status),
		})
	}
	if err := found.Err(); err != nil {
		return HostMoney{}, fmt.Errorf("stripe list payouts: %w", err)
	}
	return money, nil
}

func amountIn(amounts []*stripe.BalanceAmount, currency string) int {
	total := 0
	for _, amount := range amounts {
		if string(amount.Currency) == currency {
			total += int(amount.Amount)
		}
	}
	return total
}

func scheduleOf(connected *stripe.Account) PayoutSchedule {
	schedule := PayoutSchedule{WeeklyDays: []string{}, MonthlyDays: []int{}}
	if connected.Settings == nil || connected.Settings.Payouts == nil || connected.Settings.Payouts.Schedule == nil {
		return schedule
	}
	set := connected.Settings.Payouts.Schedule
	schedule.Interval = string(set.Interval)
	for _, day := range set.WeeklyPayoutDays {
		schedule.WeeklyDays = append(schedule.WeeklyDays, string(day))
	}
	if len(schedule.WeeklyDays) == 0 && set.WeeklyAnchor != "" {
		schedule.WeeklyDays = append(schedule.WeeklyDays, set.WeeklyAnchor)
	}
	for _, day := range set.MonthlyPayoutDays {
		schedule.MonthlyDays = append(schedule.MonthlyDays, int(day))
	}
	if len(schedule.MonthlyDays) == 0 && set.MonthlyAnchor > 0 {
		schedule.MonthlyDays = append(schedule.MonthlyDays, int(set.MonthlyAnchor))
	}
	return schedule
}

func bankOf(connected *stripe.Account) *Bank {
	if connected.ExternalAccounts == nil {
		return nil
	}
	for _, external := range connected.ExternalAccounts.Data {
		if bank := external.BankAccount; bank != nil && bank.DefaultForCurrency && string(bank.Currency) == payoutCurrency {
			return &Bank{Name: bank.BankName, Last4: bank.Last4}
		}
		if card := external.Card; card != nil && card.DefaultForCurrency && string(card.Currency) == payoutCurrency {
			return &Bank{Name: string(card.Brand) + " debit card", Last4: card.Last4}
		}
	}
	return nil
}
