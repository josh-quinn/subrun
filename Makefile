.PHONY: build test lint fmt fmt-check node-test shell-check secrets hooks check

build:
	cargo build

test:
	cargo test
	node --test --test-timeout=15000 extensions/subrun-lm-bridge/test/server.test.mjs

lint:
	cargo fmt --check
	cargo clippy --all-targets -- -D warnings

fmt:
	cargo fmt

fmt-check:
	cargo fmt --check

node-test:
	node --test --test-timeout=15000 extensions/subrun-lm-bridge/test/server.test.mjs

shell-check:
	shellcheck .githooks/* scripts/*.sh deploy/qubes/proxyvm-redirect.sh deploy/qubes/install-guest-ca.sh deploy/qubes/qubes-rpc/subrun.Proxy deploy/linux/rootless-netns.sh deploy/macos/subrun-pf-redirect.sh

secrets:
	gitleaks git --log-opts="--all" --redact --no-banner .

hooks:
	git config core.hooksPath .githooks
	chmod +x .githooks/commit-msg .githooks/pre-push

check: lint test shell-check secrets
	@if command -v actionlint >/dev/null 2>&1; then actionlint; fi
