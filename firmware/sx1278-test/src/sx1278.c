#include "sx1278.h"

#include <string.h>

#include <libopencm3/stm32/gpio.h>
#include <libopencm3/stm32/rcc.h>
#include <libopencm3/stm32/spi.h>

#include "board.h"
#include "usb_cdc.h"

#define FXOSC 32000000ULL

/* Common registers */
#define REG_FIFO 0x00
#define REG_OPMODE 0x01
#define REG_FRF_MSB 0x06
#define REG_PA_CONFIG 0x09
#define REG_PA_RAMP 0x0A
#define REG_LNA 0x0C
#define REG_DIO_MAP1 0x40
#define REG_VERSION 0x42
#define REG_PA_DAC 0x4D

/* FSK/OOK registers */
#define F_BITRATE_MSB 0x02
#define F_FDEV_MSB 0x04
#define F_RSSI_VALUE 0x11
#define F_RX_CONFIG 0x0D
#define F_RX_BW 0x12
#define F_AFC_BW 0x13
#define F_AFC_FEI 0x1A
#define F_AFC_MSB 0x1B
#define F_FEI_MSB 0x1D
#define F_PREAMBLE_DETECT 0x1F
#define F_PREAMBLE_MSB 0x25
#define F_SYNC_CONFIG 0x27
#define F_SYNC_VALUE1 0x28
#define F_PACKET_CONFIG1 0x30
#define F_PACKET_CONFIG2 0x31
#define F_PAYLOAD_LENGTH 0x32
#define F_NODE_ADRS 0x33
#define F_FIFO_THRESH 0x35
#define F_IRQ_FLAGS1 0x3E
#define F_IRQ_FLAGS2 0x3F
#define F_BITRATE_FRAC 0x5D

/* LoRa registers */
#define L_FIFO_ADDR_PTR 0x0D
#define L_FIFO_TX_BASE 0x0E
#define L_FIFO_RX_BASE 0x0F
#define L_FIFO_RX_CURRENT 0x10
#define L_IRQ_FLAGS_MASK 0x11
#define L_IRQ_FLAGS 0x12
#define L_RX_NB_BYTES 0x13
#define L_MODEM_STAT 0x18
#define L_PKT_SNR 0x19
#define L_PKT_RSSI 0x1A
#define L_HOP_CHANNEL 0x1C
#define L_MODEM_CONFIG1 0x1D
#define L_MODEM_CONFIG2 0x1E
#define L_SYMB_TIMEOUT 0x1F
#define L_PREAMBLE_MSB 0x20
#define L_PAYLOAD_LENGTH 0x22
#define L_MAX_PAYLOAD 0x23
#define L_MODEM_CONFIG3 0x26
#define L_FEI_MSB 0x28
#define L_DETECT_OPTIMIZE 0x31
#define L_INVERT_IQ 0x33
#define L_HIGH_BW_OPT1 0x36
#define L_DETECTION_THRESHOLD 0x37
#define L_SYNC_WORD 0x39
#define L_HIGH_BW_OPT2 0x3A
#define L_INVERT_IQ2 0x3B

#define MODE_SLEEP 0
#define MODE_STDBY 1
#define MODE_FSTX 2
#define MODE_TX 3
#define MODE_FSRX 4
#define MODE_RX 5 /* FSK RX / LoRa RXCONTINUOUS */
#define MODE_CAD 7
#define OPMODE_LORA 0x80
#define OPMODE_LF 0x08 /* LowFrequencyModeOn: band 2/3 (< 525 MHz) */

static int lora_mode;
uint8_t sx_partial[32];
uint16_t sx_partial_len;
uint8_t sx_partial_flags;
volatile uint32_t sx_partial_count;
static struct sx_fsk_cfg fsk;
static struct sx_lora_cfg lora;
static uint32_t freq_hz = 433500000;

/* RX state */
static int rx_active;
static int fsk_sync_seen;
static uint32_t fsk_sync_ms;
static uint16_t fsk_count;

static inline void nss(int level)
{
	if (level)
		gpio_set(GPIOB, GPIO12);
	else
		gpio_clear(GPIOB, GPIO12);
}

uint8_t sx_read(uint8_t reg)
{
	nss(0);
	spi_xfer(SPI2, reg & 0x7F);
	uint8_t v = spi_xfer(SPI2, 0);
	nss(1);
	return v;
}

