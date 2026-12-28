#include "usb_cdc.h"
#include "board.h"

#include <string.h>

#include <libopencm3/cm3/systick.h>
#include <libopencm3/stm32/gpio.h>
#include <libopencm3/stm32/rcc.h>
#include <libopencm3/usb/cdc.h>
#include <libopencm3/usb/dwc/otg_fs.h>
#include <libopencm3/usb/usbd.h>

#define EP_OUT 0x01
#define EP_IN 0x82
#define EP_NOTIF 0x83

static const struct usb_device_descriptor dev_desc = {
	.bLength = USB_DT_DEVICE_SIZE,
	.bDescriptorType = USB_DT_DEVICE,
	.bcdUSB = 0x0200,
	.bDeviceClass = USB_CLASS_CDC,
	.bMaxPacketSize0 = 64,
	.idVendor = 0x0483, /* ST "Virtual COM Port" IDs: a bench tool only */
	.idProduct = 0x5740,
	.bcdDevice = 0x0100,
	.iManufacturer = 1,
	.iProduct = 2,
	.iSerialNumber = 3,
	.bNumConfigurations = 1,
};

static const struct usb_endpoint_descriptor comm_endp[] = {{
	.bLength = USB_DT_ENDPOINT_SIZE,
	.bDescriptorType = USB_DT_ENDPOINT,
	.bEndpointAddress = EP_NOTIF,
	.bmAttributes = USB_ENDPOINT_ATTR_INTERRUPT,
	.wMaxPacketSize = 16,
	.bInterval = 255,
}};

static const struct usb_endpoint_descriptor data_endp[] = {
	{
		.bLength = USB_DT_ENDPOINT_SIZE,
		.bDescriptorType = USB_DT_ENDPOINT,
		.bEndpointAddress = EP_OUT,
		.bmAttributes = USB_ENDPOINT_ATTR_BULK,
		.wMaxPacketSize = 64,
		.bInterval = 1,
	},
	{
		.bLength = USB_DT_ENDPOINT_SIZE,
		.bDescriptorType = USB_DT_ENDPOINT,
		.bEndpointAddress = EP_IN,
		.bmAttributes = USB_ENDPOINT_ATTR_BULK,
		.wMaxPacketSize = 64,
		.bInterval = 1,
	},
};

static const struct {
	struct usb_cdc_header_descriptor header;
	struct usb_cdc_call_management_descriptor call_mgmt;
	struct usb_cdc_acm_descriptor acm;
	struct usb_cdc_union_descriptor cdc_union;
} __attribute__((packed)) cdc_func = {
	.header = {
		.bFunctionLength = sizeof(struct usb_cdc_header_descriptor),
		.bDescriptorType = CS_INTERFACE,
		.bDescriptorSubtype = USB_CDC_TYPE_HEADER,
		.bcdCDC = 0x0110,
	},
	.call_mgmt = {
		.bFunctionLength = sizeof(struct usb_cdc_call_management_descriptor),
		.bDescriptorType = CS_INTERFACE,
		.bDescriptorSubtype = USB_CDC_TYPE_CALL_MANAGEMENT,
		.bmCapabilities = 0,
		.bDataInterface = 1,
	},
	.acm = {
		.bFunctionLength = sizeof(struct usb_cdc_acm_descriptor),
		.bDescriptorType = CS_INTERFACE,
		.bDescriptorSubtype = USB_CDC_TYPE_ACM,
		.bmCapabilities = 0,
	},
	.cdc_union = {
		.bFunctionLength = sizeof(struct usb_cdc_union_descriptor),
		.bDescriptorType = CS_INTERFACE,
		.bDescriptorSubtype = USB_CDC_TYPE_UNION,
		.bControlInterface = 0,
		.bSubordinateInterface0 = 1,
	},
};

static const struct usb_interface_descriptor comm_iface[] = {{
	.bLength = USB_DT_INTERFACE_SIZE,
	.bDescriptorType = USB_DT_INTERFACE,
	.bInterfaceNumber = 0,
	.bNumEndpoints = 1,
	.bInterfaceClass = USB_CLASS_CDC,
	.bInterfaceSubClass = USB_CDC_SUBCLASS_ACM,
	.bInterfaceProtocol = USB_CDC_PROTOCOL_AT,
	.endpoint = comm_endp,
	.extra = &cdc_func,
	.extralen = sizeof(cdc_func),
}};

static const struct usb_interface_descriptor data_iface[] = {{
	.bLength = USB_DT_INTERFACE_SIZE,
	.bDescriptorType = USB_DT_INTERFACE,
	.bInterfaceNumber = 1,
	.bNumEndpoints = 2,
	.bInterfaceClass = USB_CLASS_DATA,
	.endpoint = data_endp,
}};

static const struct usb_interface ifaces[] = {
	{.num_altsetting = 1, .altsetting = comm_iface},
	{.num_altsetting = 1, .altsetting = data_iface},
};

static const struct usb_config_descriptor config_desc = {
	.bLength = USB_DT_CONFIGURATION_SIZE,
	.bDescriptorType = USB_DT_CONFIGURATION,
	.wTotalLength = 0,
	.bNumInterfaces = 2,
	.bConfigurationValue = 1,
	.bmAttributes = 0x80,
	.bMaxPower = 50, /* 100 mA */
	.interface = ifaces,
};

static const char *usb_strings[] = {
	"sdrmodem",
	"SX1278 test bridge",
	"sx1278-test",
};

