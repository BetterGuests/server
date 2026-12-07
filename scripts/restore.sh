#!/usr/bin/env bash
set -euo pipefail

if [ $# -ne 2 ]; then
	echo "usage: $0 <backup-file> <database-url>" >&2
	exit 1
fi

backup_file="$1"
database_url="$2"

if [ ! -f "$backup_file" ]; then
	echo "no such backup file: $backup_file" >&2
	exit 1
fi

target="${database_url#*://}"
target="${target##*@}"
target="${target%%\?*}"
if [ "${RESTORE_TARGET:-}" != "$target" ]; then
	echo "refusing to restore: this drops and recreates everything in $target" >&2
	echo "to do that on purpose, set RESTORE_TARGET=$target for this one command" >&2
	exit 1
fi

echo "Restoring $backup_file into $target ..."
pg_restore --clean --if-exists --single-transaction --exit-on-error --dbname="$database_url" "$backup_file"

echo "Restore complete."
