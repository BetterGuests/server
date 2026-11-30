package db

import (
	"context"
	"os"
	"testing"
	"time"
)

// TestEveryForeignKeyHasAnIndex enforces migrations README rule 3: each
// foreign key in the app schema must be the leading columns of some index, so
// cascades and joins on it don't scan the whole table.
func TestEveryForeignKeyHasAnIndex(t *testing.T) {
	migrationURL := os.Getenv("TEST_MIGRATION_DATABASE_URL")
	migratorRole := os.Getenv("DB_EXPECTED_MIGRATOR_ROLE")
	if migrationURL == "" || migratorRole == "" {
		t.Skip("set TEST_MIGRATION_DATABASE_URL and DB_EXPECTED_MIGRATOR_ROLE to check foreign-key indexes")
	}
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()
	pool := openTestPool(t, ctx, migrationURL, migratorRole, 1)
	defer pool.Close()

	rows, err := pool.Query(ctx, `
		SELECT c.conrelid::regclass::text || ' (' || c.conname || ')'
		FROM pg_constraint c
		WHERE c.contype = 'f' AND c.connamespace = 'app'::regnamespace
		  AND NOT EXISTS (
		      SELECT 1 FROM pg_index i
		      WHERE i.indrelid = c.conrelid
		        AND (i.indkey::int2[])[0:cardinality(c.conkey) - 1] @> c.conkey
		        AND (i.indkey::int2[])[0:cardinality(c.conkey) - 1] <@ c.conkey)
		ORDER BY 1`)
	if err != nil {
		t.Fatal(err)
	}
	defer rows.Close()
	for rows.Next() {
		var missing string
		if err := rows.Scan(&missing); err != nil {
			t.Fatal(err)
		}
		t.Errorf("foreign key without an index: %s", missing)
	}
	if err := rows.Err(); err != nil {
		t.Fatal(err)
	}
}
