#ifndef CHIP_H
#define CHIP_H
#include <stdarg.h>
#include "hostkern.h"
struct b43_bus_dev;
enum { FAULT_IQEST = 1, FAULT_RFSEQ = 2, FAULT_RCAL = 4, FAULT_RCCAL = 8, FAULT_VCO = 16, FAULT_AFE = 32 };
struct chip {
	uint16_t phy[0x2000], radio[0x1000], mmio[0x1000];
	uint64_t tbl[256][1024];
	uint32_t agent[0x1000], cc[0x1000];
	uint32_t seed; unsigned faults; unsigned accmask;
	uint16_t psel, rsel, tid, toff, hi, w[3], rfseq;
	int wide;
	unsigned long t_iq, t_seq, t_r, t_rc, t_vco, t_adc[3];
	bool hi_valid;
	unsigned nmeas[4096];
	unsigned long usec;
};
extern struct chip chip;
void chip_reset(FILE *, uint32_t seed, unsigned faults);
void chip_note(const char *);
uint64_t chip_hash(void);
void chip_flush(void);
uint16_t chip_read16(struct b43_bus_dev *, uint16_t);
void chip_write16(struct b43_bus_dev *, uint16_t, uint16_t);
uint32_t chip_read32(struct b43_bus_dev *, uint16_t);
void chip_write32(struct b43_bus_dev *, uint16_t, uint32_t);
uint32_t chip_backplane_read(int agent, uint16_t);
void chip_backplane_write(int agent, uint16_t, uint32_t);
void chip_gpio_control(uint32_t mask, uint32_t val);
#endif
