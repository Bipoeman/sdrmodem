#pragma once
#include <stdint.h>

/* Milliseconds since boot (SysTick). */
uint32_t millis(void);
/* Busy-wait while keeping USB serviced. */
void delay_ms(uint32_t ms);
