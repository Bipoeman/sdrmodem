/* Minimal SX1276/77/78 driver for an Ai-Thinker Ra-02 (433 MHz, PA_BOOST only).
 *
 * Wiring (Black Pill F411):  SPI2 PB12 NSS, PB13 SCK, PB14 MISO, PB15 MOSI,
 *                            RST PA7, DIO0 PA0, DIO1 PA1.
 * Everything is polled through the IRQ flag registers; DIO0/DIO1 are only
 * configured as inputs. */
#pragma once
#include <stdint.h>

enum sx_crc { SX_CRC_NONE = 0, SX_CRC_CCITT = 1, SX_CRC_IBM = 2 };

struct sx_fsk_cfg {
	uint32_t bitrate;     /* bit/s */
	uint32_t fdev;        /* Hz */
	uint32_t rxbw;        /* single-sided Hz, 0 = auto */
	uint32_t afcbw;       /* single-sided Hz, 0 = auto */
	uint8_t sync[8];
	uint8_t sync_len;     /* 1..8 */
	uint8_t variable;     /* 1 = length byte, 0 = fixed */
	uint16_t fixed_len;   /* fixed mode: bytes incl. address byte */
	uint8_t addr_on;      /* address byte after the length byte */
	uint8_t node;         /* address to send / to match */
	uint8_t crc;          /* enum sx_crc */
	uint8_t whitening;
	uint16_t preamble;    /* bytes */
	uint8_t preamble_55;  /* 1 = 0x55 preamble, 0 = 0xAA */
	uint8_t shaping;      /* 0 none, 1 BT1.0, 2 BT0.5, 3 BT0.3 */
};

struct sx_lora_cfg {
	uint8_t sf;           /* 6..12 */
	uint32_t bw;          /* Hz, one of the 10 SX127x bandwidths */
	uint8_t cr;           /* 5..8 meaning 4/5..4/8 */
	uint8_t sync;         /* sync word, 0x12 private / 0x34 LoRaWAN */
	uint16_t preamble;    /* symbols */
	uint8_t implicit;     /* implicit header */
	uint8_t len;          /* implicit mode payload length */
	uint8_t crc;          /* payload CRC on */
	int8_t ldro;          /* -1 auto, 0 off, 1 on */
	uint8_t iq_invert;
};

struct sx_packet {
	uint8_t data[2048];
	uint16_t len;
	uint8_t lora;
	uint8_t crc_ok;       /* 1 ok, 0 bad */
	uint8_t crc_present;  /* LoRa: header says CRC on */
	uint8_t addr;         /* FSK with address byte */
	uint8_t has_addr;
	uint8_t cr;           /* LoRa: coding rate from header (5..8) */
	int16_t rssi_x10;     /* dBm * 10 */
	int16_t snr_x4;       /* LoRa SNR dB * 4 */
	int32_t freq_err;     /* Hz: FSK AFC correction + FEI, LoRa FEI */
};

/* Reset the chip and return RegVersion (0x12 for SX1276/77/78). */
uint8_t sx_init(void);
uint8_t sx_read(uint8_t reg);
void sx_write(uint8_t reg, uint8_t val);

int sx_set_freq(uint32_t hz);
int sx_set_power(int dbm);
int sx_fsk_apply(const struct sx_fsk_cfg *c);
int sx_lora_apply(const struct sx_lora_cfg *c);
int sx_is_lora(void);

/* Transmit one packet; blocks until sent. Returns airtime in ms, or <0. */
int sx_tx(const uint8_t *buf, uint16_t len);
void sx_rx_start(void);
void sx_standby(void);
/* Call often while receiving. Returns 1 when *p holds a packet. */
int sx_rx_poll(struct sx_packet *p);

/* Self-test helpers. */
int sx_dio(int n);              /* level of DIO0 / DIO1 */
void sx_reset_pulse(void);      /* pulse RST; chip back to FSK defaults */
int sx_rst_fault(void);         /* last pulse found A7 held high externally */
void sx_select(int to_lora);    /* switch modem (via sleep), end in standby */
void sx_mode(uint8_t mode);     /* raw RegOpMode mode bits */

/* Debug: last FSK reception that matched the sync word but never completed. */
extern uint8_t sx_partial[32];
extern uint16_t sx_partial_len;
extern uint8_t sx_partial_flags;
extern volatile uint32_t sx_partial_count;
