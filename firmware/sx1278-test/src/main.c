/* SX1278 test bridge: text commands over USB serial. See ../README.md. */
#include <ctype.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include <libopencm3/cm3/nvic.h>
#include <libopencm3/cm3/systick.h>
#include <libopencm3/stm32/gpio.h>
#include <libopencm3/stm32/rcc.h>

#include "board.h"
#include "sx1278.h"
#include "usb_cdc.h"

static volatile uint32_t ms_ticks;

void sys_tick_handler(void)
{
	ms_ticks++;
}

uint32_t millis(void)
{
	return ms_ticks;
}

void delay_ms(uint32_t ms)
{
	uint32_t t0 = ms_ticks;
	while (ms_ticks - t0 < ms)
		usb_cdc_poll();
}

static void out(const char *fmt, ...) __attribute__((format(printf, 1, 2)));
static void out(const char *fmt, ...)
{
	static char buf[512];
	va_list ap;
	va_start(ap, fmt);
	int n = vsnprintf(buf, sizeof(buf), fmt, ap);
	va_end(ap);
	if (n > (int)sizeof(buf) - 1)
		n = sizeof(buf) - 1;
	usb_cdc_write(buf, (size_t)n);
}

/* ---- configuration state ---- */

static const struct sx_fsk_cfg fsk_defaults = {
	.bitrate = 4800, .fdev = 5000, .sync = {0x01, 0x01, 0x01, 0x01}, .sync_len = 4,
	.variable = 1, .fixed_len = 16, .crc = SX_CRC_CCITT, .preamble = 3,
};
static const struct sx_lora_cfg lora_defaults = {
	.sf = 7, .bw = 125000, .cr = 5, .sync = 0x12, .preamble = 8, .len = 16, .crc = 1, .ldro = -1,
};
static struct sx_fsk_cfg fsk;
static struct sx_lora_cfg lora;
static uint32_t freq = 433500000;
static int power = 2;
static int rx_on;
static uint8_t chip_version;

static int hexval(int c)
{
	if (c >= '0' && c <= '9')
		return c - '0';
	c = tolower(c);
	if (c >= 'a' && c <= 'f')
		return c - 'a' + 10;
	return -1;
}

/* Parse hex (optional 0x, spaces not allowed). Returns bytes or -1. */
static int parse_hex(const char *s, uint8_t *outb, int max)
{
	if (s[0] == '0' && (s[1] == 'x' || s[1] == 'X'))
		s += 2;
	int n = 0;
	while (s[0] && s[1]) {
		int hi = hexval(s[0]), lo = hexval(s[1]);
		if (hi < 0 || lo < 0 || n >= max)
			return -1;
		outb[n++] = (uint8_t)(hi << 4 | lo);
		s += 2;
	}
	return s[0] ? -1 : n;
}

static void print_hex(const uint8_t *b, int n)
{
	static const char d[] = "0123456789abcdef";
	char chunk[64];
	int k = 0;
	for (int i = 0; i < n; i++) {
		chunk[k++] = d[b[i] >> 4];
		chunk[k++] = d[b[i] & 15];
		if (k == sizeof(chunk)) {
			usb_cdc_write(chunk, k);
			k = 0;
		}
	}
	if (k)
		usb_cdc_write(chunk, k);
}

static void fmt_x10(char *b, size_t n, int v)
{
	snprintf(b, n, "%s%d.%d", v < 0 ? "-" : "", abs(v) / 10, abs(v) % 10);
}