static uint8_t control_buf[128];
static usbd_device *usbd;
static volatile int configured;
static volatile int dtr; /* host has the port open */

/* Host -> device ring buffer. */
#define RX_SIZE 8192
static uint8_t rx_buf[RX_SIZE];
static volatile uint32_t rx_head, rx_tail;
static int rx_naked;

static uint32_t rx_free(void)
{
	return RX_SIZE - 1 - ((rx_head - rx_tail) & (RX_SIZE - 1));
}

static enum usbd_request_return_codes
control_request(usbd_device *dev, struct usb_setup_data *req, uint8_t **buf,
		uint16_t *len, usbd_control_complete_callback *complete)
{
	switch (req->bRequest) {
	case USB_CDC_REQ_SET_CONTROL_LINE_STATE:
		dtr = (req->wValue & 1) != 0;
		return USBD_REQ_HANDLED;
	case USB_CDC_REQ_SET_LINE_CODING:
		if (*len < sizeof(struct usb_cdc_line_coding))
			return USBD_REQ_NOTSUPP;
		return USBD_REQ_HANDLED;
	case USB_CDC_REQ_GET_LINE_CODING: {
		static struct usb_cdc_line_coding lc = {
			.dwDTERate = 115200,
			.bCharFormat = USB_CDC_1_STOP_BITS,
			.bParityType = USB_CDC_NO_PARITY,
			.bDataBits = 8,
		};
		*buf = (uint8_t *)&lc;
		*len = sizeof(lc);
		return USBD_REQ_HANDLED;
	}
	}
	return USBD_REQ_NOTSUPP;
}

static void data_rx_cb(usbd_device *dev, uint8_t ep)
{
	uint8_t pkt[64];
	int n = usbd_ep_read_packet(dev, EP_OUT, pkt, sizeof(pkt));
	for (int i = 0; i < n; i++) {
		if (rx_free() == 0)
			break; /* cannot happen while NAK flow control works */
		rx_buf[rx_head & (RX_SIZE - 1)] = pkt[i];
		rx_head++;
	}
	if (rx_free() < 64) {
		usbd_ep_nak_set(dev, EP_OUT, 1);
		rx_naked = 1;
	}
}

static void set_config(usbd_device *dev, uint16_t wValue)
{
	usbd_ep_setup(dev, EP_OUT, USB_ENDPOINT_ATTR_BULK, 64, data_rx_cb);
	usbd_ep_setup(dev, EP_IN, USB_ENDPOINT_ATTR_BULK, 64, NULL);
	usbd_ep_setup(dev, EP_NOTIF, USB_ENDPOINT_ATTR_INTERRUPT, 16, NULL);
	usbd_register_control_callback(dev, USB_REQ_TYPE_CLASS | USB_REQ_TYPE_INTERFACE,
				       USB_REQ_TYPE_TYPE | USB_REQ_TYPE_RECIPIENT, control_request);
	configured = 1;
}

void usb_cdc_init(void)
{
	rcc_periph_clock_enable(RCC_GPIOA);
	gpio_mode_setup(GPIOA, GPIO_MODE_AF, GPIO_PUPD_NONE, GPIO11 | GPIO12);
	gpio_set_af(GPIOA, GPIO_AF10, GPIO11 | GPIO12);

	usbd = usbd_init(&otgfs_usb_driver, &dev_desc, &config_desc, usb_strings, 3,
			 control_buf, sizeof(control_buf));
	/* The Black Pill does not route VBUS to PA9: disable VBUS sensing. */
	OTG_FS_GCCFG |= OTG_GCCFG_NOVBUSSENS;
	OTG_FS_GCCFG &= ~(OTG_GCCFG_VBUSBSEN | OTG_GCCFG_VBUSASEN);
	usbd_register_set_config_callback(usbd, set_config);
}

void usb_cdc_poll(void)
{
	usbd_poll(usbd);
	if (rx_naked && rx_free() >= 512) {
		rx_naked = 0;
		usbd_ep_nak_set(usbd, EP_OUT, 0);
	}
}

int usb_cdc_getc(void)
{
	if (rx_head == rx_tail)
		return -1;
	int c = rx_buf[rx_tail & (RX_SIZE - 1)];
	rx_tail++;
	return c;
}

void usb_cdc_write(const void *buf, size_t len)
{
	const uint8_t *p = buf;
	while (len > 0) {
		if (!configured || !dtr)
			return;
		uint16_t n = len > 64 ? 64 : (uint16_t)len;
		/* Wait until the previous IN packet has gone: libopencm3 flushes a
		 * still-armed endpoint when a new packet is written, and its poll
		 * NAKs the endpoint when it handles the previous transfer-complete,
		 * so that must have happened before the next packet is armed. */
		uint32_t t0 = millis();
		while ((OTG_FS_DIEPCTL(EP_IN & 0x7F) & OTG_DIEPCTL0_EPENA) ||
		       (OTG_FS_DIEPINT(EP_IN & 0x7F) & OTG_DIEPINTX_XFRC)) {
			usbd_poll(usbd);
			if (millis() - t0 > 1000)
				return; /* host stopped reading */
		}
		usbd_ep_write_packet(usbd, EP_IN, p, n);
		p += n;
		len -= n;
	}
}

void usb_cdc_puts(const char *s)
{
	usb_cdc_write(s, strlen(s));
}
