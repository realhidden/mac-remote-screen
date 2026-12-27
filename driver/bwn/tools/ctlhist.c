/* ctlhist BAR0 NONSETS: on each phydebug TXF onset, follow TXE0_PHYCTL (0x50c),
 * the indirect-window base ihr065 (0x4ca) and phydebug (0x158) change-by-change
 * for the first ~48 events of the TXF window.  Events buffer in memory and print
 * after the window so the loop stays three reads tight. */
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/mman.h>

struct ev { unsigned i; uint16_t c50, c4; uint32_t d; };

int main(int c, char **v)
{
	int fd = open("/dev/mem", O_RDWR);
	volatile uint8_t *b = mmap(0, 0x1000, PROT_READ | PROT_WRITE, MAP_SHARED,
	    fd, strtoull(v[1], 0, 0));
	unsigned want = c > 2 ? atoi(v[2]) : 12, onset, i, ev, maxi;
	uint16_t t50, t4, l50, l4;
	uint32_t d;
	struct ev e[48];

	for (onset = 0; onset < want; onset++) {
		while (!((d = *(volatile uint32_t *)(b + 0x158)) & 4))
			;
		t50 = l50 = *(volatile uint16_t *)(b + 0x50c);
		t4 = l4 = *(volatile uint16_t *)(b + 0x4ca);
		ev = 0;
		for (i = 0; i < 4000000; i++) {
			uint16_t c50 = *(volatile uint16_t *)(b + 0x50c);
			uint16_t c4 = *(volatile uint16_t *)(b + 0x4ca);

			d = *(volatile uint32_t *)(b + 0x158);
			if (c50 != l50 || c4 != l4) {
				if (ev < 48) {
					e[ev].i = i; e[ev].c50 = c50;
					e[ev].c4 = c4; e[ev].d = d;
				}
				ev++;
				l50 = c50;
				l4 = c4;
			}
			if (!(d & 4))
				break;
		}
		maxi = i;
		printf("onset %u: t0 50c=%04x 4ca=%04x end i=%u ev=%u%s\n",
		    onset + 1, t50, t4, maxi, ev, ev > 48 ? " (trunc)" : "");
		for (i = 0; i < ev && i < 48; i++)
			printf("  i=%u 50c=%04x%s 4ca=%04x%s dbg=%03x\n", e[i].i,
			    e[i].c50, e[i].c50 != (i ? e[i-1].c50 : t50) ? "*" : " ",
			    e[i].c4, e[i].c4 != (i ? e[i-1].c4 : t4) ? "*" : " ",
			    e[i].d);
		fflush(stdout);
		while ((*(volatile uint32_t *)(b + 0x158)) & 4)
			;
	}
	return 0;
}
