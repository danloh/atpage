#!/bin/sh
# Formats what `cargo fmt` can't reach: the Leptos `view!` macros
# (leptosfmt, see leptosfmt.toml), then the Rust around them (cargo fmt),
# then the CSS, HTML and JS (Prettier, see .prettierrc.json).
#
# Usage: scripts/fmt.sh          format in place
#        scripts/fmt.sh --check  only report unformatted files (exit 1 if any)
#
# Needs leptosfmt: cargo install leptosfmt --locked
set -eu

cd "$(dirname "$0")/.."

check=""
[ "${1:-}" = "--check" ] && check=1

if ! command -v leptosfmt >/dev/null 2>&1; then
	echo "leptosfmt not found: cargo install leptosfmt --locked" >&2
	exit 1
fi

web="input.css shared/styles/*.css index.html tailwind.config.js"

if [ -n "$check" ]; then
	leptosfmt --quiet --check 'src/**/*.rs' 'shared/**/*.rs'
	cargo fmt --check
	# shellcheck disable=SC2086
	npx -y prettier@3 --check $web
else
	leptosfmt --quiet 'src/**/*.rs' 'shared/**/*.rs'
	cargo fmt
	# shellcheck disable=SC2086
	npx -y prettier@3 --write --log-level warn $web
fi
