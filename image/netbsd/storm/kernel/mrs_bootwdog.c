/*
 * A watchdog for the part of a boot no other one sees: device detection, before interrupts and
 * the clock run. A driver that waits there for hardware that never answers left the machine
 * frozen on the first console lines (MacBookAir5,1, warm reboots, 2026-12-22).
 *
 * The CPU's cycle counter (Intel, architectural perfmon 2 or later) raises an NMI about once a
 * second, which gets through with interrupts off. After MRS_BOOTWDOG_S of them the place the CPU
 * is at goes to the screen, for a photo, and the machine stays there. Off as soon as detection
 * is over.
 *
 * mrs_print_stuck() is the same for later: where every thread of mrsd is, when its picture loop
 * stopped and the software watchdog (client/src/watchdog.rs) ran out.
 *
 *	hw.mrs.nmitest		write 1: does the NMI arrive? Reads back how many did
 */

#ifdef __x86_64__
#include <sys/param.h>
#include <sys/systm.h>
#include <sys/cpu.h>
#include <sys/kernel.h>
#include <sys/lwp.h>
#include <sys/proc.h>
#include <sys/sysctl.h>
#include <sys/xcall.h>

#include <machine/cpufunc.h>
#include <machine/cputypes.h>
#include <machine/cpuvar.h>
#include <machine/db_machdep.h>
#include <machine/frame.h>
#include <machine/i82489reg.h>
#include <machine/i82489var.h>
#include <machine/specialreg.h>

#include <dev/cons.h>

#include <ddb/db_interface.h>
#include <ddb/db_output.h>

#define MRS_BOOTWDOG_S	45

#define FIXED_CTR1		0x30a	/* unhalted core cycles */
#define FIXED_CTR_CTRL		0x38d
#define PERF_GLOBAL_STATUS	0x38e
#define PERF_GLOBAL_CTRL	0x38f
#define PERF_GLOBAL_OVF		0x390
#define CTR1_ON			(0xbULL << 4)	/* all rings, interrupt on overflow */
#define CTR1_BIT		(1ULL << 33)

void	mrs_print_stuck(void);
void	mrs_bootwdog_arm(void);
int	mrs_sysctl_nmitest(SYSCTLFN_PROTO);
int	mrs_bootwdog_nmi(struct trapframe *);
extern char db_cmd_on_enter[];
extern int mrs_dying;

static volatile int mrs_wd_on, mrs_wd_n;
static uint64_t mrs_wd_reload;

static void
mrs_wd_start(void)
{
	wrmsr(FIXED_CTR1, mrs_wd_reload);
	wrmsr(PERF_GLOBAL_OVF, CTR1_BIT);
	lapic_writereg(LAPIC_LVT_PCINT, LAPIC_DLMODE_NMI);
}

static void
mrs_wd_stop(void)
{
	mrs_wd_on = 0;
	lapic_writereg(LAPIC_LVT_PCINT, LAPIC_DLMODE_NMI | LAPIC_LVT_MASKED);
	wrmsr(PERF_GLOBAL_CTRL, rdmsr(PERF_GLOBAL_CTRL) & ~CTR1_BIT);
	wrmsr(FIXED_CTR_CTRL, rdmsr(FIXED_CTR_CTRL) & ~(0xfULL << 4));
	wrmsr(PERF_GLOBAL_OVF, CTR1_BIT);
}

/* On the CPU it is to watch, once its local APIC is on. */
void
mrs_bootwdog_arm(void)
{
	uint64_t freq;
	uint32_t d[4];

	if (cpu_vendor != CPUVENDOR_INTEL || cpuid_level < 0x0a)
		return;
	x86_cpuid(0x0a, d);
	if ((d[0] & 0xff) < 2 || (d[3] & 0x1f) < 2 || ((d[3] >> 5) & 0xff) < 40)
		return;
	freq = curcpu()->ci_data.cpu_cc_freq;
	if (freq < 500000000ULL)
		freq = 2000000000ULL;
	mrs_wd_reload = ((1ULL << ((d[3] >> 5) & 0xff)) - 1) - freq;
	mrs_wd_n = 0;
	mrs_wd_on = 1;
	mrs_wd_start();
	wrmsr(FIXED_CTR_CTRL, (rdmsr(FIXED_CTR_CTRL) & ~(0xfULL << 4)) | CTR1_ON);
	wrmsr(PERF_GLOBAL_CTRL, rdmsr(PERF_GLOBAL_CTRL) | CTR1_BIT);
}

/* First in nmitrap(): nonzero when the NMI was ours. */
int
mrs_bootwdog_nmi(struct trapframe *tf)
{
	if (!mrs_wd_on || !CPU_IS_PRIMARY(curcpu()) ||
	    (rdmsr(PERF_GLOBAL_STATUS) & CTR1_BIT) == 0)
		return 0;
	mrs_wd_n++;
	if (!cold) {
		mrs_wd_stop();
		return 1;
	}
	if (mrs_wd_n < MRS_BOOTWDOG_S) {
		mrs_wd_start();
		return 1;
	}
	mrs_wd_on = 0;
	printf("\nMRS: device detection has been stuck for %d s. Please take a photo,\n"
	    "then hold the power button to switch off. The CPU is at:\n", mrs_wd_n);
	printf("rip %#lx\n", (u_long)tf->tf_rip);
	db_stack_trace_print((db_expr_t)tf->tf_rbp, true, 20, "", printf);
	for (;;)
		x86_pause();
}

/*
 * From the watchdog's callout: no locks, the machine is done for. A photo holds 25 lines, so the
 * other threads get one each, the picture loop comes last, and it ends in ddb without the panic
 * and its backtrace, which would be the callout's.
 */
void
mrs_print_stuck(void)
{
	struct proc *p;
	struct lwp *l, *loop = NULL;

	mrs_dying = 1;		/* the console has the screen again */
	cnpollc(true);
	printf("\n\n");
	PROCLIST_FOREACH(p, &allproc) {
		if (strcmp(p->p_comm, "mrsd") != 0)
			continue;
		LIST_FOREACH(l, &p->p_lwps, l_sibling) {
			if (l->l_lid == p->p_pid)
				loop = l;
			else if (l->l_wchan == NULL || (l->l_flag & LW_SINTR) == 0)
				printf("thread %d (%s) waits for %s\n", l->l_lid,
				    l->l_name ? l->l_name : "-",
				    l->l_wchan != NULL ? l->l_wmesg : "nothing");
		}
	}
	if (loop != NULL) {
		printf("picture loop, waits for %s:\n",
		    loop->l_wchan != NULL ? loop->l_wmesg : "nothing");
		db_stack_trace_print((db_expr_t)(uintptr_t)loop, true, 9, "a", printf);
	}
	printf("MRS: the picture has been stuck for a minute. Please take a photo,\n");
	printf("then hold the power button to switch off.\n");
	db_cmd_on_enter[0] = '\0';
	Debugger();
}

static void
mrs_wd_test_xc(void *a, void *b)
{
	mrs_bootwdog_arm();
}

int
mrs_sysctl_nmitest(SYSCTLFN_ARGS)
{
	struct sysctlnode node = *rnode;
	int val = mrs_wd_n, error;

	node.sysctl_data = &val;
	error = sysctl_lookup(SYSCTLFN_CALL(&node));
	if (error != 0 || newp == NULL)
		return error;
	if (val != 1)
		return EINVAL;
	/* not cold any more: the first NMI is counted and turns it off */
	xc_wait(xc_unicast(0, mrs_wd_test_xc, NULL, NULL, &cpu_info_primary));
	return 0;
}
#endif /* __x86_64__ */