void sx_write(uint8_t reg, uint8_t val)
{
	nss(0);
	spi_xfer(SPI2, reg | 0x80);
	spi_xfer(SPI2, val);
	nss(1);
}

static void sx_burst_write(uint8_t reg, const uint8_t *buf, uint16_t len)
{
	nss(0);
	spi_xfer(SPI2, reg | 0x80);
	for (uint16_t i = 0; i < len; i++)
		spi_xfer(SPI2, buf[i]);
	nss(1);
}

static void sx_burst_read(uint8_t reg, uint8_t *buf, uint16_t len)
{
	nss(0);
	spi_xfer(SPI2, reg & 0x7F);
	for (uint16_t i = 0; i < len; i++)
		buf[i] = spi_xfer(SPI2, 0);
	nss(1);
}

static void set_mode(uint8_t mode)
{
	sx_write(REG_OPMODE, (lora_mode ? OPMODE_LORA : 0) | OPMODE_LF | mode);
}

static void wait_mode_ready(void)
{
	/* FSK: ModeReady in IrqFlags1. LoRa has no such flag; a short wait is enough. */
	uint32_t t0 = millis();
	if (!lora_mode) {
		while (!(sx_read(F_IRQ_FLAGS1) & 0x80) && millis() - t0 < 10)
			;
	} else {
		delay_ms(1);
	}
}

void sx_standby(void)
{
	set_mode(MODE_STDBY);
	wait_mode_ready();
	rx_active = 0;
}

/* Switch between FSK and LoRa (only allowed from sleep). */
static void select_modem(int to_lora)
{
	set_mode(MODE_SLEEP);
	delay_ms(1);
	lora_mode = to_lora;
	set_mode(MODE_SLEEP);
	delay_ms(1);
	set_mode(MODE_STDBY);
	wait_mode_ready();
}

uint8_t sx_init(void)
{
	rcc_periph_clock_enable(RCC_GPIOA);
	rcc_periph_clock_enable(RCC_GPIOB);
	rcc_periph_clock_enable(RCC_SPI2);

	gpio_mode_setup(GPIOB, GPIO_MODE_OUTPUT, GPIO_PUPD_NONE, GPIO12);
	gpio_set(GPIOB, GPIO12);
	gpio_mode_setup(GPIOB, GPIO_MODE_AF, GPIO_PUPD_NONE, GPIO13 | GPIO15);
	gpio_mode_setup(GPIOB, GPIO_MODE_AF, GPIO_PUPD_PULLUP, GPIO14);
	gpio_set_af(GPIOB, GPIO_AF5, GPIO13 | GPIO14 | GPIO15);
	gpio_set_output_options(GPIOB, GPIO_OTYPE_PP, GPIO_OSPEED_25MHZ, GPIO12 | GPIO13 | GPIO15);

	/* DIO0 = PA0, DIO1 = PA1: inputs with pull-down so a broken wire reads 0. */
	gpio_mode_setup(GPIOA, GPIO_MODE_INPUT, GPIO_PUPD_PULLDOWN, GPIO0 | GPIO1);

	/* APB1 48 MHz / 8 = 6 MHz SCK, mode 0, MSB first. */
	spi_init_master(SPI2, SPI_CR1_BAUDRATE_FPCLK_DIV_8, SPI_CR1_CPOL_CLK_TO_0_WHEN_IDLE,
			SPI_CR1_CPHA_CLK_TRANSITION_1, SPI_CR1_DFF_8BIT, SPI_CR1_MSBFIRST);
	spi_enable_software_slave_management(SPI2);
	spi_set_nss_high(SPI2);
	spi_enable(SPI2);

	/* RST = PA7, active low, open-drain (the SX127x has its own pull-up). */
	gpio_set(GPIOA, GPIO7);
	gpio_set_output_options(GPIOA, GPIO_OTYPE_OD, GPIO_OSPEED_2MHZ, GPIO7);
	gpio_mode_setup(GPIOA, GPIO_MODE_OUTPUT, GPIO_PUPD_NONE, GPIO7);
	sx_reset_pulse();

	lora_mode = 0;
	rx_active = 0;
	return sx_read(REG_VERSION);
}

int sx_is_lora(void)
{
	return lora_mode;
}

int sx_set_freq(uint32_t hz)
{
	if (hz < 137000000 || hz > 525000000)
		return -1;
	freq_hz = hz;
	uint64_t frf = ((uint64_t)hz << 19) / FXOSC;
	uint8_t b[3] = {(uint8_t)(frf >> 16), (uint8_t)(frf >> 8), (uint8_t)frf};
	sx_burst_write(REG_FRF_MSB, b, 3);
	return 0;
}

