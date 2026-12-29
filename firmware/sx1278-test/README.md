# SX1278 test bridge

Bench firmware for checking sdrmodem against a real Semtech SX1278 (Ai-Thinker Ra-02 module).
It turns a Black Pill (STM32F411CE) into a USB serial bridge: you configure the radio's FSK
packet engine or LoRa modem with text commands, transmit hex payloads and get received packets
back with RSSI, SNR and frequency error. It is a verification tool, not part of sdrmodem.

## Wiring

| Ra-02 | Black Pill |
|---|---|
| 3.3V | 3V3 (not 5 V) |
| GND | GND |
| NSS | PB12 |
| SCK | PB13 |
| MISO | PB14 |
| MOSI | PB15 |
| RESET | PA7 (driven open-drain) |
| DIO0 | PA0 (also the KEY button: don't press it) |
| DIO1 | PA1 |

The module needs its antenna (IPEX connector) before transmitting. The Black Pill's own USB
port is the command interface (`/dev/serial/by-id/*SX1278_test_bridge*`).

## Build and flash

Needs `arm-none-eabi-gcc`, `make` and OpenOCD with an ST-Link on SWD (SWDIO PA13, SWCLK PA14,
GND). The Makefile fetches a pinned libopencm3 the first time.

```
make            # build/sx1278-test.elf
make flash      # SWD at 1 MHz (faster is unreliable on long jumper wires)
make restore BACKUP=path/to/backup.bin   # write a saved image back
```

Close STM32CubeProgrammer (or click Disconnect) before flashing: two programs on one ST-Link
garble SWD. To keep the board's original firmware, dump it first:
`openocd -f interface/stlink.cfg -f target/stm32f4x.cfg -c "init; dump_image orig.bin 0x08000000 0x80000; shutdown"`.

## Commands

One command per line; replies start with `ok` or `err`.

| Command | |
|---|---|
| `selftest` | SPI, reset, DIO0/DIO1, PLL lock and noise floor (transmits nothing) |
| `status` | current settings |
| `freq <Hz>`, `pwr <2-17>` | carrier frequency, PA_BOOST output power in dBm |
| `fsk br= fdev= rxbw= afcbw= sync= len=var\|N addr=hex\|off crc=none\|ccitt\|ibm white=0\|1 pre= pol=aa\|55 shape=0\|1.0\|0.5\|0.3` | FSK packet engine (unset keys take defaults) |
| `lora sf= bw= cr=5-8 sync= pre= hdr=exp\|imp len= crc=0\|1 ldro=auto\|0\|1 iq=0\|1` | LoRa modem |
| `tx <hex>` | send one packet; replies when it has gone out |
| `rx`, `idle` | receive continuously / stop |
| `reg <addr> [value]`, `pin [rst 0\|1]` | raw register and pin access |

Received packets are printed as `rx fsk len= crc= rssi= fei= data=…` or
`rx lora len= crc= cr= rssi= snr= fei= data=…`.

## Tools

- `tools/sx1278.py`: send commands, e.g. `tools/sx1278.py selftest "lora sf=9" "tx 48656c6c6f"`,
  or `--listen 30` to print received packets.
- `tools/interop.py`: the interop matrix. It starts sdrmodem on a Pluto, sets both sides to the
  same settings and compares random payloads in one or both directions:
  `tools/interop.py --list`, `tools/interop.py --dir both all`. The Pluto transmits only in the
  `sdr2sx` direction, armed for 433.4–433.6 MHz at `--tx-atten` dB (default 40).

Results on the bench (Ra-02 at +2 dBm, Pluto+ at 40 dB attenuation, 433.5 MHz): all 11 FSK and
13 LoRa cases pass 5/5 in both directions.