static void print_status(void)
{
	if (sx_is_lora()) {
		out("ok status modem=lora freq=%lu pwr=%d sf=%u bw=%lu cr=4/%u sync=%02x pre=%u hdr=%s len=%u crc=%u ldro=%d iq=%u rx=%d\r\n",
		    (unsigned long)freq, power, lora.sf, (unsigned long)lora.bw, lora.cr, lora.sync, lora.preamble,
		    lora.implicit ? "imp" : "exp", lora.len, lora.crc, lora.ldro, lora.iq_invert, rx_on);
	} else {
		out("ok status modem=fsk freq=%lu pwr=%d br=%lu fdev=%lu sync=", (unsigned long)freq, power,
		    (unsigned long)fsk.bitrate, (unsigned long)fsk.fdev);
		print_hex(fsk.sync, fsk.sync_len);
		out(" len=");
		if (fsk.variable)
			out("var");
		else
			out("%u", fsk.fixed_len);
		out(" addr=");
		if (fsk.addr_on)
			out("%02x", fsk.node);
		else
			out("off");
		out(" crc=%s white=%u pre=%u pol=%s shape=%u rx=%d\r\n",
		    fsk.crc == SX_CRC_NONE ? "none" : fsk.crc == SX_CRC_IBM ? "ibm" : "ccitt", fsk.whitening,
		    fsk.preamble, fsk.preamble_55 ? "55" : "aa", fsk.shaping, rx_on);
	}
}

/* key=value tokenizer over a mutable line */
static char *next_tok(char **p)
{
	while (**p == ' ')
		(*p)++;
	if (!**p)
		return NULL;
	char *t = *p;
	while (**p && **p != ' ')
		(*p)++;
	if (**p)
		*(*p)++ = 0;
	return t;
}

static int cmd_fsk(char *args)
{
	struct sx_fsk_cfg c = fsk_defaults; /* every fsk command starts from defaults */
	char *t;
	while ((t = next_tok(&args))) {
		char *v = strchr(t, '=');
		if (!v) {
			out("err expected key=value: %s\r\n", t);
			return -1;
		}
		*v++ = 0;
		if (!strcmp(t, "br"))
			c.bitrate = strtoul(v, 0, 0);
		else if (!strcmp(t, "fdev"))
			c.fdev = strtoul(v, 0, 0);
		else if (!strcmp(t, "rxbw"))
			c.rxbw = strtoul(v, 0, 0);
		else if (!strcmp(t, "afcbw"))
			c.afcbw = strtoul(v, 0, 0);
		else if (!strcmp(t, "sync")) {
			int n = parse_hex(v, c.sync, 8);
			if (n < 1) {
				out("err sync must be 1-8 hex bytes\r\n");
				return -1;
			}
			c.sync_len = (uint8_t)n;
		} else if (!strcmp(t, "len")) {
			if (!strcmp(v, "var"))
				c.variable = 1;
			else {
				c.variable = 0;
				c.fixed_len = (uint16_t)strtoul(v, 0, 0);
			}
		} else if (!strcmp(t, "addr")) {
			if (!strcmp(v, "off"))
				c.addr_on = 0;
			else {
				c.addr_on = 1;
				c.node = (uint8_t)strtoul(v, 0, 16);
			}
		} else if (!strcmp(t, "crc")) {
			c.crc = !strcmp(v, "none") ? SX_CRC_NONE : !strcmp(v, "ibm") ? SX_CRC_IBM : SX_CRC_CCITT;
		} else if (!strcmp(t, "white"))
			c.whitening = (uint8_t)atoi(v);
		else if (!strcmp(t, "pre"))
			c.preamble = (uint16_t)strtoul(v, 0, 0);
		else if (!strcmp(t, "pol"))
			c.preamble_55 = !strcmp(v, "55");
		else if (!strcmp(t, "shape")) {
			c.shaping = !strcmp(v, "1.0") ? 1 : !strcmp(v, "0.5") ? 2 : !strcmp(v, "0.3") ? 3 : 0;
		} else {
			out("err unknown fsk key: %s\r\n", t);
			return -1;
		}
	}
	if (sx_fsk_apply(&c) < 0) {
		out("err invalid fsk settings\r\n");
		return -1;
	}
	fsk = c;
	sx_set_power(power);
	return 0;
}

