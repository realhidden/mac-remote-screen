/*
 * Boot timing for the MRS appliance (x86): when each step of a boot happened, on one clock.
 *
 * The clock is the TSC, which counts from the CPU's reset, i.e. from the power button. The
 * EFI loader leaves its own TSC reads in a bootinfo record (BTINFO_MRSBOOT), the kernel's
 * early steps are recorded by mrs_kmark() (kern/init_main.c, patched by kernel/build.sh),
 * drivers report through bwn_boot_mark(), and userland adds marks by writing hw.mrs.mark
 * (rc, the dhcpcd hook, mrsd). Only the first mark of each label is kept, so a step that
 * repeats (a reassociation) does not move.
 *
 *	hw.mrs.boottrace	"ms label" lines in time order, ms since the CPU reset
 *	hw.mrs.mark		write a label: a mark at this moment
 */

#include <sys/param.h>
#include <sys/systm.h>
#include <sys/atomic.h>
#include <sys/cpu.h>
#include <sys/kmem.h>
#include <sys/sysctl.h>
#include <sys/timevar.h>

#include <machine/bootinfo.h>
#include <machine/cpu_counter.h>

#define BTINFO_MRSBOOT	0x4d52	/* "MR" */

struct btinfo_mrsboot {
	struct btinfo_common common;
	uint64_t	tsc[8];	/* loader entry, kernel read, ExitBootServices, framebuffer
				   set, modules done, mode set start; older loaders send 4 */
};

extern uint64_t mrs_kmark_tsc[];
extern const char *mrs_kmark_lbl[];
extern int mrs_kmark_n;

void	bwn_boot_mark(const char *);

#define MRS_BT_N	48

static struct {
	uint64_t	tsc;
	char		label[40];
} mrs_bt[MRS_BT_N];
static volatile u_int mrs_bt_n;
static uint64_t mrs_bt_kclock;	/* TSC at the kernel's uptime 0 */

/* Overrides the driver's weak no-op of the same name. */
void
bwn_boot_mark(const char *label)
{
	uint64_t t = cpu_counter();
	u_int i, n = mrs_bt_n;

	if (mrs_bt_kclock == 0) {
		struct bintime bt;
		uint64_t tsc_hz = cpu_frequency(curcpu());

		binuptime(&bt);
		if (tsc_hz != 0)
			mrs_bt_kclock = t - (bt.sec * tsc_hz +
			    (uint64_t)(((bt.frac >> 32) * tsc_hz) >> 32));
	}
	for (i = 0; i < n && i < MRS_BT_N; i++)
		if (strcmp(mrs_bt[i].label, label) == 0)
			return;
	i = atomic_inc_uint_nv(&mrs_bt_n) - 1;
	if (i >= MRS_BT_N)
		return;
	strlcpy(mrs_bt[i].label, label, sizeof(mrs_bt[i].label));
	membar_producer();
	mrs_bt[i].tsc = t;
}

