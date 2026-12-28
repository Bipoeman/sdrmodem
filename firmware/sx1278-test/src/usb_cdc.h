/* USB CDC-ACM serial port on the STM32F411 OTG_FS (PA11/PA12). */
#pragma once
#include <stddef.h>
#include <stdint.h>

void usb_cdc_init(void);
/* Service the USB stack. Call often (main loop and inside long waits). */
void usb_cdc_poll(void);
/* Bytes received from the host and not yet consumed. */
int usb_cdc_getc(void); /* -1 if none */
/* Queue bytes to the host. Blocks (while polling USB) when the host is
 * attached; silently drops output when no host has the port open. */
void usb_cdc_write(const void *buf, size_t len);
void usb_cdc_puts(const char *s);