static int cmd_lora(char *args)
{
	struct sx_lora_cfg c = lora_defaults;
	char *t;
	while ((t = next_tok(&args))) {
		char *v = strchr(t, '=');
		if (!v) {
			out("err expected key=value: %s\r\n", t);
			return -1;
		}
		*v++ = 0;
		if (!strcmp(t, "sf"))
			c.sf = (uint8_t)atoi(v);
		else if (!strcmp(t, "bw"))
			c.bw = strtoul(v, 0, 0);
		else if (!strcmp(t, "cr")) {
			const char *s = strchr(v, '/');
			c.cr = (uint8_t)atoi(s ? s + 1 : v);
		} else if (!strcmp(t, "sync"))
			c.sync = (uint8_t)strtoul(v, 0, 16);
		else if (!strcmp(t, "pre"))
			c.preamble = (uint16_t)strtoul(v, 0, 0);
		else if (!strcmp(t, "hdr"))
			c.implicit = !strcmp(v, "imp");
		else if (!strcmp(t, "len"))
			c.len = (uint8_t)strtoul(v, 0, 0);
		else if (!strcmp(t, "crc"))
			c.crc = (uint8_t)atoi(v);
		else if (!strcmp(t, "ldro"))
			c.ldro = !strcmp(v, "auto") ? -1 : (int8_t)atoi(v);
		else if (!strcmp(t, "iq"))
			c.iq_invert = (uint8_t)atoi(v);
		else {
			out("err unknown lora key: %s\r\n", t);
			return -1;
		}
	}
	int r = sx_lora_apply(&c);
	if (r == -2) {
		out("err SF6 needs hdr=imp\r\n");
		return -1;
	}
	if (r < 0) {
		out("err invalid lora settings\r\n");
		return -1;
	}
	lora = c;
	if (lora.ldro < 0)
		lora.ldro = (int8_t)(((1000UL << c.sf) / c.bw) > 16);
	sx_set_power(power);
	return 0;
}

/* ---- wiring self-test (receive-only; nothing is transmitted) ---- */

static int check(const char *name, int ok, const char *detail)
{
	out("selftest %s %s%s%s\r\n", ok ? "PASS" : "FAIL", name, detail[0] ? " " : "", detail);
	return ok ? 0 : 1;
}