int sx_set_power(int dbm)
{
	/* Ra-02: PA_BOOST only. Pout = 17 - (15 - OutputPower) dBm, 2..17 dBm. */
	if (dbm < 2 || dbm > 17)
		return -1;
	sx_write(REG_PA_DAC, 0x84);
	sx_write(REG_PA_CONFIG, 0x80 | 0x70 | (uint8_t)(dbm - 2));
	return 0;
}

/* Smallest SX127x RX filter (single-sided) >= hz. Returns the register value. */
static uint8_t rxbw_reg(uint32_t hz, uint32_t *actual)
{
	static const uint8_t mant[3] = {16, 20, 24};
	uint32_t best = 0xFFFFFFFF;
	uint8_t reg = 0x01; /* 250 kHz */
	for (int e = 1; e <= 7; e++) {
		for (int m = 0; m < 3; m++) {
			uint32_t bw = (uint32_t)(FXOSC / ((uint64_t)mant[m] << (e + 2)));
			if (bw >= hz && bw < best) {
				best = bw;
				reg = (uint8_t)((m << 3) | e);
			}
		}
	}
	if (best == 0xFFFFFFFF)
		best = 250000;
	if (actual)
		*actual = best;
	return reg;
}

int sx_fsk_apply(const struct sx_fsk_cfg *c)
{
	if (c->bitrate < 600 || c->bitrate > 250000 || c->sync_len < 1 || c->sync_len > 8)
		return -1;
	if (!c->variable && (c->fixed_len < 1 || c->fixed_len > 2047))
		return -1;
	fsk = *c;
	select_modem(0);
	sx_set_freq(freq_hz);

	uint32_t v = (uint32_t)((FXOSC * 16 + c->bitrate / 2) / c->bitrate);
	sx_write(F_BITRATE_MSB, (uint8_t)(v >> 12));
	sx_write(F_BITRATE_MSB + 1, (uint8_t)(v >> 4));
	sx_write(F_BITRATE_FRAC, (uint8_t)(v & 0x0F));

	uint32_t fd = (uint32_t)((((uint64_t)c->fdev) << 19) / FXOSC);
	sx_write(F_FDEV_MSB, (uint8_t)((fd >> 8) & 0x3F));
	sx_write(F_FDEV_MSB + 1, (uint8_t)fd);

	sx_write(REG_PA_RAMP, (uint8_t)((c->shaping & 3) << 5) | 0x09);

	uint32_t occ = c->fdev + c->bitrate / 2;
	sx_write(F_RX_BW, rxbw_reg(c->rxbw ? c->rxbw : occ + 4000, 0));
	sx_write(F_AFC_BW, rxbw_reg(c->afcbw ? c->afcbw : occ + 20000, 0));
	sx_write(REG_LNA, 0x20);
	sx_write(F_RX_CONFIG, 0x1E);       /* AFC auto, AGC auto, trigger on preamble */
	sx_write(F_AFC_FEI, 0x01);         /* AfcAutoClearOn */
	sx_write(F_PREAMBLE_DETECT, 0xAA); /* on, 2 bytes, 10 chip errors */

	sx_write(F_PREAMBLE_MSB, (uint8_t)(c->preamble >> 8));
	sx_write(F_PREAMBLE_MSB + 1, (uint8_t)c->preamble);
	sx_write(F_SYNC_CONFIG, (c->preamble_55 ? 0x20 : 0) | 0x10 | (uint8_t)(c->sync_len - 1));
	sx_burst_write(F_SYNC_VALUE1, c->sync, c->sync_len);

	uint8_t pc1 = 0x08; /* CrcAutoClearOff: deliver bad-CRC packets too */
	if (c->variable)
		pc1 |= 0x80;
	if (c->whitening)
		pc1 |= 0x40;
	if (c->crc != SX_CRC_NONE)
		pc1 |= 0x10;
	if (c->crc == SX_CRC_IBM)
		pc1 |= 0x01;
	if (c->addr_on)
		pc1 |= 0x02; /* match NodeAddress */
	sx_write(F_PACKET_CONFIG1, pc1);
	uint16_t plen = c->variable ? 255 : c->fixed_len;
	sx_write(F_PACKET_CONFIG2, 0x40 | (uint8_t)((plen >> 8) & 0x07));
	sx_write(F_PAYLOAD_LENGTH, (uint8_t)plen);
	sx_write(F_NODE_ADRS, c->node);
	sx_write(F_FIFO_THRESH, 0x80 | 0x20);
	sx_write(REG_DIO_MAP1, 0x00);
	return 0;
}

