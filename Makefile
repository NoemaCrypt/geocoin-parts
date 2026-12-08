.PHONY: help fmt fmt-check clippy test check build demo demo-finance demo-print clean

help:
	@echo "GeoCoin Parts — Rust Workspace"
	@echo "  make check         — fmt-check + clippy (-D warnings) + workspace tests + script syntax"
	@echo "  make test          — run all workspace unit & integration tests"
	@echo "  make build         — build optimized release binaries"
	@echo "  make fmt           — format all Rust crates"
	@echo "  make clippy        — strict clippy across all workspace targets"
	@echo "  make demo          — run E2E accounting cycle (scripts/demo-cycle.sh 100)"
	@echo "  make demo-finance  — run E2E finance contour cycle (scripts/demo-finance-cycle.sh)"
	@echo "  make demo-print    — generate sample PDF/SVG labels after demo"
	@echo "  make clean         — remove temporary demo outputs and build artifacts"

fmt:
	cargo fmt --all

fmt-check:
	cargo fmt --all --check

clippy:
	cargo clippy --workspace --all-targets -- -D warnings

test:
	cargo test --workspace

check: fmt-check clippy test
	bash -n scripts/*.sh
	@test -z "$$(find . -name '*.py' -not -path './.git/*' -not -path './target/*')"

build:
	cargo build --release --workspace

demo:
	bash scripts/demo-cycle.sh 100

demo-finance:
	bash scripts/demo-finance-cycle.sh

demo-print:
	bash scripts/demo-print.sh demo-out/cycle/batch-0001 12 cantabria

clean:
	rm -rf demo-out fin-demo
	cargo clean
