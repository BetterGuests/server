package deployment

import (
	"strings"
	"testing"
)

func env(values map[string]string) func(string) string {
	return func(name string) string { return values[name] }
}

func TestBackgroundJobs(t *testing.T) {
	cases := map[string]struct {
		values map[string]string
		want   bool
	}{
		"a laptop runs none":                    {map[string]string{}, false},
		"railway run on a laptop runs none":     {map[string]string{"RAILWAY_ENVIRONMENT_ID": "e"}, false},
		"a deployment runs them":                {map[string]string{"RAILWAY_DEPLOYMENT_ID": "d"}, true},
		"a deployment can turn them off":        {map[string]string{"RAILWAY_DEPLOYMENT_ID": "d", "BACKGROUND_JOBS_ENABLED": "false"}, false},
		"a laptop can ask for them":             {map[string]string{"BACKGROUND_JOBS_ENABLED": "true"}, true},
		"surrounding space in the flag is fine": {map[string]string{"BACKGROUND_JOBS_ENABLED": " true "}, true},
	}
	for name, test := range cases {
		got, err := BackgroundJobs(env(test.values))
		if err != nil || got != test.want {
			t.Errorf("%s: got %v, %v; want %v", name, got, err, test.want)
		}
	}
	if _, err := BackgroundJobs(env(map[string]string{"BACKGROUND_JOBS_ENABLED": "yes please"})); err == nil {
		t.Error("an unreadable flag must be refused")
	}
}

func TestAllowMigration(t *testing.T) {
	const tunnel = "postgres://migrator:secret@127.0.0.1:15432/railway?sslmode=disable"
	if err := AllowMigration(env(nil), tunnel); err == nil {
		t.Error("a laptop must not migrate an unnamed database")
	}
	if err := AllowMigration(env(map[string]string{"MIGRATE_TARGET": "127.0.0.1:55432/betterguests_test"}), tunnel); err == nil {
		t.Error("naming another database must not allow this one")
	}
	if err := AllowMigration(env(map[string]string{"MIGRATE_TARGET": "127.0.0.1:15432/railway"}), tunnel); err != nil {
		t.Errorf("the named database must be allowed: %v", err)
	}
	if err := AllowMigration(env(map[string]string{"RAILWAY_DEPLOYMENT_ID": "d"}), tunnel); err != nil {
		t.Errorf("a deployment must be allowed: %v", err)
	}
	if err := AllowMigration(env(map[string]string{"MIGRATE_TARGET": "/"}), "host=db dbname=x"); err == nil {
		t.Error("a connection string without a readable target must be refused")
	}
}

func TestAllowMigrationNeverRepeatsThePassword(t *testing.T) {
	err := AllowMigration(env(nil), "postgres://migrator:secret@127.0.0.1:15432/railway")
	if err == nil || strings.Contains(err.Error(), "secret") || !strings.Contains(err.Error(), "127.0.0.1:15432/railway") {
		t.Errorf("error must name the target without credentials, got %v", err)
	}
}
