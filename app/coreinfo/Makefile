# Builds kiln-coreinfo for the consoles: 32-bit ARM, hard float, linked
# against glibc 2.17 so that it runs on every firmware's glibc. The cores of
# the Miyoo and of the RG35XXSP are all of this kind.
#
# usage: make -C coreinfo OUT=<output file>
ZIG ?= zig
# zig resolves relative paths against $PWD, which make -C does not update,
# so the paths are absolute.
OUT ?= $(CURDIR)/kiln-coreinfo
SRC := $(CURDIR)/coreinfo.c

$(OUT): $(SRC)
	$(ZIG) cc -target arm-linux-gnueabihf.2.17 -mcpu=cortex_a7 -O2 -s -Wall -Werror \
		-o $@ $< -ldl

.PHONY: clean
clean:
	rm -f $(OUT)
