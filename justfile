# project justfile

import? '.just/template-sync.just'
import? '.just/repo-toml.just'
import? '.just/pr-hook.just'
import? '.just/copilot.just'
import? '.just/claude.just'
import? '.just/shellcheck.just'
import? '.just/compliance.just'
import? '.just/gh-process.just'
import? '.just/cue-verify.just'
import? '.just/hooks.just'

# rustup-managed toolchain (no brew rust). Pinning through rustup keeps a
# Homebrew cargo earlier in PATH from winning. "stable" here overrides
# rust-toolchain.toml, so if that file ever pins a version, change this too.
cargo := "rustup run stable cargo"

# just list (default)
list_recipes:
  just --list

# run the code and see how it goes
[group('Rust')]
try:
  just with_secrets {{cargo}} run

# run with backtrace enabled
[group('Rust')]
backtrace:
  RUST_BACKTRACE=1 just with_secrets {{cargo}} run

# what have you broken?
[group('Rust')]
check:
  {{cargo}} fmt --check
  {{cargo}} check
  {{cargo}} clippy
  {{cargo}} test --workspace

# check dependencies for security vulnerabilities
[group('Rust')]
audit:
  {{cargo}} audit

# fail if any crates.io dependency can be published by a blocked owner
# (requires cargo-supply-chain and jq; BLOCKED_PUBLISHERS is space separated)
[group('Rust')]
supply_chain:
    #!/usr/bin/env bash
    set -euo pipefail # strict mode without tracing
    blocked="${BLOCKED_PUBLISHERS:-tyrchen}"
    # Same max age on both calls: once update succeeds the cache is fresh,
    # so json never falls back to per-crate crates.io API lookups.
    max_age="${SUPPLY_CHAIN_CACHE_MAX_AGE:-2d}"
    report=$(mktemp)
    trap 'rm -f "$report"' EXIT
    # Same as the cargo variable, spelled out because shellcheck cannot parse it here.
    rustup run stable cargo supply-chain update --cache-max-age="$max_age"
    rustup run stable cargo supply-chain json --cache-max-age="$max_age" > "$report"

    # An empty or partial report must never pass as clean.
    crates=$(jq '.crates_io_crates | length' "$report")
    publishers=$(jq '[.crates_io_crates[][]] | length' "$report")
    if [[ "$crates" -eq 0 || "$publishers" -eq 0 ]]; then
        echo "::error::cargo supply-chain reported $crates crates and $publishers publishers; refusing to call that clean"
        exit 1
    fi
    unowned=$(jq -r '.crates_io_crates | to_entries[] | select(.value | length == 0) | .key' "$report")
    if [[ -n "$unowned" ]]; then
        echo "::error::crates with no publisher data, so they could not be checked: $unowned"
        exit 1
    fi
    foreign=$(jq -r '.not_audited.foreign_crates[]?' "$report")
    if [[ -n "$foreign" ]]; then
        echo "::error::dependencies not from crates.io cannot be checked: $foreign"
        exit 1
    fi

    # Logins match exactly (case-insensitively, as GitHub logins are); a team
    # login looks like github:<org>:<team>, so a blocked org name matches too.
    hits=$(jq -r --arg blocked "$blocked" '
        ($blocked | ascii_downcase | split(" ") | map(select(length > 0))) as $b
        | .crates_io_crates | to_entries[] | .key as $crate | .value[]
        | (.login | ascii_downcase) as $login
        | ($login | split(":")) as $parts
        | select(any($b[]; . == $login) or (.kind == "team" and any($b[]; . == $parts[1])))
        | "\($crate) is publishable by \(.login)"
    ' "$report")
    if [[ -n "$hits" ]]; then
        while IFS= read -r hit; do
            echo "::error::$hit"
        done <<< "$hits"
        exit 1
    fi
    echo "{{GREEN}}$crates crates.io crates checked, none publishable by: $blocked{{NORMAL}}"

# generate lcov.info coverage report for Codecov (requires cargo-llvm-cov)
[group('Rust')]
coverage:
  {{cargo}} llvm-cov --workspace --lcov --output-path lcov.info

# add a crate dependancy
[group('Rust')]
newdep crate_name:
  {{cargo}} add {{crate_name}}
  {{cargo}} doc

# update dependencies in Cargo.lock (within Cargo.toml semver ranges)
[group('Rust')]
update_deps:
  {{cargo}} update --verbose
  {{cargo}} check
  @git diff --stat Cargo.lock

# run cargo with OpenSRS credentials available
[group('Rust')]
run_with_creds subcommand="sync":
  just with_secrets {{cargo}} run {{subcommand}}

# run tests with OpenSRS credentials available
[group('Rust')]
test_with_creds:
  just with_secrets {{cargo}} test

# verify 1Password CLI is authenticated
[group('Secrets')]
op_status:
  @op account list || echo "Not signed in. Run: just op_signin"

# sign in to 1Password (interactive)
[group('Secrets')]
op_signin:
  op signin

# test fnox can retrieve OpenSRS credentials
[group('Secrets')]
fnox_test:
  @echo "Testing fnox retrieval..."
  @fnox get OPENSRS_USERNAME || echo "Failed to retrieve username"
  @fnox get OPENSRS_CREDENTIAL || echo "Failed to retrieve credential"

# export secrets to environment and run a command
[group('Secrets')]
[positional-arguments]
with_secrets +command:
  #!/usr/bin/env bash
  set -euo pipefail
  OPENSRS_USERNAME=$(fnox get OPENSRS_USERNAME | tail -1)
  OPENSRS_CREDENTIAL=$(fnox get OPENSRS_CREDENTIAL | tail -1)
  export OPENSRS_USERNAME OPENSRS_CREDENTIAL
  exec "$@"

# preview what cargo-dist will build (dry run)
[group('Release')]
dist_plan:
  ~/.cargo/bin/dist plan

# build release artifacts locally (for testing)
[group('Release')]
dist_build:
  ~/.cargo/bin/dist build

# verify cargo-dist configuration
[group('Release')]
dist_check:
  ~/.cargo/bin/dist init --yes

# make a release with binaries (cargo-dist)
[group('Release')]
rust_release rel_version:
    #!/usr/bin/env bash
    set -euo pipefail

    REL_VERSION="{{rel_version}}"

    # Validate version format (vX.Y.Z)
    if [[ ! "$REL_VERSION" =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
        echo "Error: Version must be in format vX.Y.Z (e.g., v0.1.0)"
        exit 1
    fi

    echo "Creating and pushing tag $REL_VERSION..."
    git tag "$REL_VERSION"
    git push origin "$REL_VERSION"

    echo "Tag pushed. GitHub Actions will build binaries and create release."
    echo "Watch progress: https://github.com/fini-net/macaw/actions"

    sleep 5
    git pull