static const uint32_t lora_bws[10] = {7800, 10400, 15600, 20800, 31250,
				      41700, 62500, 125000, 250000, 500000};

int sx_lora_apply(const struct sx_lora_cfg *c)
{
	int bwi = -1;
	for (int i = 0; i < 10; i++)
		if (lora_bws[i] == c->bw)
			bwi = i;
	if (bwi < 0 || c->sf < 6 || c->sf > 12 || c->cr < 5 || c->cr > 8)
		return -1;
	if (c->sf == 6 && !c->implicit)
		return -2; /* SF6 only works with an implicit header */
	lora = *c;
	select_modem(1);
	sx_set_freq(freq_hz);

	int ldro = c->ldro;
	if (ldro < 0) /* symbol time > 16 ms */
		ldro = ((1000UL << c->sf) / c->bw) > 16;
	lora.ldro = (int8_t)ldro;

	sx_write(L_MODEM_CONFIG1, (uint8_t)((bwi << 4) | ((c->cr - 4) << 1) | (c->implicit ? 1 : 0)));
	sx_write(L_MODEM_CONFIG2, (uint8_t)((c->sf << 4) | (c->crc ? 0x04 : 0)));
	sx_write(L_MODEM_CONFIG3, (uint8_t)((ldro ? 0x08 : 0) | 0x04));
	sx_write(L_SYMB_TIMEOUT, 0x64);
	sx_write(L_PREAMBLE_MSB, (uint8_t)(c->preamble >> 8));
	sx_write(L_PREAMBLE_MSB + 1, (uint8_t)c->preamble);
	sx_write(L_PAYLOAD_LENGTH, c->implicit ? c->len : 1);
	sx_write(L_MAX_PAYLOAD, 0xFF);
	sx_write(L_SYNC_WORD, c->sync);
	sx_write(REG_LNA, 0x20);
	if (c->sf == 6) {
		sx_write(L_DETECT_OPTIMIZE, (sx_read(L_DETECT_OPTIMIZE) & 0xF8) | 0x05);
		sx_write(L_DETECTION_THRESHOLD, 0x0C);
	} else {
		sx_write(L_DETECT_OPTIMIZE, (sx_read(L_DETECT_OPTIMIZE) & 0xF8) | 0x03);
		sx_write(L_DETECTION_THRESHOLD, 0x0A);
	}
	/* Errata 2.1: sensitivity at 500 kHz bandwidth (410-525 MHz band). */
	if (bwi == 9) {
		sx_write(L_HIGH_BW_OPT1, 0x02);
		sx_write(L_HIGH_BW_OPT2, 0x7F);
	} else {
		sx_write(L_HIGH_BW_OPT1, 0x03);
	}
	if (c->iq_invert) {
		sx_write(L_INVERT_IQ, 0x66);
		sx_write(L_INVERT_IQ2, 0x19);
	} else {
		sx_write(L_INVERT_IQ, 0x27);
		sx_write(L_INVERT_IQ2, 0x1D);
	}
	sx_write(L_IRQ_FLAGS_MASK, 0x00);
	sx_write(L_IRQ_FLAGS, 0xFF);
	sx_write(REG_DIO_MAP1, 0x00);
	return 0;
}