static void cmd_selftest(void)
{
	char d[96];
	int fails = 0;
	rx_on = 0;
	sx_standby();

	/* 1. SPI read: version register. 0x00 or 0xFF means MISO stuck / no chip. */
	uint8_t ver = sx_read(0x42);
	snprintf(d, sizeof d, "RegVersion=0x%02x (expect 0x12)", ver);
	fails += check("spi-version", ver == 0x12, d);
	if (ver != 0x12) {
		out("ok selftest failures=%d (stopped: the chip does not answer over SPI)\r\n", fails);
		return;
	}

	/* 2. SPI write/read patterns on the eight sync-word registers (FSK). */
	sx_select(0);
	static const uint8_t pat[] = {0x00, 0xFF, 0x55, 0xAA, 0x01, 0x80, 0x5A, 0xA5,
				      0x02, 0x04, 0x08, 0x10, 0x20, 0x40, 0xFE, 0x7F};
	int bad = 0;
	uint8_t firstw = 0, firstr = 0;
	for (unsigned rep = 0; rep < 64; rep++) {
		for (unsigned i = 0; i < 8; i++) {
			uint8_t w = pat[(i + rep) % sizeof pat];
			sx_write(0x28 + i, w);
		}
		for (unsigned i = 0; i < 8; i++) {
			uint8_t w = pat[(i + rep) % sizeof pat], r = sx_read(0x28 + i);
			if (r != w && !bad++) {
				firstw = w;
				firstr = r;
			}
		}
	}
	if (bad)
		snprintf(d, sizeof d, "%d/512 mismatches, first wrote 0x%02x read 0x%02x", bad, firstw, firstr);
	else
		snprintf(d, sizeof d, "512 writes read back correctly at 6 MHz");
	fails += check("spi-readback", bad == 0, d);

	/* 3. RST: change registers, pulse reset, expect power-on defaults. */
	sx_write(0x28, 0x5A);
	sx_write(0x01, 0x08); /* sleep */
	sx_reset_pulse();
	if (sx_rst_fault()) {
		fails += check("rst", 0, "A7 stays high when pulled low: the RST wire is on a supply pin, not on RESET");
		goto after_rst;
	}
	uint8_t s1 = sx_read(0x28), om = sx_read(0x01);
	snprintf(d, sizeof d, "after reset RegSyncValue1=0x%02x (expect 0x55) RegOpMode=0x%02x (expect 0x09)", s1, om);
	fails += check("rst", s1 == 0x55 && om == 0x09, d);
after_rst:

	/* 4. DIO1 (PA1): map to FifoEmpty, toggle by writing/clearing the FIFO. */
	sx_select(0);
	sx_write(0x31, 0x40); /* packet mode */
	sx_write(0x40, 0x10); /* DIO1 = FifoEmpty */
	sx_write(0x3F, 0x10); /* clear FIFO */
	delay_ms(1);
	int e1 = sx_dio(1);
	sx_write(0x00, 0x42);
	delay_ms(1);
	int e0 = sx_dio(1);
	sx_write(0x3F, 0x10);
	delay_ms(1);
	int e2 = sx_dio(1);
	snprintf(d, sizeof d, "FIFO empty->%d, 1 byte->%d, cleared->%d (expect 1,0,1)", e1, e0, e2);
	fails += check("dio1", e1 == 1 && e0 == 0 && e2 == 1, d);

	/* 5. Synthesizer lock at the working frequency (FSRX and FSTX; PA stays off). */
	sx_set_freq(freq);
	sx_mode(4); /* FSRX */
	delay_ms(5);
	int lock_rx = (sx_read(0x3E) & 0x10) != 0;
	sx_mode(2); /* FSTX: synthesizer only, no RF output */
	delay_ms(5);
	int lock_tx = (sx_read(0x3E) & 0x10) != 0;
	sx_mode(1);
	snprintf(d, sizeof d, "PLL lock at %lu Hz: rx=%d tx=%d", (unsigned long)freq, lock_rx, lock_tx);
	fails += check("pll", lock_rx && lock_tx, d);

	/* 6. Noise floor (informational): RSSI in FSK RX with the 433 MHz antenna. */
	sx_write(0x12, 0x15); /* 10.4 kHz RX filter */
	sx_mode(5);
	delay_ms(20);
	int rmin = 0, rmax = -200, sum = 0;
	for (int i = 0; i < 32; i++) {
		int r = -(int)sx_read(0x11) / 2;
		sum += r;
		if (r < rmin)
			rmin = r;
		if (r > rmax)
			rmax = r;
		delay_ms(2);
	}
	sx_mode(1);
	snprintf(d, sizeof d, "RSSI %d..%d dBm, mean %d (10 kHz filter; ~-110..-125 typical)", rmin, rmax, sum / 32);
	fails += check("rssi", sum / 32 < -90 && rmax > -127, d);

	/* 7. DIO0 (PA0): LoRa CAD (listen-only) with DIO0 mapped to CadDone. */
	sx_select(1);
	sx_set_freq(freq);
	sx_write(0x1D, 0x72); /* 125 kHz, 4/5, explicit */
	sx_write(0x1E, 0x74); /* SF7 */
	sx_write(0x40, 0x80); /* DIO0 = CadDone */
	sx_write(0x12, 0xFF);
	delay_ms(1);
	int before = sx_dio(0);
	sx_mode(7); /* CAD */
	uint32_t t0 = millis();
	int flag = 0, pin = 0;
	while (millis() - t0 < 50) {
		if (sx_read(0x12) & 0x04)
			flag = 1;
		if (sx_dio(0))
			pin = 1;
		if (flag && pin)
			break;
	}
	sx_write(0x12, 0xFF);
	delay_ms(1);
	int after = sx_dio(0);
	snprintf(d, sizeof d, "idle=%d, CadDone flag=%d pin=%d, cleared=%d (expect 0,1,1,0)", before, flag, pin, after);
	fails += check("dio0", !before && flag && pin && !after, d);

	/* Restore the working configuration. */
	sx_reset_pulse();
	if (sx_is_lora())
		sx_lora_apply(&lora);
	sx_fsk_apply(&fsk);
	sx_set_freq(freq);
	sx_set_power(power);
	out("ok selftest failures=%d\r\n", fails);
}

