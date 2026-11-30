package stays

import "time"

func ArrivalOpensAt(checkInAt time.Time, approvedAt *time.Time) time.Time {
	opens := checkInAt.Add(-ArrivalLeadTime)
	if approvedAt == nil {
		return opens
	}
	freeUntil := approvedAt.Add(FreeAfterApproval)
	if freeUntil.After(checkInAt) {
		freeUntil = checkInAt
	}
	if freeUntil.After(opens) {
		return freeUntil
	}
	return opens
}
