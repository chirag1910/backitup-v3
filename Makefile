# Short names for the Rust commands. Run `make help` to see them.
# Needs GNU make: winget install ezwinports.make

# Always run recipes with cmd, so results do not depend on which shells are installed.
SHELL := cmd.exe
.SHELLFLAGS := /c

# Use the toolchain kept in .tools, when this checkout has one.
ifneq ($(wildcard .tools/cargo/bin/cargo.exe),)
export CARGO_HOME := $(CURDIR)/.tools/cargo
export RUSTUP_HOME := $(CURDIR)/.tools/rustup
export PATH := $(CURDIR)/.tools/cargo/bin;$(CURDIR)/.tools/w64devkit/w64devkit/bin;$(PATH)
export LIBRARY_PATH := $(CURDIR)/.tools/rustup/toolchains/stable-x86_64-pc-windows-gnu/lib/rustlib/x86_64-pc-windows-gnu/lib/self-contained
export TMP := $(CURDIR)/.tools/tmp
export TEMP := $(CURDIR)/.tools/tmp
CARGO := $(CURDIR)/.tools/cargo/bin/cargo.exe
else
CARGO := cargo
endif

# Where the built app looks for new releases.
export BACKITUP_UPDATE_REPO := chirag1910/backitup-v3

# Extra options for the command line, for example: make cli ARGS="status"
ARGS := --help

ISCC := C:/Program Files (x86)/Inno Setup 6/ISCC.exe

.PHONY: help dev run cli check test fmt build installer clean

help:
	@echo make run        - open the app
	@echo make dev        - open the app, rebuild and reopen on every save
	@echo make cli        - run a command, add ARGS=status
	@echo make check      - fast compile check
	@echo make test       - run all tests
	@echo make fmt        - tidy the code
	@echo make build      - release build in target/release
	@echo make installer  - build the setup program, needs Inno Setup 6
	@echo make clean      - delete build output

dev:
	powershell -NoProfile -ExecutionPolicy Bypass -File scripts\dev-ui.ps1

run:
	$(CARGO) run -p backitup-cli -- ui

cli:
	$(CARGO) run -p backitup-cli -- $(ARGS)

check:
	$(CARGO) check --workspace --all-targets

test:
	$(CARGO) test --workspace

fmt:
	$(CARGO) fmt --all

build:
	$(CARGO) build --release -p backitup-cli

installer: build
	"$(ISCC)" installer/backitup.iss

clean:
	$(CARGO) clean
