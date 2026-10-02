# BTF Viewer V2 (Rust) — build and clean
#
#   make -C BTFViewer/rust         # release build of the whole workspace (default)
#   make -C BTFViewer/rust build   # same as above
#   make -C BTFViewer/rust clean   # remove build artifacts (cargo clean)
#   make -C BTFViewer/rust smoke   # release build, then the headless smoke test

CARGO ?= cargo

.DEFAULT_GOAL := build

.PHONY: build clean smoke

build:
	$(CARGO) build --workspace --release

smoke:
	$(CARGO) build --release -p btfviewer
	bash tests/smoke.sh "$$($(CARGO) metadata --format-version 1 --no-deps | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')/release/btfviewer"

clean:
	$(CARGO) clean
