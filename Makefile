.PHONY: help build test release run-server run-sim clean

.DEFAULT_GOAL := help

help:
	@echo "Available targets:"
	@echo "  make build       - Compile debug builds for all workspace crates"
	@echo "  make test        - Run all workspace unit tests"
	@echo "  make release     - Compile optimized production builds (--release)"
	@echo "  make run-server  - Run the DeskOS server"
	@echo "  make run-sim     - Run the desktop simulator"
	@echo "  make clean       - Remove build artifacts"

build:
	cargo build --workspace

test:
	cargo test --workspace

release:
	cargo build --workspace --release

run-server:
	cargo run -p server

run-sim:
	cargo run -p sim

clean:
	cargo clean
