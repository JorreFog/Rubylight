# SPDX-License-Identifier: GPL-2.0-only
# Test programs. Need libdrm.
CFLAGS ?= -O2 -g -Wall -Wextra -Wno-missing-field-initializers -Wno-sign-compare
CPPFLAGS += -I../rubylight-vdisplay/include/uapi $(shell pkg-config --cflags libdrm)
LDLIBS += $(shell pkg-config --libs libdrm) -lpthread

all: rvd-test rvd-bench

%: %.c comp.h
	$(CC) $(CPPFLAGS) $(CFLAGS) $(LDFLAGS) $< -o $@ $(LDLIBS)

clean:
	$(RM) rvd-test rvd-bench

.PHONY: all clean
