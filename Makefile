.DEFAULT_GOAL := help

# The repository that `make run` opens.
REPO ?= .

.PHONY: build
build: ## Build target/debug/giti
	cargo build --locked

.PHONY: run
run: ## Build and open a repository, such as make run REPO=~/project
	cargo run --locked -- $(REPO)

.PHONY: release
release: ## Build the optimized target/release/giti
	cargo build --release --locked

.PHONY: install
install: ## Install giti in ~/.cargo/bin
	cargo install --locked --path .

.PHONY: test
test: ## Run the tests
	cargo test --locked

.PHONY: lint
lint: ## Check the formatting and run clippy
	cargo fmt --check
	cargo clippy --all-targets --locked -- -D warnings

.PHONY: fmt
fmt: ## Format the code
	cargo fmt

.PHONY: check
check: lint test ## Run lint and test

.PHONY: clean
clean: ## Delete everything that was built
	cargo clean

.PHONY: help
help: ## Show this help
	@awk -F ':.*## ' '/^[a-z]+:.*## / { printf "  %-10s %s\n", $$1, $$2 }' $(MAKEFILE_LIST)
