# Set WASI_SDK_PATH to the unpacked WASI SDK directory.
AVENGER ?= avenger
WASI_CLANG = $(WASI_SDK_PATH)/bin/clang
WASM_CFLAGS = --target=wasm32-wasip1 -std=c11 -O2 -Wall -Wextra
WASM_LDFLAGS = -nostartfiles -Wl,--no-entry,--export-memory,--max-memory=268435456

function.wasm: function.c avenger.h Makefile
	@test -n "$(WASI_SDK_PATH)" && test -x "$(WASI_CLANG)" || \
	    { echo "Set WASI_SDK_PATH to the WASI SDK directory." >&2; exit 1; }
	@set -eu; \
	    tmp=$$(mktemp ./function.wasm.XXXXXX); \
	    trap 'rm -f "$$tmp"' EXIT; \
	    trap 'exit 1' HUP INT TERM; \
	    "$(WASI_CLANG)" $(WASM_CFLAGS) function.c $(WASM_LDFLAGS) -o "$$tmp"; \
	    "$(AVENGER)" wasm check "$$tmp"; \
	    chmod 644 "$$tmp"; \
	    mv -f "$$tmp" $@

.PHONY: check clean
check:
	"$(AVENGER)" wasm check function.wasm

clean:
	rm -f function.wasm