static int fsk_tx(const uint8_t *buf, uint16_t len)
{
	uint8_t head[2];
	uint16_t nhead = 0;
	if (fsk.variable) {
		uint16_t l = len + (fsk.addr_on ? 1 : 0);
		if (l > 255)
			return -1;
		head[nhead++] = (uint8_t)l;
	} else if (len + (fsk.addr_on ? 1 : 0) != fsk.fixed_len) {
		return -2;
	}
	if (fsk.addr_on)
		head[nhead++] = fsk.node;

	sx_standby();
	sx_write(F_IRQ_FLAGS2, 0x10); /* FifoOverrun: clears the FIFO */
	uint16_t total = nhead + len, sent = 0;
	/* Pre-fill up to 64 bytes, then top up while transmitting. */
	while (sent < total && sent < 64) {
		uint8_t b = sent < nhead ? head[sent] : buf[sent - nhead];
		sx_write(REG_FIFO, b);
		sent++;
	}
	uint32_t t0 = millis();
	set_mode(MODE_TX);
	uint32_t limit = (uint32_t)(((uint64_t)(total + fsk.preamble + 16) * 8 * 1000) / fsk.bitrate) + 200;
	while (sent < total) {
		if (!(sx_read(F_IRQ_FLAGS2) & 0x80)) { /* not FifoFull */
			uint8_t b = sent < nhead ? head[sent] : buf[sent - nhead];
			sx_write(REG_FIFO, b);
			sent++;
		}
		if (millis() - t0 > limit)
			break;
	}
	while (!(sx_read(F_IRQ_FLAGS2) & 0x08)) { /* PacketSent */
		usb_cdc_poll();
		if (millis() - t0 > limit) {
			sx_standby();
			return -3;
		}
	}
	int ms = (int)(millis() - t0);
	sx_standby();
	return ms;
}

static int lora_tx(const uint8_t *buf, uint16_t len)
{
	if (len < 1 || len > 255)
		return -1;
	if (lora.implicit && len != lora.len)
		return -2;
	sx_standby();
	sx_write(L_FIFO_TX_BASE, 0);
	sx_write(L_FIFO_ADDR_PTR, 0);
	sx_burst_write(REG_FIFO, buf, len);
	sx_write(L_PAYLOAD_LENGTH, (uint8_t)len);
	sx_write(L_IRQ_FLAGS, 0xFF);
	uint32_t t0 = millis();
	set_mode(MODE_TX);
	while (!(sx_read(L_IRQ_FLAGS) & 0x08)) { /* TxDone */
		usb_cdc_poll();
		if (millis() - t0 > 30000) {
			sx_standby();
			return -3;
		}
	}
	int ms = (int)(millis() - t0);
	sx_write(L_IRQ_FLAGS, 0xFF);
	if (lora.implicit)
		sx_write(L_PAYLOAD_LENGTH, lora.len);
	sx_standby();
	return ms;
}

int sx_tx(const uint8_t *buf, uint16_t len)
{
	return lora_mode ? lora_tx(buf, len) : fsk_tx(buf, len);
}

void sx_rx_start(void)
{
	sx_standby();
	if (lora_mode) {
		sx_write(L_FIFO_RX_BASE, 0);
		sx_write(L_FIFO_ADDR_PTR, 0);
		sx_write(L_IRQ_FLAGS, 0xFF);
	} else {
		sx_write(F_IRQ_FLAGS2, 0x10);
		fsk_sync_seen = 0;
		fsk_count = 0;
	}
	set_mode(MODE_RX);
	rx_active = 1;
}

static int16_t s16(uint8_t msb, uint8_t lsb)
{
	return (int16_t)(((uint16_t)msb << 8) | lsb);
}

static int fsk_rx_poll(struct sx_packet *p)
{
	uint8_t f1 = sx_read(F_IRQ_FLAGS1);
	if (!fsk_sync_seen && (f1 & 0x01)) { /* SyncAddressMatch */
		fsk_sync_seen = 1;
		fsk_sync_ms = millis();
		fsk_count = 0;
		p->rssi_x10 = (int16_t)(-(int)sx_read(F_RSSI_VALUE) * 5);
		int32_t afc = s16(sx_read(F_AFC_MSB), sx_read(F_AFC_MSB + 1));
		int32_t fei = s16(sx_read(F_FEI_MSB), sx_read(F_FEI_MSB + 1));
		p->freq_err = (int32_t)(((int64_t)(afc + fei) * (int64_t)FXOSC) >> 19);
	}
	if (!fsk_sync_seen)
		return 0;
	/* PayloadReady/CrcOk are cleared as soon as the FIFO is empty, so keep the last
	 * byte of the packet in the FIFO until PayloadReady has been seen. */
	uint8_t f2;
	for (;;) {
		f2 = sx_read(F_IRQ_FLAGS2);
		if (f2 & 0x04) /* PayloadReady */
			break;
		if (f2 & 0x40) /* FifoEmpty */
			break;
		uint32_t expected = fsk.variable ? (fsk_count >= 1 ? 1u + p->data[0] : 0) : fsk.fixed_len;
		if (expected && (uint32_t)fsk_count + 1 >= expected)
			break; /* wait for PayloadReady before taking the last byte */
		uint8_t b = sx_read(REG_FIFO);
		if (fsk_count < sizeof(p->data))
			p->data[fsk_count++] = b;
	}
	if (f2 & 0x04) { /* PayloadReady: CRC result is valid now; drain the rest */
		uint8_t crc_ok = (f2 & 0x02) != 0;
		while (!(sx_read(F_IRQ_FLAGS2) & 0x40)) {
			uint8_t b = sx_read(REG_FIFO);
			if (fsk_count < sizeof(p->data))
				p->data[fsk_count++] = b;
		}
		uint16_t off = 0;
		p->lora = 0;
		p->crc_ok = crc_ok;
		p->crc_present = fsk.crc != SX_CRC_NONE;
		if (fsk.variable)
			off = 1;
		p->has_addr = fsk.addr_on;
		if (fsk.addr_on && fsk_count > off)
			p->addr = p->data[off++];
		p->len = fsk_count > off ? fsk_count - off : 0;
		memmove(p->data, p->data + off, p->len);
		sx_rx_start();
		return 1;
	}
	/* Sync seen but no packet: restart after the longest possible packet. */
	uint32_t maxbytes = fsk.variable ? 257 : fsk.fixed_len + 2;
	if (millis() - fsk_sync_ms > (maxbytes * 8 * 1000) / fsk.bitrate + 100) {
		sx_partial_len = fsk_count;
		memcpy(sx_partial, p->data, fsk_count < sizeof(sx_partial) ? fsk_count : sizeof(sx_partial));
		sx_partial_flags = f2;
		sx_partial_count++;
		sx_rx_start();
	}
	return 0;
}

