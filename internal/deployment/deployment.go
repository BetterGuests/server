package deployment

import (
	"errors"
	"fmt"
	"net/url"
	"strconv"
	"strings"
)

var errUnreadableTarget = errors.New("refusing migrations: MIGRATION_DATABASE_URL must be a postgres:// URL naming a host and database")

func hosted(lookup func(string) string) bool {
	return lookup("RAILWAY_DEPLOYMENT_ID") != ""
}

func BackgroundJobs(lookup func(string) string) (bool, error) {
	value := strings.TrimSpace(lookup("BACKGROUND_JOBS_ENABLED"))
	if value == "" {
		return hosted(lookup), nil
	}
	enabled, err := strconv.ParseBool(value)
	if err != nil {
		return false, errors.New("BACKGROUND_JOBS_ENABLED must be true or false")
	}
	return enabled, nil
}

func AllowMigration(lookup func(string) string, databaseURL string) error {
	if hosted(lookup) {
		return nil
	}
	parsed, err := url.Parse(databaseURL)
	if err != nil || parsed.Host == "" || strings.Trim(parsed.Path, "/") == "" {
		return errUnreadableTarget
	}
	target := parsed.Host + parsed.Path
	if lookup("MIGRATE_TARGET") != target {
		return fmt.Errorf("refusing migrations from this machine: to change %s on purpose, set MIGRATE_TARGET=%s for this one command", target, target)
	}
	return nil
}