/* ---- command dispatch ---- */

static struct sx_packet pkt;
static int was_lora;

static void reapply(void)
{
	if (was_lora)
		sx_lora_apply(&lora);
	else
		sx_fsk_apply(&fsk);
	sx_set_freq(freq);
	sx_set_power(power);
}

static void handle(char *line)
{
	char *p = line;
	char *cmd = next_tok(&p);
	if (!cmd)
		return;
	if (!strcmp(cmd, "help")) {
		out("ok commands: ver | selftest | status | freq <Hz> | pwr <2-17 dBm> |"
		    " fsk k=v.. | lora k=v.. | tx <hex> | rx | idle | reg <hex> [hex] | reset\r\n");
	} else if (!strcmp(cmd, "ver")) {
		out("ok ver=0x%02x fw=sx1278-test-1\r\n", sx_read(0x42));
	} else if (!strcmp(cmd, "selftest")) {
		cmd_selftest();
		was_lora = 0;
		reapply();
	} else if (!strcmp(cmd, "status")) {
		print_status();
	} else if (!strcmp(cmd, "reset")) {
		chip_version = sx_init();
		reapply();
		rx_on = 0;
		out("ok reset ver=0x%02x\r\n", chip_version);
	} else if (!strcmp(cmd, "freq")) {
		char *v = next_tok(&p);
		uint32_t f = v ? strtoul(v, 0, 0) : 0;
		if (sx_set_freq(f) < 0) {
			out("err freq must be 137000000..525000000\r\n");
			return;
		}
		freq = f;
		if (rx_on)
			sx_rx_start();
		out("ok freq=%lu\r\n", (unsigned long)freq);
	} else if (!strcmp(cmd, "pwr")) {
		char *v = next_tok(&p);
		int d = v ? atoi(v) : -1;
		if (sx_set_power(d) < 0) {
			out("err pwr must be 2..17 dBm (Ra-02 PA_BOOST)\r\n");
			return;
		}
		power = d;
		out("ok pwr=%d\r\n", power);
	} else if (!strcmp(cmd, "fsk") || !strcmp(cmd, "lora")) {
		int r = !strcmp(cmd, "fsk") ? cmd_fsk(p) : cmd_lora(p);
		if (r < 0)
			return;
		was_lora = sx_is_lora();
		sx_set_freq(freq);
		if (rx_on)
			sx_rx_start();
		print_status();
	} else if (!strcmp(cmd, "tx")) {
		static uint8_t buf[2048];
		char *v = next_tok(&p);
		int n = v ? parse_hex(v, buf, sizeof buf) : -1;
		if (n < 1) {
			out("err tx needs hex payload\r\n");
			return;
		}
		int ms = sx_tx(buf, (uint16_t)n);
		if (ms < 0) {
			out("err tx failed (%d): length does not fit the mode?\r\n", ms);
		} else {
			out("ok tx len=%d ms=%d\r\n", n, ms);
		}
		if (rx_on)
			sx_rx_start();
	} else if (!strcmp(cmd, "rx")) {
		memset(&pkt, 0, sizeof pkt);
		sx_rx_start();
		rx_on = 1;
		out("ok rx\r\n");
	} else if (!strcmp(cmd, "idle")) {
		sx_standby();
		rx_on = 0;
		out("ok idle\r\n");
	} else if (!strcmp(cmd, "pin")) {
		/* pin rst 0|1  (hold the reset line)  |  pin  (read DIO0/DIO1/RST) */
		char *n = next_tok(&p), *v = next_tok(&p);
		if (n && v && !strcmp(n, "rst")) {
			if (atoi(v))
				gpio_set(GPIOA, GPIO7);
			else
				gpio_clear(GPIOA, GPIO7); /* open-drain: safe even if miswired */
		}
		out("ok pin rst=%d dio0=%d dio1=%d\r\n", gpio_get(GPIOA, GPIO7) != 0, sx_dio(0), sx_dio(1));
	} else if (!strcmp(cmd, "reg")) {
		char *a = next_tok(&p), *v = next_tok(&p);
		if (!a) {
			out("err reg <addr> [value]\r\n");
			return;
		}
		uint8_t addr = (uint8_t)strtoul(a, 0, 16);
		if (v)
			sx_write(addr, (uint8_t)strtoul(v, 0, 16));
		out("ok reg %02x=%02x\r\n", addr, sx_read(addr));
	} else {
		out("err unknown command '%s' (try help)\r\n", cmd);
	}
}

