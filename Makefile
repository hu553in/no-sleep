.DEFAULT_GOAL := check

ACTIONLINT := bunx --minimum-release-age 259200 github-actionlint
RELEASE_IT := bunx --minimum-release-age 259200 release-it
SHELLCHECK := bunx --minimum-release-age 259200 shellcheck

.PHONY: lint
lint:
	bun fmt --check
	cargo fmt --all -- --check
	cargo clippy --locked --all-targets -- -D warnings
	plutil -lint -s Info.plist
	shfmt -d build.sh
	$(SHELLCHECK) build.sh

.PHONY: lint-fix
lint-fix:
	bun fmt
	cargo fmt --all
	shfmt -w build.sh

.PHONY: check-hooks
check-hooks:
	bunx --minimum-release-age 259200 lefthook validate

.PHONY: check-vulns
check-vulns:
	env -u GIT_INDEX_FILE cargo audit

.PHONY: check-licenses
check-licenses:
	cargo about generate --locked --fail --target "$$(rustc --print host-tuple)" -o /dev/null about.hbs

.PHONY: test
test:
	cargo test --locked

.PHONY: check-workflows
check-workflows:
	$(ACTIONLINT)

.PHONY: check
check: lint check-hooks check-vulns check-licenses test check-workflows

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