static int
mrs_sysctl_boottrace(SYSCTLFN_ARGS)
{
	static const char *const lname[8] = { "loader: start",
	    "loader: kernel read", "loader: exit boot services",
	    "loader: framebuffer set", "loader: modules done",
	    "loader: framebuffer mode set start", NULL, NULL };
	struct sysctlnode node = *rnode;
	struct { uint64_t tsc; const char *label; } ev[MRS_BT_N + 9 + 24], e;
	const struct btinfo_mrsboot *bi = lookup_bootinfo(BTINFO_MRSBOOT);
	uint64_t tsc_hz = cpu_frequency(curcpu());
	u_int n = 0, i, j, m = MIN(mrs_bt_n, MRS_BT_N), nl;
	size_t len = 4096, o = 0;
	char *buf;
	int error;

	if (tsc_hz == 0)
		return EIO;
	nl = bi == NULL ? 0 :
	    MIN(8, (bi->common.len - (int)sizeof(bi->common)) / 8);
	for (i = 0; i < nl; i++)
		if (bi->tsc[i] != 0 && lname[i] != NULL) {
			ev[n].tsc = bi->tsc[i];
			ev[n++].label = lname[i];
		}
	if (mrs_bt_kclock != 0) {
		ev[n].tsc = mrs_bt_kclock;
		ev[n++].label = "kernel: clock start";
	}
	for (i = 0; i < (u_int)MIN(mrs_kmark_n, 24); i++) {
		ev[n].tsc = mrs_kmark_tsc[i];
		ev[n++].label = mrs_kmark_lbl[i];
	}
	for (i = 0; i < m; i++)
		if (mrs_bt[i].tsc != 0) {
			ev[n].tsc = mrs_bt[i].tsc;
			ev[n++].label = mrs_bt[i].label;
		}
	for (i = 1; i < n; i++)
		for (j = i; j > 0 && ev[j - 1].tsc > ev[j].tsc; j--) {
			e = ev[j]; ev[j] = ev[j - 1]; ev[j - 1] = e;
		}
	buf = kmem_alloc(len, KM_SLEEP);
	o = snprintf(buf, len, "tsc %" PRIu64 " Hz\n", tsc_hz);
	for (i = 0; i < n && o < len; i++) {
		uint64_t us = ev[i].tsc / (tsc_hz / 1000000);

		o += snprintf(buf + o, len - o, "%" PRIu64 ".%03" PRIu64 " %s\n",
		    us / 1000, us % 1000, ev[i].label);
	}
	node.sysctl_data = buf;
	node.sysctl_size = strlen(buf) + 1;
	error = sysctl_lookup(SYSCTLFN_CALL(&node));
	kmem_free(buf, len);
	return error;
}

static int
mrs_sysctl_mark(SYSCTLFN_ARGS)
{
	struct sysctlnode node = *rnode;
	char label[40] = "";
	int error;

	node.sysctl_data = label;
	node.sysctl_size = sizeof(label);
	error = sysctl_lookup(SYSCTLFN_CALL(&node));
	if (error || newp == NULL)
		return error;
	label[sizeof(label) - 1] = '\0';
	if (label[0] != '\0')
		bwn_boot_mark(label);
	return 0;
}

SYSCTL_SETUP(sysctl_mrs_boottrace_setup, "hw.mrs boot timing")
{
	const struct sysctlnode *rnode;

	if (sysctl_createv(clog, 0, NULL, &rnode, CTLFLAG_PERMANENT, CTLTYPE_NODE,
	    "mrs", SYSCTL_DESCR("MRS appliance"), NULL, 0, NULL, 0,
	    CTL_HW, CTL_CREATE, CTL_EOL) != 0)
		return;
	sysctl_createv(clog, 0, &rnode, NULL, CTLFLAG_PERMANENT, CTLTYPE_STRING,
	    "boottrace", SYSCTL_DESCR("boot steps: ms since the CPU reset"),
	    mrs_sysctl_boottrace, 0, NULL, 0, CTL_CREATE, CTL_EOL);
	sysctl_createv(clog, 0, &rnode, NULL, CTLFLAG_PERMANENT | CTLFLAG_READWRITE,
	    CTLTYPE_STRING, "mark", SYSCTL_DESCR("write a label: a boot mark now"),
	    mrs_sysctl_mark, 0, NULL, 40, CTL_CREATE, CTL_EOL);
#ifdef __x86_64__
	{
		extern int mrs_sysctl_nmitest(SYSCTLFN_PROTO);

		sysctl_createv(clog, 0, &rnode, NULL,
		    CTLFLAG_PERMANENT | CTLFLAG_READWRITE, CTLTYPE_INT, "nmitest",
		    SYSCTL_DESCR("boot watchdog: write 1 to try its NMI; reads their number"),
		    mrs_sysctl_nmitest, 0, NULL, 0, CTL_CREATE, CTL_EOL);
	}
#endif
}
