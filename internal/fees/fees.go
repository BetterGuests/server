package fees

const (
	CommissionPercent = 10
	FixedCents        = 30

	percent  = 100
	halfCent = percent / 2
)

func HostBookingFee(baseCents int) int {
	if baseCents <= 0 {
		return 0
	}
	return (baseCents*CommissionPercent+halfCent)/percent + FixedCents
}