static void report_packet(const struct sx_packet *k)
{
	char rssi[16];
	fmt_x10(rssi, sizeof rssi, k->rssi_x10);
	if (k->lora) {
		int s = k->snr_x4;
		out("rx lora len=%u crc=%s cr=4/%u rssi=%s snr=%s%d.%02d fei=%ld data=", k->len,
		    !k->crc_present ? "none" : k->crc_ok ? "ok" : "bad", k->cr, rssi, s < 0 ? "-" : "",
		    abs(s) / 4, (abs(s) % 4) * 25, (long)k->freq_err);
	} else {
		out("rx fsk len=%u crc=%s", k->len, !k->crc_present ? "none" : k->crc_ok ? "ok" : "bad");
		if (k->has_addr)
			out(" addr=%02x", k->addr);
		out(" rssi=%s fei=%ld data=", rssi, (long)k->freq_err);
	}
	print_hex(k->data, k->len);
	out("\r\n");
}

int main(void)
{
	rcc_clock_setup_pll(&rcc_hse_25mhz_3v3[RCC_CLOCK_3V3_96MHZ]);

	systick_set_clocksource(STK_CSR_CLKSOURCE_AHB);
	systick_set_reload(96000 - 1);
	systick_interrupt_enable();
	systick_counter_enable();

	/* On-board LED PC13 (active low): on = running. */
	rcc_periph_clock_enable(RCC_GPIOC);
	gpio_mode_setup(GPIOC, GPIO_MODE_OUTPUT, GPIO_PUPD_NONE, GPIO13);
	gpio_clear(GPIOC, GPIO13);

	fsk = fsk_defaults;
	lora = lora_defaults;
	usb_cdc_init();
	chip_version = sx_init();
	sx_fsk_apply(&fsk);
	sx_set_freq(freq);
	sx_set_power(power);

	static char line[4400];
	size_t ll = 0;
	for (;;) {
		usb_cdc_poll();
		int c;
		while ((c = usb_cdc_getc()) >= 0) {
			if (c == '\r' || c == '\n') {
				if (ll) {
					line[ll] = 0;
					handle(line);
					ll = 0;
				}
			} else if (ll < sizeof(line) - 1) {
				line[ll++] = (char)c;
			}
		}
		static uint32_t partial_seen;
		if (sx_partial_count != partial_seen) {
			partial_seen = sx_partial_count;
			out("rxdbg incomplete bytes=%u flags2=%02x first=", sx_partial_len, sx_partial_flags);
			print_hex(sx_partial, sx_partial_len < 32 ? sx_partial_len : 32);
			out("\r\n");
		}
		if (rx_on && sx_rx_poll(&pkt)) {
			report_packet(&pkt);
			gpio_toggle(GPIOC, GPIO13);
			memset(&pkt, 0, sizeof pkt);
		}
	}
}
