#!/usr/bin/env bash
# Installs the plugin into a fresh storefront outside this repository, the way a shop would:
# copies host/ (the core and this plugin only) into an empty directory, publishes the
# core's views, migrates an empty PostgreSQL database, and runs the host's tests, which keep the
# plugin out of checkout until it is enabled and buy a simple product through Stripe Checkout (local double).
#
#   DATABASE_URL=postgres://user:password@127.0.0.1:5432/empty_db tools/install-check.sh
#
# PLUGIN_GIT and PLUGIN_REV install the plugin from a Git revision instead of this checkout.
set -euo pipefail

plugin_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
work_dir=${WORK_DIR:-$(mktemp -d -t stripe-host.XXXXXX)}
: "${DATABASE_URL:?set DATABASE_URL to an empty PostgreSQL database}"

case "$work_dir" in
    "$plugin_dir"*) echo "WORK_DIR must be outside the plugin's directory" >&2; exit 1 ;;
esac

if [[ -e "$work_dir" && -n "$(ls -A "$work_dir")" ]]; then
    echo "WORK_DIR $work_dir is not empty; it is left untouched. Pass a missing or empty directory." >&2
    exit 1
fi
mkdir -p "$work_dir"

echo "host directory: $work_dir"
cp -R "$plugin_dir/host/." "$work_dir/"
cd "$work_dir"

if [[ -n "${PLUGIN_GIT:-}" ]]; then
    plugin="rusty-register-stripe = { git = \"$PLUGIN_GIT\", rev = \"${PLUGIN_REV:?set PLUGIN_REV with PLUGIN_GIT}\" }"
else
    plugin="rusty-register-stripe = { path = \"$plugin_dir\" }"
fi
sed -i.bak "s|^rusty-register-stripe = .*|$plugin|" Cargo.toml && rm Cargo.toml.bak
sed -i.bak "s|\.\./\.\./tests/stripe/|$plugin_dir/tests/stripe/|" tests/install.rs && rm tests/install.rs.bak

export RUST_MIN_STACK=16777216
# Resolve the fresh host against the same core revision as the plugin's tests.
# Cargo adds the host and the requested plugin source to this copy of the lockfile.
cp "$plugin_dir/Cargo.lock" Cargo.lock
cargo tree -i rusty-register --depth 1
cargo run --locked -- key:generate
cargo run --locked -- rusty-register:publish
DATABASE_URL="$DATABASE_URL" cargo run --locked -- migrate --force
DATABASE_URL="$DATABASE_URL" cargo run --locked -- db:seed bagisto --force
DATABASE_URL="$DATABASE_URL" cargo run --locked -- migrate:status
TEST_DATABASE_URL="${TEST_DATABASE_URL:-$DATABASE_URL}" cargo test --locked -- --nocapture

echo "install check passed in $work_dir"
