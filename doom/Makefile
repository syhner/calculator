# DOOM for Casio fx-9860GII (SH7305, big-endian SH-4A-nofpu .g1a add-in)
#
# Runs identically on:
#   - Physical Casio fx-9860GII (OS 02.09.0201) via USB transfer (p7 / cahute)
#   - Emulator with real Casio OS ROM
#   - Emulator no-ROM HLE mode (web app)
#
# Usage (inside `nix develop`):
#   make WAD=/path/to/freedoom1.wad
#   make WAD=/path/to/doom1.wad MAPS=E1M1,E1M2

SH_CC      ?= sh3eb-elf-gcc
SH_OBJCOPY ?= sh3eb-elf-objcopy
SH_SIZE    ?= sh3eb-elf-size
PYTHON     ?= python3

OBJDIR  := build
WAD     ?=
MAPS    ?= E1M1
COMPACT ?= 1

WADFLAGS := --drop-audio --drop-demos --cull-graphics --keep-maps $(MAPS)
ifeq ($(COMPACT),1)
WADFLAGS += --compact
endif

INCLUDES := -Iinclude -Iplatform -Isource -isystem include_freestanding

CFLAGS := -m4-nofpu -mb -std=gnu11 -Os -ffreestanding \
          -fomit-frame-pointer -fno-asynchronous-unwind-tables -fno-unwind-tables \
          -ffunction-sections -fdata-sections \
          -Wall -Wno-unused-parameter -Wno-unused-function -Wno-sign-compare \
          -Wno-char-subscripts -Wno-implicit-fallthrough -Wno-misleading-indentation \
          -Wno-incompatible-pointer-types \
          $(INCLUDES)
LDFLAGS := -m4-nofpu -mb -nostdlib -nostartfiles -Wl,--gc-sections -Wl,-T,platform/fx9860g.ld
LIBGCC  := $(shell $(SH_CC) -m4-nofpu -mb -print-libgcc-file-name)
LIBDIR  := $(dir $(LIBGCC))
LIBS    := -Wl,--start-group $(LIBGCC) $(LIBDIR)/libgcc-4-300.a $(LIBDIR)/libgcc-Os-4-200.a -Wl,--end-group

ASM_SRC := platform/crt0.s
C_SRC   := $(sort $(wildcard source/*.c)) $(sort $(wildcard platform/*.c))

ASM_OBJ := $(patsubst %.s,$(OBJDIR)/%.o,$(ASM_SRC))
C_OBJ   := $(patsubst %.c,$(OBJDIR)/%.o,$(C_SRC))
OBJ     := $(ASM_OBJ) $(C_OBJ)

IWAD_C  := source/iwad/doom_iwad_data.c

.PHONY: all clean dirs

all: $(OBJDIR)/DOOM.g1a

dirs:
	@mkdir -p $(OBJDIR)/source $(OBJDIR)/platform source/iwad

$(IWAD_C): tools/bake_wad.py $(WAD) | dirs
	@if [ -z "$(WAD)" ]; then \
		echo "Error: pass WAD=/path/to/freedoom1.wad (or doom1.wad)"; exit 1; \
	fi
	$(PYTHON) tools/bake_wad.py "$(WAD)" "$@" --name doom_iwad $(WADFLAGS)

$(OBJDIR)/source/doom_iwad.o: source/doom_iwad.c $(IWAD_C) | dirs
	$(SH_CC) $(CFLAGS) -O0 -c $< -o $@

$(OBJDIR)/%.o: %.c | dirs
	$(SH_CC) $(CFLAGS) -c $< -o $@

$(OBJDIR)/%.o: %.s | dirs
	$(SH_CC) $(CFLAGS) -c $< -o $@

$(OBJDIR)/doom.elf: $(OBJ) platform/fx9860g.ld
	$(SH_CC) $(LDFLAGS) $(OBJ) $(LIBS) -o $@
	$(SH_SIZE) $@

$(OBJDIR)/doom.bin: $(OBJDIR)/doom.elf
	$(SH_OBJCOPY) -O binary $< $@

$(OBJDIR)/DOOM.g1a: $(OBJDIR)/doom.bin tools/pack_g1a.py
	$(PYTHON) tools/pack_g1a.py $< $@ --name @DOOM

clean:
	rm -rf $(OBJDIR) $(IWAD_C)
