#!/usr/bin/env bash
set -euo pipefail

database_url="${1:-}"
if [ -z "$database_url" ]; then
	echo "usage: $0 <admin-database-url>" >&2
	exit 1
fi

sees_all_rows="$(psql "$database_url" --no-psqlrc --tuples-only --no-align \
	--command='SELECT rolsuper OR rolbypassrls FROM pg_roles WHERE rolname = current_user')"
if [ "$sees_all_rows" != "t" ]; then
	echo "refusing to back up: this role is limited by row-level security; use the admin connection" >&2
	exit 1
fi

backup_dir="${BACKUP_DIR:-./backups}"
mkdir -p "$backup_dir"

timestamp="$(date -u +%Y%m%dT%H%M%SZ)"
out_file="$backup_dir/betterguests-$timestamp.dump"

echo "Backing up to $out_file ..."
pg_dump --format=custom --file="$out_file" "$database_url"

echo "Done: $out_file ($(du -h "$out_file" | cut -f1))"
