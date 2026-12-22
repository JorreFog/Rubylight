# SPDX-License-Identifier: GPL-2.0-only
# make                       build for the running kernel
# make KDIR=/path/to/build   build for another one
KDIR ?= /lib/modules/$(shell uname -r)/build

# A module has to be built with its kernel's compiler: CachyOS uses clang.
ifneq ($(shell grep -s '^CONFIG_CC_IS_CLANG=y' $(KDIR)/.config),)
LLVM ?= 1
export LLVM
endif

modules modules_install clean:
	$(MAKE) -C $(KDIR) M=$(CURDIR) $@

.PHONY: modules modules_install clean
.DEFAULT_GOAL := modules
