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
