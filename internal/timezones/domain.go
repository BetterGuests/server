package timezones

type Finder interface {
	GetTimezoneName(longitude, latitude float64) string
}
