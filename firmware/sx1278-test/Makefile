# SX1278 test bridge for a WeAct Black Pill (STM32F411CE) + Ai-Thinker Ra-02.
# Bench verification tool for sdrmodem only; not part of the sdrmodem release.
#
#   make            fetch libopencm3 (pinned), build build/sx1278-test.elf
#   make flash      program it through an ST-Link with OpenOCD
#   make restore BACKUP=file.bin   write a raw flash image back

LIBOPENCM3_URL ?= https://github.com/libopencm3/libopencm3.git
LIBOPENCM3_REV ?= a3977e14519e4cff8d1feb96445655465797908b
OPENCM3_DIR    := libopencm3

PREFIX  ?= arm-none-eabi-
CC      := $(PREFIX)gcc
OBJCOPY := $(PREFIX)objcopy
SIZE    := $(PREFIX)size
OPENOCD ?= openocd
# Keep SWD at 1 MHz: the stock stm32f4x.cfg raises it to 2-8 MHz on reset,
# which is unreliable over jumper wires.
OCDFLAGS := -f interface/stlink.cfg -f target/stm32f4x.cfg -c "adapter speed 1000" \
            -c "stm32f4x.cpu configure -event reset-start {adapter speed 1000}" \
            -c "stm32f4x.cpu configure -event reset-init {adapter speed 1000}"

ARCH    := -mcpu=cortex-m4 -mthumb -mfloat-abi=hard -mfpu=fpv4-sp-d16
CFLAGS  := $(ARCH) -DSTM32F4 -Os -g -std=c11 -Wall -Wextra -Wshadow -Wno-unused-parameter \
           -ffunction-sections -fdata-sections -I$(OPENCM3_DIR)/include
LDFLAGS := $(ARCH) -nostartfiles -Tstm32f411ce.ld -L$(OPENCM3_DIR)/lib -Wl,--gc-sections \
           --specs=nano.specs -Wl,-Map=build/sx1278-test.map
LDLIBS  := -lopencm3_stm32f4 -Wl,--start-group -lc -lgcc -lnosys -Wl,--end-group

SRCS := src/main.c src/usb_cdc.c src/sx1278.c
OBJS := $(SRCS:src/%.c=build/%.o)
LIB  := $(OPENCM3_DIR)/lib/libopencm3_stm32f4.a

all: build/sx1278-test.elf build/sx1278-test.bin

$(OPENCM3_DIR)/Makefile:
	git -c advice.detachedHead=false clone -q $(LIBOPENCM3_URL) $(OPENCM3_DIR)
	git -C $(OPENCM3_DIR) -c advice.detachedHead=false checkout -q $(LIBOPENCM3_REV)

$(LIB): $(OPENCM3_DIR)/Makefile
	$(MAKE) -C $(OPENCM3_DIR) TARGETS=stm32/f4 PREFIX=$(PREFIX) -s

build/%.o: src/%.c src/*.h $(LIB)
	@mkdir -p build
	$(CC) $(CFLAGS) -c $< -o $@

build/sx1278-test.elf: $(OBJS) stm32f411ce.ld
	$(CC) $(LDFLAGS) $(OBJS) $(LDLIBS) -o $@
	$(SIZE) $@

build/sx1278-test.bin: build/sx1278-test.elf
	$(OBJCOPY) -O binary $< $@

flash: build/sx1278-test.elf
	$(OPENOCD) $(OCDFLAGS) -c "program $< verify reset exit"

restore:
	@test -n "$(BACKUP)" || { echo "usage: make restore BACKUP=file.bin"; exit 1; }
	$(OPENOCD) $(OCDFLAGS) -c "program $(BACKUP) 0x08000000 verify reset exit"

clean:
	rm -rf build

.PHONY: all flash restore clean