static int lora_rx_poll(struct sx_packet *p)
{
	uint8_t f = sx_read(L_IRQ_FLAGS);
	if (!(f & 0x40)) /* RxDone */
		return 0;
	uint8_t n = sx_read(L_RX_NB_BYTES);
	sx_write(L_FIFO_ADDR_PTR, sx_read(L_FIFO_RX_CURRENT));
	sx_burst_read(REG_FIFO, p->data, n);
	p->len = n;
	p->lora = 1;
	p->has_addr = 0;
	p->crc_present = (sx_read(L_HOP_CHANNEL) & 0x40) != 0;
	p->crc_ok = !(f & 0x20);
	p->cr = (uint8_t)((sx_read(L_MODEM_STAT) >> 5) + 4);
	if (lora.implicit)
		p->cr = lora.cr;
	int8_t snr = (int8_t)sx_read(L_PKT_SNR);
	int rssi = -164 + sx_read(L_PKT_RSSI);
	if (snr < 0)
		rssi += snr / 4;
	p->snr_x4 = snr;
	p->rssi_x10 = (int16_t)(rssi * 10);
	uint8_t fe[3];
	sx_burst_read(L_FEI_MSB, fe, 3);
	int32_t raw = ((int32_t)(fe[0] & 0x0F) << 16) | ((int32_t)fe[1] << 8) | fe[2];
	if (raw & 0x80000)
		raw -= 0x100000;
	/* Ferr = raw * 2^24 / Fxosc * BW / 500 kHz */
	p->freq_err = (int32_t)((int64_t)raw * (1LL << 24) * (int64_t)lora.bw / ((int64_t)FXOSC * 500000));
	sx_write(L_IRQ_FLAGS, 0xFF);
	return 1;
}

int sx_rx_poll(struct sx_packet *p)
{
	if (!rx_active)
		return 0;
	return lora_mode ? lora_rx_poll(p) : fsk_rx_poll(p);
}

int sx_dio(int n)
{
	return gpio_get(GPIOA, n == 0 ? GPIO0 : GPIO1) != 0;
}

static int rst_fault;

int sx_rst_fault(void)
{
	return rst_fault;
}

void sx_reset_pulse(void)
{
	/* If A7 still reads high while pulled low, it is wired to a supply:
	 * release it at once instead of fighting it. */
	gpio_clear(GPIOA, GPIO7);
	for (volatile int i = 0; i < 200; i++)
		;
	if (gpio_get(GPIOA, GPIO7)) {
		gpio_set(GPIOA, GPIO7);
		rst_fault = 1;
		return;
	}
	rst_fault = 0;
	delay_ms(2);
	gpio_set(GPIOA, GPIO7);
	delay_ms(10);
	lora_mode = 0;
	rx_active = 0;
}

void sx_select(int to_lora)
{
	select_modem(to_lora);
}

void sx_mode(uint8_t mode)
{
	set_mode(mode);
}
