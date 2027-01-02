.DEFAULT_GOAL := check

SHELL := /bin/bash -euo pipefail

RELEASE_IT := bunx --minimum-release-age 3d release-it

.PHONY: lint
lint:
	bun fmt --check
	cargo fmt --all -- --check
	cargo clippy --locked --all-targets -- -D warnings
	plutil -lint -s Info.plist
	plutil -convert xml1 -o - Info.plist | diff -u Info.plist -
	shfmt -d build.sh
	shellcheck build.sh

.PHONY: lint-fix
lint-fix:
	bun fmt
	cargo fmt --all
	plutil -convert xml1 Info.plist
	shfmt -w build.sh

.PHONY: check-vulns
check-vulns:
	env -u GIT_INDEX_FILE cargo audit

.PHONY: check-licenses
check-licenses:
	cargo about generate --locked --fail --target "$$(rustc --print host-tuple)" -o /dev/null about.hbs

.PHONY: test
test:
	cargo llvm-cov --locked --summary-only --fail-under-lines 25

.PHONY: check-static
check-static: lint
	lefthook validate
	actionlint

.PHONY: check-static-fix
check-static-fix: lint-fix
	$(MAKE) check-static

.PHONY: check
check: check-static check-vulns check-licenses test

.PHONY: check-fix
check-fix: lint-fix
	$(MAKE) check

.PHONY: build
build:
	./build.sh

.PHONY: release-patch
release-patch:
	$(RELEASE_IT) patch

.PHONY: release-minor
release-minor:
	$(RELEASE_IT) minor

.PHONY: release-major
release-major:
	$(RELEASE_IT) major
